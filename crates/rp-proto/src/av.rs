//! AV packet header parsing (video and audio) and packet loss statistics.
//!
//! Spec: `docs/protocol/takion.md` section 2 and 5.1.

use crate::packet::{
    KeyState, PACKET_BASE_TYPE_MASK, PACKET_TYPE_AUDIO, PACKET_TYPE_VIDEO, V7_HEADER_SIZE_BASE,
    V7_HEADER_SIZE_NALU_INFO_STRUCTS_ADD, V7_HEADER_SIZE_VIDEO_ADD, V9_HEADER_SIZE_AUDIO, V9_HEADER_SIZE_VIDEO,
    V12_HEADER_SIZE_AUDIO, V12_HEADER_SIZE_VIDEO, be16, be32, seq16_gt,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvVersion {
    V7,
    V9,
    V12,
}

impl AvVersion {
    pub fn from_protocol(version: u8) -> Option<Self> {
        match version {
            7 => Some(Self::V7),
            9 => Some(Self::V9),
            12 => Some(Self::V12),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvError {
    BufTooSmall,
    InvalidType,
}

impl std::fmt::Display for AvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::BufTooSmall => "AV packet too small",
            Self::InvalidType => "not a video or audio packet",
        })
    }
}

impl std::error::Error for AvError {}

/// Parsed AV header. The payload is
/// `datagram[data_offset..data_offset + data_len]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AvHeader {
    pub is_video: bool,
    pub uses_nalu_info_structs: bool,
    pub is_haptics: bool,
    pub packet_index: u16,
    pub frame_index: u16,
    pub unit_index: u16,
    /// Source + FEC units.
    pub units_in_frame_total: u16,
    /// Video: FEC unit count. Audio: packed word, see the `audio_*` accessors.
    pub units_in_frame_fec: u16,
    pub codec: u8,
    pub word_at_0x18: u16,
    pub adaptive_stream_index: u8,
    pub byte_at_0x2c: u8,
    pub key_pos: u64,
    pub data_offset: usize,
    pub data_len: usize,
}

impl AvHeader {
    /// Bytes per audio unit.
    pub fn audio_unit_size(&self) -> u8 {
        (self.units_in_frame_fec >> 8) as u8
    }
    pub fn audio_source_units(&self) -> u8 {
        (self.units_in_frame_fec & 0xf) as u8
    }
    pub fn audio_fec_units(&self) -> u8 {
        ((self.units_in_frame_fec >> 4) & 0xf) as u8
    }
    pub fn data<'a>(&self, datagram: &'a [u8]) -> &'a [u8] {
        &datagram[self.data_offset..self.data_offset + self.data_len]
    }
}


/// Parses an AV datagram (byte 0 = type). For v9/v12 the 64-bit `key_pos` is rebuilt through
/// `key_state` (committed); v7 uses the raw 32-bit field.
pub fn parse(version: AvVersion, buf: &[u8], key_state: &mut KeyState) -> Result<AvHeader, AvError> {
    match version {
        AvVersion::V7 => parse_v7(buf),
        AvVersion::V9 => parse_v9_v12(false, buf, key_state),
        AvVersion::V12 => parse_v9_v12(true, buf, key_state),
    }
}

fn base(buf: &[u8], h: &mut AvHeader) -> Result<(), AvError> {
    let b0 = *buf.first().ok_or(AvError::BufTooSmall)?;
    let t = b0 & PACKET_BASE_TYPE_MASK;
    if t != PACKET_TYPE_VIDEO && t != PACKET_TYPE_AUDIO {
        return Err(AvError::InvalidType);
    }
    h.is_video = t == PACKET_TYPE_VIDEO;
    h.uses_nalu_info_structs = (b0 >> 4) & 1 != 0;
    Ok(())
}

