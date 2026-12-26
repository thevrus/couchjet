//! Every message of the wire contract (docs/web-client-plan.md, section 3): encode, decode and
//! the access-unit fragmenter. Pure: no I/O, no clock.

use rp_media::Codec;
use rp_proto::controller::ControllerState;

pub const FRAGMENT: u8 = 0x01;
pub const CONFIG: u8 = 0x10;
pub const PONG: u8 = 0x11;
pub const AGENT_STATS: u8 = 0x12;
pub const STATE: u8 = 0x13;
pub const PING: u8 = 0x20;
pub const IDR_REQUEST: u8 = 0x21;
pub const DECODED_OK: u8 = 0x22;
pub const CLIENT_STATS: u8 = 0x23;
pub const CONTROLLER: u8 = 0x30;

pub const FRAG_HEADER: usize = 32;
/// Payload bytes per fragment: a whole message is at most 16 KiB.
pub const FRAG_PAYLOAD: usize = 16352;
/// Larger access units are dropped.
pub const MAX_AU: usize = 4 * 1024 * 1024;

/// `STATE` values.
pub mod state {
    pub const DEMO: u8 = 0;
    pub const WAKING: u8 = 1;
    pub const CONNECTING: u8 = 2;
    pub const STREAMING: u8 = 3;
    pub const RECONNECTING: u8 = 4;
    pub const ENDED: u8 = 5;
}

/// The fixed part of a `FRAGMENT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragHeader {
    pub key: bool,
    pub config_id: u8,
    pub frame_seq: u32,
    pub arrival_us: u64,
    pub agent_delay_us: u32,
    pub au_len: u32,
    pub frag_index: u16,
    pub frag_count: u16,
    pub frame_index: u16,
}

impl FragHeader {
    pub fn encode(&self, out: &mut [u8; FRAG_HEADER]) {
        *out = [0; FRAG_HEADER];
        out[0] = FRAGMENT;
        out[1] = u8::from(self.key);
        out[2] = self.config_id;
        out[4..8].copy_from_slice(&self.frame_seq.to_le_bytes());
        out[8..16].copy_from_slice(&self.arrival_us.to_le_bytes());
        out[16..20].copy_from_slice(&self.agent_delay_us.to_le_bytes());
        out[20..24].copy_from_slice(&self.au_len.to_le_bytes());
        out[24..26].copy_from_slice(&self.frag_index.to_le_bytes());
        out[26..28].copy_from_slice(&self.frag_count.to_le_bytes());
        out[28..30].copy_from_slice(&self.frame_index.to_le_bytes());
    }

    /// The header and payload of one fragment, or `None` when it breaks the layout of 3.4.
    /// The agent only sends fragments: this is the player's side, kept for the tests.
    #[cfg(test)]
    pub fn decode(msg: &[u8]) -> Option<(FragHeader, &[u8])> {
        if msg.len() < FRAG_HEADER || msg[0] != FRAGMENT {
            return None;
        }
        let h = FragHeader {
            key: msg[1] & 1 != 0,
            config_id: msg[2],
            frame_seq: u32_at(msg, 4),
            arrival_us: u64_at(msg, 8),
            agent_delay_us: u32_at(msg, 16),
            au_len: u32_at(msg, 20),
            frag_index: u16_at(msg, 24),
            frag_count: u16_at(msg, 26),
            frame_index: u16_at(msg, 28),
        };
        let payload = &msg[FRAG_HEADER..];
        let au_len = h.au_len as usize;
        if au_len == 0 || au_len > MAX_AU || h.frag_count as usize != frag_count(au_len) || h.frag_index >= h.frag_count {
            return None;
        }
        if payload.len() != frag_range(au_len, h.frag_index as usize).len() {
            return None;
        }
        Some((h, payload))
    }
}

/// `ceil(au_len / FRAG_PAYLOAD)`, at least 1.
pub fn frag_count(au_len: usize) -> usize {
    au_len.div_ceil(FRAG_PAYLOAD).max(1)
}

