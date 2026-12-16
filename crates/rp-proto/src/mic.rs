//! Microphone packets, client to console (party voice chat).
//!
//! Each packet carries three 40-byte Opus frames:
//! the new one, then the one from two packets back, then the previous one, so a single lost
//! datagram costs no audio.
//!
//! Opus settings the console expects: 48 kHz, 480-sample (10 ms)
//! frames, `OPUS_APPLICATION_RESTRICTED_LOWDELAY`, CBR at 32 kbit/s, which makes every frame
//! exactly [`FRAME_BYTES`]. Frames of any other size are dropped.
//!
//! Sealing is the Takion layer's job ([`crate::takion::Takion::send_mic`]); the header layout
//! comes from [`crate::packet`].

use crate::av::AvVersion;
use crate::packet::{AUDIO_CODEC, PACKET_TYPE_AUDIO, V7_HEADER_SIZE_BASE, V9_HEADER_SIZE_AUDIO, V12_HEADER_SIZE_AUDIO};
use crate::target::Target;

/// Opus frame size the console accepts.
pub const FRAME_BYTES: usize = 40;
/// Samples per channel in one frame at 48 kHz.
pub const FRAME_SAMPLES: usize = 480;
pub const SAMPLE_RATE: u32 = 48_000;
/// `40 * 8 * rate / frame_size`.
pub const BITRATE: u32 = (FRAME_BYTES as u32) * 8 * SAMPLE_RATE / FRAME_SAMPLES as u32;
const UNITS: usize = 3;
pub const PAYLOAD_BYTES: usize = FRAME_BYTES * UNITS;


/// The mic stream as announced in STREAMINFO (spec 5.6): channels, bits per sample, then the
/// sample rate, the frame size and a constant 1, each a big-endian u32.
pub const STREAM_INFO_HEADER: [u8; 14] = {
    let r = SAMPLE_RATE.to_be_bytes();
    let f = (FRAME_SAMPLES as u32).to_be_bytes();
    [1, 16, r[0], r[1], r[2], r[3], f[0], f[1], f[2], f[3], 0, 0, 0, 1]
};
/// FEC field (raw 10273), units total minus one, unit index 0.
const UNITS_NUMBER: u32 = (10273 & 0xffff) | (((UNITS as u32 - 1) & 0xff) << 16);

/// The type byte and the audio header of the stream's AV version.
fn header_len(av: AvVersion) -> usize {
    1 + match av {
        AvVersion::V12 => V12_HEADER_SIZE_AUDIO,
        AvVersion::V9 => V9_HEADER_SIZE_AUDIO,
        AvVersion::V7 => V7_HEADER_SIZE_BASE,
    }
}

/// Turns encoded Opus frames into mic datagrams. Keeps the two-frame history.
#[derive(Debug, Clone)]
pub struct MicPacketizer {
    header_len: usize,
    frame_index: u16,
    /// `[two back, one back]`; `None` until the first frame, which then fills both.
    history: Option<[[u8; FRAME_BYTES]; 2]>,
}

/// An unsealed datagram: GMAC and `key_pos` are zero and the payload is plaintext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicPacket {
    pub buf: Vec<u8>,
    pub payload_offset: usize,
}

impl MicPacketizer {
    pub fn new(target: Target) -> Self {
        Self { header_len: header_len(target.av_version()), frame_index: 0, history: None }
    }

    /// Builds the next datagram, or `None` if `frame` isn't exactly [`FRAME_BYTES`].
    pub fn push(&mut self, frame: &[u8]) -> Option<MicPacket> {
        let frame: [u8; FRAME_BYTES] = frame.try_into().ok()?;
        let [two_back, one_back] = *self.history.get_or_insert([frame, frame]);
        let hl = self.header_len;
        let mut buf = vec![0u8; hl + PAYLOAD_BYTES];
        buf[0] = PACKET_TYPE_AUDIO;
        buf[1..3].copy_from_slice(&self.frame_index.to_be_bytes());
        buf[3..5].copy_from_slice(&self.frame_index.wrapping_add(1).to_be_bytes());
        buf[5..9].copy_from_slice(&UNITS_NUMBER.to_be_bytes());
        buf[9] = AUDIO_CODEC;
        // 10..14 GMAC, 14..18 key_pos, 18 (and 19 on PS5) zero.
        buf[hl..hl + FRAME_BYTES].copy_from_slice(&frame);
        buf[hl + FRAME_BYTES..hl + 2 * FRAME_BYTES].copy_from_slice(&two_back);
        buf[hl + 2 * FRAME_BYTES..].copy_from_slice(&one_back);
        self.history = Some([one_back, frame]);
        self.frame_index = self.frame_index.wrapping_add(1);
        Some(MicPacket { buf, payload_offset: hl })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrate_is_32k() {
        assert_eq!(BITRATE, 32_000);
    }

    #[test]
    fn stream_info_header_bytes() {
        assert_eq!(STREAM_INFO_HEADER, [0x01, 0x10, 0x00, 0x00, 0xbb, 0x80, 0x00, 0x00, 0x01, 0xe0, 0x00, 0x00, 0x00, 0x01]);
    }

    #[test]
    fn header_layout() {
        let mut m = MicPacketizer::new(Target::Ps4_10);
        let p = m.push(&[7; FRAME_BYTES]).unwrap();
        assert_eq!(p.buf.len(), 19 + 120);
        assert_eq!(&p.buf[..10], &[3, 0, 0, 0, 1, 0x00, 0x02, 0x28, 0x21, 5]);
        assert_eq!(&p.buf[10..19], &[0; 9]);
        assert_eq!(p.payload_offset, 19);

        let p5 = MicPacketizer::new(Target::Ps5_1).push(&[7; FRAME_BYTES]).unwrap();
        assert_eq!((p5.buf.len(), p5.payload_offset, p5.buf[19]), (20 + 120, 20, 0));
    }

    #[test]
    fn carries_two_previous_frames() {
        let mut m = MicPacketizer::new(Target::Ps4_10);
        let first = m.push(&[1; FRAME_BYTES]).unwrap();
        assert!(first.buf[19..].iter().all(|&b| b == 1), "history starts as copies of the first frame");
        m.push(&[2; FRAME_BYTES]).unwrap();
        let third = m.push(&[3; FRAME_BYTES]).unwrap();
        let units: Vec<u8> = third.buf[19..].chunks(FRAME_BYTES).map(|c| c[0]).collect();
        assert_eq!(units, [3, 1, 2], "new, two back, one back");
        assert_eq!(&third.buf[1..5], &[0, 2, 0, 3]);
    }

    #[test]
    fn rejects_wrong_frame_size() {
        assert!(MicPacketizer::new(Target::Ps4_10).push(&[0; 39]).is_none());
    }

    #[test]
    fn frame_index_wraps() {
        let mut m = MicPacketizer { frame_index: u16::MAX, ..MicPacketizer::new(Target::Ps4_10) };
        let p = m.push(&[0; FRAME_BYTES]).unwrap();
        assert_eq!(&p.buf[1..5], &[0xff, 0xff, 0, 0]);
    }
}