fn parse_v9_v12(v12: bool, buf: &[u8], key_state: &mut KeyState) -> Result<AvHeader, AvError> {
    let mut h = AvHeader::default();
    base(buf, &mut h)?;
    let header_size = match (v12, h.is_video) {
        (false, true) => V9_HEADER_SIZE_VIDEO,
        (false, false) => V9_HEADER_SIZE_AUDIO,
        (true, true) => V12_HEADER_SIZE_VIDEO,
        (true, false) => V12_HEADER_SIZE_AUDIO,
    };
    let av = &buf[1..];
    if av.len() < header_size + 1 {
        return Err(AvError::BufTooSmall);
    }
    h.packet_index = be16(av);
    h.frame_index = be16(&av[2..]);
    let dword_2 = be32(&av[4..]);
    if h.is_video {
        h.unit_index = ((dword_2 >> 0x15) & 0x7ff) as u16;
        h.units_in_frame_total = (((dword_2 >> 0xa) & 0x7ff) + 1) as u16;
        h.units_in_frame_fec = (dword_2 & 0x3ff) as u16;
    } else {
        h.unit_index = ((dword_2 >> 0x18) & 0xff) as u16;
        h.units_in_frame_total = (((dword_2 >> 0x10) & 0xff) + 1) as u16;
        h.units_in_frame_fec = (dword_2 & 0xffff) as u16;
    }
    h.codec = av[8];
    h.key_pos = key_state.request_pos(be32(&av[0xd..]), true);

    let mut off = 1 + 0x11;
    if h.is_video {
        h.word_at_0x18 = be16(&buf[off..]);
        h.adaptive_stream_index = buf[off + 2] >> 5;
        off += 3;
        h.byte_at_0x2c = buf[off];
    } else {
        off += 1;
    }
    if h.uses_nalu_info_structs {
        off += 3;
    }
    if v12 && !h.is_video {
        // Reject instead of overrunning when this byte is missing.
        let b = *buf.get(off).ok_or(AvError::BufTooSmall)?;
        h.is_haptics = b == 0x02;
        off += 1;
    }
    if off > buf.len() {
        // Only reachable for audio with the nalu flag; reject instead of underflowing the size.
        return Err(AvError::BufTooSmall);
    }
    h.data_offset = off;
    h.data_len = buf.len() - off;
    Ok(h)
}

fn parse_v7(buf: &[u8]) -> Result<AvHeader, AvError> {
    let mut h = AvHeader::default();
    base(buf, &mut h)?;
    let mut header_size = V7_HEADER_SIZE_BASE;
    if h.is_video {
        header_size += V7_HEADER_SIZE_VIDEO_ADD;
    }
    if h.uses_nalu_info_structs {
        header_size += V7_HEADER_SIZE_NALU_INFO_STRUCTS_ADD;
    }
    if buf.len() < header_size {
        return Err(AvError::BufTooSmall);
    }
    h.packet_index = be16(&buf[1..]);
    h.frame_index = be16(&buf[3..]);
    let dword_2 = be32(&buf[5..]);
    h.unit_index = ((dword_2 >> 0x15) & 0x7ff) as u16;
    h.units_in_frame_total = (((dword_2 >> 0xa) & 0x7ff) + 1) as u16;
    h.units_in_frame_fec = (dword_2 & 0x3ff) as u16;
    h.codec = buf[9];
    h.key_pos = be32(&buf[0xe..]) as u64;
    if h.is_video {
        h.word_at_0x18 = be16(&buf[0x12..]);
        h.adaptive_stream_index = buf[0x14] >> 5;
    }
    h.data_offset = header_size;
    h.data_len = buf.len() - header_size;
    Ok(h)
}