/// The AU byte range fragment `index` carries.
pub fn frag_range(au_len: usize, index: usize) -> std::ops::Range<usize> {
    let start = (index * FRAG_PAYLOAD).min(au_len);
    start..(start + FRAG_PAYLOAD).min(au_len)
}

/// Writes fragment `index` of `au` (header from `h` with this index and count) into `out`.
pub fn write_fragment(out: &mut Vec<u8>, h: &FragHeader, au: &[u8], index: usize) {
    let mut hdr = [0u8; FRAG_HEADER];
    FragHeader {
        au_len: au.len() as u32,
        frag_index: index as u16,
        frag_count: frag_count(au.len()) as u16,
        ..*h
    }
    .encode(&mut hdr);
    out.clear();
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&au[frag_range(au.len(), index)]);
}

/// The WebCodecs codec string for a stream (3.4). `sps` is the SPS NAL with its header byte.
pub fn codec_string(codec: Codec, sps: &[u8]) -> String {
    match codec {
        Codec::H264 => match sps.get(1..4) {
            Some(b) => format!("avc1.{:02x}{:02x}{:02x}", b[0], b[1], b[2]),
            None => "avc1.42e01f".to_string(),
        },
        Codec::H265 => "hev1.1.6.L153.B0".to_string(),
        Codec::H265Hdr => "hev1.2.4.L153.B0".to_string(),
    }
}

pub fn codec_byte(codec: Codec) -> u8 {
    match codec {
        Codec::H264 => 0,
        Codec::H265 => 1,
        Codec::H265Hdr => 2,
    }
}

/// `CONFIG` (0x10).
pub fn encode_config(config_id: u8, codec: Codec, fps: u8, width: u16, height: u16, codec_str: &str, header: &[u8]) -> Vec<u8> {
    let cs = &codec_str.as_bytes()[..codec_str.len().min(255)];
    let header = &header[..header.len().min(u16::MAX as usize)];
    let mut m = Vec::with_capacity(12 + cs.len() + header.len());
    m.extend_from_slice(&[CONFIG, config_id, codec_byte(codec), fps]);
    m.extend_from_slice(&width.to_le_bytes());
    m.extend_from_slice(&height.to_le_bytes());
    m.extend_from_slice(&[cs.len() as u8, 0]);
    m.extend_from_slice(&(header.len() as u16).to_le_bytes());
    m.extend_from_slice(cs);
    m.extend_from_slice(header);
    m
}

/// `PONG` (0x11).
pub fn encode_pong(t0: u64, t1: u64, t2: u64) -> [u8; 32] {
    let mut m = [0u8; 32];
    m[0] = PONG;
    m[8..16].copy_from_slice(&t0.to_le_bytes());
    m[16..24].copy_from_slice(&t1.to_le_bytes());
    m[24..32].copy_from_slice(&t2.to_le_bytes());
    m
}

/// `AGENT_STATS` (0x12).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentStats {
    pub frames_submitted: u32,
    pub frames_sent: u32,
    pub frames_dropped: u32,
    pub idr_requests: u32,
    pub buffered_amount: u32,
}

impl AgentStats {
    pub fn encode(&self) -> [u8; 24] {
        let mut m = [0u8; 24];
        m[0] = AGENT_STATS;
        m[4..8].copy_from_slice(&self.frames_submitted.to_le_bytes());
        m[8..12].copy_from_slice(&self.frames_sent.to_le_bytes());
        m[12..16].copy_from_slice(&self.frames_dropped.to_le_bytes());
        m[16..20].copy_from_slice(&self.idr_requests.to_le_bytes());
        m[20..24].copy_from_slice(&self.buffered_amount.to_le_bytes());
        m
    }
}

/// `STATE` (0x13).
pub fn encode_state(state: u8, text: &str) -> Vec<u8> {
    let t = &text.as_bytes()[..text.len().min(u16::MAX as usize)];
    let mut m = Vec::with_capacity(4 + t.len());
    m.extend_from_slice(&[STATE, state]);
    m.extend_from_slice(&(t.len() as u16).to_le_bytes());
    m.extend_from_slice(t);
    m
}