/// Writes a v7 AV header. Returns the header size.
pub fn format_header_v7(buf: &mut [u8], h: &AvHeader) -> Result<usize, AvError> {
    let mut size = V7_HEADER_SIZE_BASE;
    if h.is_video {
        size += V7_HEADER_SIZE_VIDEO_ADD;
    }
    if h.uses_nalu_info_structs {
        size += V7_HEADER_SIZE_NALU_INFO_STRUCTS_ADD;
    }
    if buf.len() < size {
        return Err(AvError::BufTooSmall);
    }
    buf[0] = if h.is_video { PACKET_TYPE_VIDEO } else { PACKET_TYPE_AUDIO };
    if h.uses_nalu_info_structs {
        buf[0] |= 0x10;
    }
    buf[1..3].copy_from_slice(&h.packet_index.to_be_bytes());
    buf[3..5].copy_from_slice(&h.frame_index.to_be_bytes());
    let d = (h.units_in_frame_fec as u32 & 0x3ff)
        | (((h.units_in_frame_total as u32).wrapping_sub(1) & 0x7ff) << 0xa)
        | ((h.unit_index as u32 & 0xffff) << 0x15);
    buf[5..9].copy_from_slice(&d.to_be_bytes());
    buf[9] = h.codec;
    buf[0xa..0xe].fill(0);
    // v7 is legacy and its parser reads key_pos in network order, so write network order to
    // round-trip.
    buf[0xe..0x12].copy_from_slice(&(h.key_pos as u32).to_be_bytes());
    let mut cur = 0x12;
    if h.is_video {
        buf[cur..cur + 2].copy_from_slice(&h.word_at_0x18.to_be_bytes());
        buf[cur + 2] = h.adaptive_stream_index << 5;
        cur += 3;
    }
    if h.uses_nalu_info_structs {
        buf[cur..cur + 3].fill(0);
    }
    Ok(size)
}

// ---------------------------------------------------------------------------------------------
// Packet statistics

/// Received/lost counters feeding the congestion report: per-frame unit counts from video
/// ("generation") and audio `frame_index` sequence tracking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PacketStats {
    gen_received: u64,
    gen_lost: u64,
    seq_min: u16,
    seq_max: u16,
    seq_received: u64,
}

impl PacketStats {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_generation(&mut self, received: u64, lost: u64) {
        self.gen_received = self.gen_received.wrapping_add(received);
        self.gen_lost = self.gen_lost.wrapping_add(lost);
    }

    pub fn push_seq(&mut self, seq: u16) {
        self.seq_received += 1;
        if seq16_gt(seq, self.seq_max) {
            self.seq_max = seq;
        }
    }

    /// `(received, lost)`, reproducing its arithmetic exactly: the u16
    /// sequence span is computed in signed int and converted to u64, and when more packets were
    /// received than the span the span itself is reported as lost.
    pub fn get(&mut self, reset: bool) -> (u64, u64) {
        let seq_diff = (self.seq_max as i64 - self.seq_min as i64) as u64;
        let seq_lost = if self.seq_received > seq_diff { seq_diff } else { seq_diff - self.seq_received };
        let received = self.gen_received.wrapping_add(self.seq_received);
        let lost = self.gen_lost.wrapping_add(seq_lost);
        if reset {
            self.reset();
        }
        (received, lost)
    }