/// `CONTROLLER` (0x30) as sent: the eight fields of 3.5.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ControllerMsg {
    pub seq: u16,
    pub buttons: u32,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
    pub l2: u8,
    pub r2: u8,
}

impl ControllerMsg {
    /// The state for `Session::set_controller`: L2/R2 have no button bit, touch, gyro, accel
    /// and orientation stay idle.
    pub fn state(&self) -> ControllerState {
        ControllerState {
            buttons: self.buttons & 0xFFFF,
            l2: self.l2,
            r2: self.r2,
            left_x: self.left_x,
            left_y: self.left_y,
            right_x: self.right_x,
            right_y: self.right_y,
            ..ControllerState::idle()
        }
    }
}

/// `CLIENT_STATS` (0x23).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClientStats {
    pub flags: u8,
    pub frames_received: u32,
    pub frames_decoded: u32,
    pub frames_drawn: u32,
    pub frames_dropped: u32,
    pub decode_errors: u32,
    pub clock_offset_us: i64,
    pub rtt_us: u32,
    /// p50 and p95 of agent, net, decode, draw, total, in microseconds.
    pub stages: [[i32; 2]; 5],
}

impl ClientStats {
    pub fn worker(&self) -> bool {
        self.flags & 1 != 0
    }
    pub fn hardware(&self) -> bool {
        self.flags & 2 != 0
    }
    pub fn synced(&self) -> bool {
        self.flags & 4 != 0
    }
    pub fn total_p50(&self) -> i32 {
        self.stages[4][0]
    }
}

/// A browser-to-agent message on the control channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Ping { t0: u64 },
    IdrRequest { reason: u8, config_id: u8, last_seq: u32 },
    DecodedOk { config_id: u8, frame_seq: u32 },
    ClientStats(ClientStats),
    Controller(ControllerMsg),
}

/// `None` for an unknown type or a message shorter than its fixed part.
pub fn decode_control(m: &[u8]) -> Option<Control> {
    let need = |n: usize| (m.len() >= n).then_some(());
    match *m.first()? {
        PING => {
            need(16)?;
            Some(Control::Ping { t0: u64_at(m, 8) })
        }
        IDR_REQUEST => {
            need(8)?;
            Some(Control::IdrRequest { reason: m[1], config_id: m[2], last_seq: u32_at(m, 4) })
        }
        DECODED_OK => {
            need(8)?;
            Some(Control::DecodedOk { config_id: m[1], frame_seq: u32_at(m, 4) })
        }
        CLIENT_STATS => {
            need(76)?;
            let mut stages = [[0i32; 2]; 5];
            for (i, s) in stages.iter_mut().enumerate() {
                s[0] = u32_at(m, 36 + i * 8) as i32;
                s[1] = u32_at(m, 40 + i * 8) as i32;
            }
            Some(Control::ClientStats(ClientStats {
                flags: m[1],
                frames_received: u32_at(m, 4),
                frames_decoded: u32_at(m, 8),
                frames_drawn: u32_at(m, 12),
                frames_dropped: u32_at(m, 16),
                decode_errors: u32_at(m, 20),
                clock_offset_us: u64_at(m, 24) as i64,
                rtt_us: u32_at(m, 32),
                stages,
            }))
        }
        CONTROLLER => {
            need(20)?;
            Some(Control::Controller(ControllerMsg {
                seq: u16_at(m, 2),
                buttons: u32_at(m, 4),
                left_x: u16_at(m, 8) as i16,
                left_y: u16_at(m, 10) as i16,
                right_x: u16_at(m, 12) as i16,
                right_y: u16_at(m, 14) as i16,
                l2: m[16],
                r2: m[17],
            }))
        }
        _ => None,
    }
}

fn u16_at(m: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([m[o], m[o + 1]])
}

fn u32_at(m: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(m[o..o + 4].try_into().unwrap_or_default())
}

fn u64_at(m: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(m[o..o + 8].try_into().unwrap_or_default())
}

/// `true` when `a` is after `b` in u32 wrapping order (3.4 rule 1).
pub fn seq_after(a: u32, b: u32) -> bool {
    a != b && a.wrapping_sub(b) < 0x8000_0000
}