    pub fn reset(&mut self) {
        self.gen_received = 0;
        self.gen_lost = 0;
        self.seq_min = self.seq_max;
        self.seq_received = 0;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::packet::AUDIO_CODEC;
    use base64::Engine as _;

    /// A captured 174-byte AV packet.
    const PACKET: [u8; 174] = [
        0x2, 0x0, 0x2d, 0x0, 0x5, 0x0, 0xc0, 0x1c, 0x1, 0x3, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0xe4, 0x10, 0x3, 0x67,
        0x0, 0x29, 0xf3, 0x2f, 0x98, 0xf6, 0x99, 0x82, 0x83, 0x78, 0xdb, 0x29, 0x43, 0xa9, 0xe5, 0x88, 0xf2, 0x11,
        0x4, 0x20, 0xe6, 0x20, 0x96, 0xe9, 0x6, 0xee, 0xd, 0x27, 0xa1, 0x83, 0x82, 0x88, 0xe6, 0x21, 0x49, 0x2,
        0x75, 0x74, 0x32, 0x5b, 0xf6, 0xe9, 0xdc, 0x93, 0xea, 0x31, 0x88, 0xd, 0x2b, 0x4b, 0x34, 0xf9, 0xec, 0x1b,
        0x26, 0xcc, 0xbb, 0xbb, 0x81, 0xf2, 0xd9, 0x2d, 0x8e, 0xa1, 0xb9, 0xe2, 0xb3, 0xca, 0xb2, 0x7d, 0xa3, 0x31,
        0xf0, 0x42, 0xb7, 0xb6, 0x1e, 0x8f, 0x6d, 0xa2, 0x70, 0x46, 0xfd, 0x7e, 0x9b, 0x60, 0x85, 0xb0, 0xed, 0x4f,
        0x20, 0xb5, 0x1, 0x71, 0xa9, 0xaa, 0x18, 0x6b, 0x2a, 0x90, 0xf3, 0xa7, 0x84, 0x36, 0xfd, 0x6d, 0x14, 0x83,
        0x68, 0xa3, 0x9b, 0x3a, 0xc8, 0xd4, 0x3a, 0x31, 0xa0, 0x9b, 0x61, 0xde, 0xa7, 0xed, 0x46, 0xb4, 0xa3, 0xdf,
        0x3f, 0x44, 0x8f, 0xad, 0x64, 0x9, 0xfc, 0x7a, 0xe7, 0x24, 0xf0, 0xd2, 0x42, 0xd3, 0x57, 0x5a, 0x76, 0x0,
        0xc5, 0xe0, 0x93, 0xa9, 0xf5, 0x32, 0x5d, 0xee, 0xf7, 0x9d,
    ];

    #[test]
    fn av_packet_parse_v9() {
        let mut ks = KeyState::new();
        let h = parse(AvVersion::V9, &PACKET, &mut ks).unwrap();
        assert!(h.is_video);
        assert_eq!(h.packet_index, 45);
        assert_eq!(h.frame_index, 5);
        assert_eq!(h.unit_index, 6);
        assert_eq!(h.units_in_frame_total, 8);
        assert_eq!(h.units_in_frame_fec, 1);
        assert_eq!(h.codec, 3);
        assert_eq!(h.adaptive_stream_index, 0);
        assert_eq!(h.data_offset, 0x15);
        assert_eq!(h.data_len, 0x99);
    }

    #[test]
    fn av_packet_parse_v12_video_same_layout() {
        let mut ks = KeyState::new();
        let h = parse(AvVersion::V12, &PACKET, &mut ks).unwrap();
        assert_eq!((h.data_offset, h.data_len, h.unit_index), (0x15, 0x99, 6));
    }

    pub(crate) fn real_video() -> Vec<(Vec<u8>, Vec<u8>)> {
        let txt = include_str!("../testdata/real_video.txt");
        let b64 = base64::engine::general_purpose::STANDARD;
        txt.lines()
            .filter(|l| !l.starts_with('#') && !l.starts_with("handshake_key") && !l.starts_with("ecdh_secret"))
            .map(|l| {
                let (p, n) = l.split_once(' ').unwrap();
                (b64.decode(p).unwrap(), b64.decode(n).unwrap())
            })
            .collect()
    }

    /// All 24 captured packets parse as video with
    /// `data_size == sizeof(nalu_N)`, sharing one key state. The AES-CTR decrypt comparison needs
    /// gkcrypt and lives with it.
    #[test]
    fn av_packet_parse_real_video() {
        let pkts = real_video();
        assert_eq!(pkts.len(), 24);
        let mut ks = KeyState::new();
        let mut key_pos = vec![];
        for (i, (p, nalu)) in pkts.iter().enumerate() {
            let h = parse(AvVersion::V9, p, &mut ks).unwrap();
            assert!(h.is_video, "packet {i}");
            assert_eq!(h.data_len, nalu.len(), "packet {i}");
            assert_eq!(h.packet_index, i as u16);
            let expected_off = if h.uses_nalu_info_structs { 0x18 } else { 0x15 };
            assert_eq!(h.data_offset, expected_off, "packet {i}");
            key_pos.push(h.key_pos);
        }
        // Spec 7.2 decoded headers.
        assert_eq!(&key_pos[..6], &[0x80, 0x100, 0x580, 0xb10, 0xb30, 0x10c0]);
        let mut ks = KeyState::new();
        let h2 = parse(AvVersion::V9, &pkts[2].0, &mut ks).unwrap();
        assert!(h2.uses_nalu_info_structs);
        assert_eq!((h2.frame_index, h2.unit_index, h2.units_in_frame_total, h2.units_in_frame_fec), (2, 0, 18, 1));
        assert_eq!(h2.data_len, 1400);
    }

    #[test]
    fn audio_v9_v12_offsets_and_packed_fec_word() {
        // audio, frame 0x10, unit 0 of 3, fec word: unit_size 0x20, fec 1, source 2.
        let mut p = vec![0u8; 0x13 + 3 * 0x20 + 1];
        p[0] = 0x03;
        p[3..5].copy_from_slice(&0x10u16.to_be_bytes());
        p[5..9].copy_from_slice(&((2u32 << 16) | 0x2012).to_be_bytes());
        p[9] = AUDIO_CODEC;
        let mut ks = KeyState::new();
        let h = parse(AvVersion::V9, &p, &mut ks).unwrap();
        assert!(!h.is_video);
        assert_eq!((h.units_in_frame_total, h.audio_unit_size(), h.audio_fec_units(), h.audio_source_units()), (3, 0x20, 1, 2));
        assert_eq!(h.data_offset, 0x13);
        p[0x13] = 0x02;
        let h = parse(AvVersion::V12, &p, &mut ks).unwrap();
        assert!(h.is_haptics);
        assert_eq!(h.data_offset, 0x14);
        assert_eq!(h.data_len, 3 * 0x20);
    }

    #[test]
    fn rejects_short_and_non_av() {
        let mut ks = KeyState::new();
        assert_eq!(parse(AvVersion::V9, &PACKET[..0x18], &mut ks), Err(AvError::BufTooSmall));
        assert!(parse(AvVersion::V9, &PACKET[..0x19], &mut ks).is_ok());
        assert_eq!(parse(AvVersion::V9, &[0x05; 40], &mut ks), Err(AvError::InvalidType));
        assert_eq!(parse(AvVersion::V9, &[], &mut ks), Err(AvError::BufTooSmall));
        // Audio with nalu flag and too few bytes: rejected, not underflowed.
        let mut a = [0u8; 0x14];
        a[0] = 0x13;
        assert_eq!(parse(AvVersion::V9, &a, &mut ks), Err(AvError::BufTooSmall));
    }

    #[test]
    fn v7_format_parse_roundtrip() {
        let h = AvHeader {
            is_video: true,
            uses_nalu_info_structs: true,
            packet_index: 0x1234,
            frame_index: 0x0102,
            unit_index: 6,
            units_in_frame_total: 8,
            units_in_frame_fec: 1,
            codec: 3,
            word_at_0x18: 0x367,
            adaptive_stream_index: 2,
            key_pos: 0xdead_beef,
            ..Default::default()
        };
        let mut buf = [0u8; 40];
        let n = format_header_v7(&mut buf, &h).unwrap();
        assert_eq!(n, 0x18);
        let mut ks = KeyState::new();
        let p = parse(AvVersion::V7, &buf, &mut ks).unwrap();
        assert_eq!(
            (p.packet_index, p.frame_index, p.unit_index, p.units_in_frame_total, p.units_in_frame_fec),
            (0x1234, 0x0102, 6, 8, 1)
        );
        assert_eq!((p.codec, p.word_at_0x18, p.adaptive_stream_index, p.key_pos), (3, 0x367, 2, 0xdead_beef));
        assert_eq!((p.data_offset, p.data_len), (0x18, 40 - 0x18));
    }

    #[test]
    fn packet_stats_generation_and_seq() {
        let mut s = PacketStats::new();
        s.push_generation(10, 2);
        for seq in [1u16, 2, 4, 5] {
            s.push_seq(seq);
        }
        // span 0..5 = 5, received 4 -> lost 1
        assert_eq!(s.get(true), (14, 3));
        assert_eq!(s.get(false), (0, 0));
        // wraparound span
        for seq in [0xfffeu16, 0xffff, 1] {
            s.push_seq(seq);
        }
        // max stays 5 (0xfffe is older than 5), received 3 > span 0 -> lost 0
        assert_eq!(s.get(true), (3, 0));
    }
}