#[cfg(test)]
mod tests {
    use super::*;
    use rp_proto::controller::{BUTTON_CROSS, BUTTON_DPAD_UP, BUTTON_OPTIONS};
    use std::collections::BTreeMap;

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect()
    }

    #[test]
    fn golden_controller() {
        let m = hex("30 00 01 00 41 10 00 00 01 80 ff 7f 00 00 00 01 ff 00 00 00");
        let Some(Control::Controller(c)) = decode_control(&m) else { panic!("not a controller message") };
        assert_eq!(
            c,
            ControllerMsg { seq: 1, buttons: 0x1041, left_x: -32767, left_y: 32767, right_x: 0, right_y: 256, l2: 255, r2: 0 }
        );
        let s = c.state();
        assert_eq!(s.buttons, BUTTON_CROSS | BUTTON_DPAD_UP | BUTTON_OPTIONS);
        assert_eq!((s.left_x, s.left_y, s.right_x, s.right_y, s.l2, s.r2), (-32767, 32767, 0, 256, 255, 0));
        let idle = ControllerState::idle();
        assert_eq!((s.touches, s.gyro, s.accel, s.orient), (idle.touches, idle.gyro, idle.accel, idle.orient));
        assert_eq!(s.accel, [0.0, 1.0, 0.0]);
    }

    #[test]
    fn controller_high_button_bits_are_masked() {
        let mut m = hex("30 00 01 00 41 10 00 00 01 80 ff 7f 00 00 00 01 ff 00 00 00");
        m[6] = 0xff;
        let Some(Control::Controller(c)) = decode_control(&m) else { panic!() };
        assert_eq!(c.state().buttons, 0x1041);
        assert_eq!(decode_control(&m[..19]), None);
    }

    #[test]
    fn golden_fragment_header() {
        let h = FragHeader {
            key: true,
            config_id: 2,
            frame_seq: 0x0102_0304,
            arrival_us: 1_800_000_000_000_000,
            agent_delay_us: 250,
            au_len: 20000,
            frag_index: 1,
            frag_count: 2,
            frame_index: 65535,
        };
        let mut b = [0u8; FRAG_HEADER];
        h.encode(&mut b);
        let want = hex("01 01 02 00 04 03 02 01 00 80 98 28 17 65 06 00 fa 00 00 00 20 4e 00 00 01 00 02 00 ff ff 00 00");
        assert_eq!(b.to_vec(), want);
        let au: Vec<u8> = (0..20000u32).map(|i| i as u8).collect();
        let mut msg = Vec::new();
        write_fragment(&mut msg, &h, &au, 1);
        assert_eq!(&msg[..FRAG_HEADER], &want[..]);
        assert_eq!(msg.len() - FRAG_HEADER, 3648);
        assert_eq!(&msg[FRAG_HEADER..], &au[20000 - 3648..]);
        assert_eq!(FragHeader::decode(&msg).map(|(d, _)| d), Some(h));
    }

    #[test]
    fn golden_browser_messages() {
        assert_eq!(
            decode_control(&hex("20 00 00 00 00 00 00 00 7b 80 98 28 17 65 06 00")),
            Some(Control::Ping { t0: 1_800_000_000_000_123 })
        );
        assert_eq!(
            decode_control(&hex("21 01 02 00 07 00 00 00")),
            Some(Control::IdrRequest { reason: 1, config_id: 2, last_seq: 7 })
        );
        assert_eq!(decode_control(&hex("22 02 00 00 08 00 00 00")), Some(Control::DecodedOk { config_id: 2, frame_seq: 8 }));
        assert_eq!(decode_control(&hex("22 02 00 00 08 00 00")), None);
        assert_eq!(decode_control(&hex("7f 00 00 00 00 00 00 00")), None);
        assert_eq!(decode_control(&[]), None);
    }

    #[test]
    fn client_stats_decode() {
        let mut m = vec![0u8; 76];
        m[0] = CLIENT_STATS;
        m[1] = 0b101;
        m[12..16].copy_from_slice(&120u32.to_le_bytes());
        m[24..32].copy_from_slice(&(-5000i64).to_le_bytes());
        m[68..72].copy_from_slice(&(-3i32).to_le_bytes());
        m[72..76].copy_from_slice(&9000i32.to_le_bytes());
        let Some(Control::ClientStats(s)) = decode_control(&m) else { panic!() };
        assert!(s.worker() && !s.hardware() && s.synced());
        assert_eq!((s.frames_drawn, s.clock_offset_us, s.total_p50(), s.stages[4][1]), (120, -5000, -3, 9000));
    }

    #[test]
    fn pong_state_stats_config_layouts() {
        let p = encode_pong(1, 2, 3);
        assert_eq!((p[0], p[8], p[16], p[24]), (PONG, 1, 2, 3));
        assert_eq!(encode_state(state::ENDED, "busy"), [STATE, 5, 4, 0, b'b', b'u', b's', b'y']);
        let s = AgentStats { frames_submitted: 1, frames_sent: 2, frames_dropped: 3, idr_requests: 4, buffered_amount: 5 }.encode();
        assert_eq!((s[0], s[4], s[8], s[12], s[16], s[20]), (AGENT_STATS, 1, 2, 3, 4, 5));
        let header = [0, 0, 0, 1, 0x67, 0x4d, 0x40, 0x20, 0, 0, 0, 1, 0x68, 0xee];
        let c = encode_config(1, Codec::H264, 60, 1280, 720, "avc1.4d4020", &header);
        assert_eq!(&c[..12], &[CONFIG, 1, 0, 60, 0x00, 0x05, 0xd0, 0x02, 11, 0, 14, 0]);
        assert_eq!(&c[12..23], b"avc1.4d4020");
        assert_eq!(&c[23..], &header);
    }

    #[test]
    fn codec_string_from_sps() {
        assert_eq!(codec_string(Codec::H264, &[0x67, 0x4d, 0x40, 0x20, 0x95]), "avc1.4d4020");
        assert_eq!(codec_string(Codec::H264, &[0x67, 0x64, 0x00, 0x33]), "avc1.640033");
        assert_eq!(codec_string(Codec::H265, &[]), "hev1.1.6.L153.B0");
        assert_eq!(codec_string(Codec::H265Hdr, &[]), "hev1.2.4.L153.B0");
    }

    /// A frame being rebuilt: its header and one slot per fragment.
    type Partial = (FragHeader, Vec<Option<Vec<u8>>>);

    /// The player's reassembly rules 1 to 4 (3.4), enough to check the fragmenter against.
    struct Reassembly {
        config_id: u8,
        last_delivered: Option<u32>,
        waiting_key: bool,
        partial: BTreeMap<u32, Partial>,
        delivered: Vec<(u32, Vec<u8>)>,
        dropped: u32,
        idr_requests: u32,
    }

    impl Reassembly {
        fn new(config_id: u8) -> Self {
            Self { config_id, last_delivered: None, waiting_key: true, partial: BTreeMap::new(), delivered: vec![], dropped: 0, idr_requests: 0 }
        }

        fn push(&mut self, msg: &[u8]) {
            let Some((h, payload)) = FragHeader::decode(msg) else { return };
            if h.config_id != self.config_id || self.last_delivered.is_some_and(|l| !seq_after(h.frame_seq, l)) {
                return;
            }
            if !self.partial.contains_key(&h.frame_seq) && self.partial.len() == 3 {
                let oldest = *self.partial.keys().next().unwrap();
                self.partial.remove(&oldest);
                self.dropped += 1;
            }
            let entry = self.partial.entry(h.frame_seq).or_insert_with(|| (h, vec![None; h.frag_count as usize]));
            let slot = &mut entry.1[h.frag_index as usize];
            if slot.is_none() {
                *slot = Some(payload.to_vec());
            }
            if entry.1.iter().any(Option::is_none) {
                return;
            }
            let (h, parts) = self.partial.remove(&h.frame_seq).unwrap();
            let older: Vec<u32> = self.partial.keys().copied().filter(|&s| seq_after(h.frame_seq, s)).collect();
            for s in older {
                self.partial.remove(&s);
                self.dropped += 1;
            }
            let au: Vec<u8> = parts.into_iter().flatten().flatten().collect();
            let next = self.last_delivered.map(|l| l.wrapping_add(1));
            if h.key || (!self.waiting_key && next == Some(h.frame_seq)) {
                self.waiting_key = false;
                self.last_delivered = Some(h.frame_seq);
                self.delivered.push((h.frame_seq, au));
            } else if self.waiting_key {
                self.dropped += 1;
            } else {
                self.dropped += 1;
                self.waiting_key = true;
                self.idr_requests += 1;
            }
        }
    }

    fn fragments(au: &[u8], seq: u32, key: bool) -> Vec<Vec<u8>> {
        let h = FragHeader { key, config_id: 1, frame_seq: seq, arrival_us: 7, agent_delay_us: 0, au_len: 0, frag_index: 0, frag_count: 0, frame_index: seq as u16 };
        (0..frag_count(au.len()))
            .map(|i| {
                let mut m = Vec::new();
                write_fragment(&mut m, &h, au, i);
                m
            })
            .collect()
    }

    #[test]
    fn fragment_counts_sizes_and_round_trip() {
        for (len, count) in [(1usize, 1usize), (16352, 1), (16353, 2), (100_000, 7)] {
            let au: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
            let frags = fragments(&au, 10, true);
            assert_eq!(frags.len(), count, "count for {len}");
            for (i, f) in frags.iter().enumerate() {
                assert!(f.len() <= 16384);
                let want = if i + 1 < count { FRAG_PAYLOAD } else { len - (count - 1) * FRAG_PAYLOAD };
                assert_eq!(f.len() - FRAG_HEADER, want, "fragment {i} of {len}");
            }
            let mut r = Reassembly::new(1);
            // Reverse order: unordered delivery must still rejoin.
            for f in frags.iter().rev() {
                r.push(f);
            }
            assert_eq!(r.delivered, vec![(10, au)]);
        }
    }

    #[test]
    fn missing_fragment_drops_the_frame_and_asks_for_idr() {
        let a: Vec<u8> = vec![1; 40_000];
        let b: Vec<u8> = vec![2; 40_000];
        let c: Vec<u8> = vec![3; 1_000];
        let mut r = Reassembly::new(1);
        for f in fragments(&a, 1, true) {
            r.push(&f);
        }
        // Frame 2 loses its middle fragment, frame 3 completes: 2 is dropped, 3 is a gap.
        let fb = fragments(&b, 2, false);
        r.push(&fb[0]);
        r.push(&fb[2]);
        for f in fragments(&c, 3, false) {
            r.push(&f);
        }
        assert_eq!(r.delivered.len(), 1);
        assert_eq!(r.delivered[0].0, 1);
        assert_eq!(r.dropped, 2);
        assert_eq!(r.idr_requests, 1);
        assert!(r.waiting_key);
        // The late fragment of 2 never completes it, the next key frame resumes delivery.
        r.push(&fb[1]);
        for f in fragments(&c, 4, false) {
            r.push(&f);
        }
        for f in fragments(&a, 5, true) {
            r.push(&f);
        }
        assert_eq!(r.delivered.iter().map(|d| d.0).collect::<Vec<_>>(), [1, 5]);
    }

    #[test]
    fn bad_layouts_are_rejected() {
        let au = vec![9u8; 20000];
        let f = &fragments(&au, 1, true)[1];
        assert!(FragHeader::decode(f).is_some());
        assert!(FragHeader::decode(&f[..f.len() - 1]).is_none());
        let mut g = f.clone();
        g[26] = 3; // frag_count does not match au_len
        assert!(FragHeader::decode(&g).is_none());
        let mut g = f.clone();
        g[24] = 2; // index past count
        assert!(FragHeader::decode(&g).is_none());
    }

    #[test]
    fn wrapping_seq_order() {
        assert!(seq_after(1, 0));
        assert!(seq_after(0, u32::MAX));
        assert!(!seq_after(5, 5));
        assert!(!seq_after(4, 5));
    }
}
