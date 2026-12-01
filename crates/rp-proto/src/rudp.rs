//! RUDP: the reliable-UDP layer that carries registration, the session request and the control
//! channel when the console is reached through PSN (a holepunched UDP socket) instead of TCP on
//! the LAN.
//!
//! Nothing here touches a socket. [`Rudp`] builds packets, [`frames`] and [`find`] read them,
//! and [`Link`] keeps what an open control channel needs: the packets the console has not
//! acknowledged yet (resent until it does) and the sorting of what arrives. Whoever owns the
//! socket feeds it datagrams and the clock. Not yet checked against a console.
//!
//! A packet is one or more frames back to back. A frame is
//! `u16 0xC000|len`, `u32 MAGIC`, `u16 kind`, then `len - 8` data bytes (all big-endian),
//! where `len` counts this frame's header and data only.

use crate::packet::{be16, be32, seq16_lt};
use std::time::{Duration, Instant};

const MAGIC: u32 = 0x244F_244F;
const HEADER: usize = 8;

/// How long to wait for the answer to a handshake packet before sending it again.
pub const EXPECT_TIMEOUT: Duration = Duration::from_millis(1000);
/// How often a handshake packet is sent before giving up.
pub const EXPECT_TRIES: usize = 3;
/// An unacknowledged control message is sent again after this long.
pub const RESEND_AFTER: Duration = Duration::from_millis(400);
/// How often to call [`Link::resend`] (`RUDP_DATA_RESEND_WAKEUP_TIMEOUT_MS`).
pub const RESEND_POLL: Duration = Duration::from_millis(200);
/// Resends before a message is given up on (`RUDP_DATA_RESEND_TRIES_MAX`).
pub const RESEND_TRIES_MAX: u32 = 25;
/// Messages that may wait for an acknowledgement at once (`RUDP_SEND_BUFFER_SIZE`).
pub const SEND_BUFFER_SIZE: usize = 16;

/// Frame kinds. The high byte is the subtype.
pub mod kind {
    pub const INIT_REQUEST: u16 = 0x8030;
    pub const INIT_RESPONSE: u16 = 0xD000;
    pub const COOKIE_REQUEST: u16 = 0x9030;
    pub const COOKIE_RESPONSE: u16 = 0xA030;
    pub const SESSION_MESSAGE: u16 = 0x2030;
    pub const ACK: u16 = 0x2430;
    pub const CTRL_MESSAGE: u16 = 0x0230;
    pub const FINISH: u16 = 0xC000;
}

/// The frame would not fit: its length shares a 16-bit field with the 0xC marker, so a frame
/// is at most 4095 bytes. Nothing this client sends comes near that; a console that sends an
/// oversized cookie to echo gets this instead of a corrupt packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameTooLong;

impl std::fmt::Display for FrameTooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RUDP frame too long")
    }
}

impl std::error::Error for FrameTooLong {}

/// The sending side's state: a packet counter and the connection tag sent in the handshake.
pub struct Rudp {
    counter: u16,
    tag: u32,
}

impl Rudp {
    /// Takes two random 32-bit numbers and derives the starting counter and tag from them.
    pub fn new(random_counter: u32, random_tag: u32) -> Rudp {
        Rudp { counter: (random_counter % 0x5E00 + 0x1FF) as u16, tag: random_tag.wrapping_add(0x8000) }
    }

    fn next_counter(&mut self) -> u16 {
        let now = self.counter;
        self.counter = self.counter.wrapping_add(1);
        now
    }

    fn handshake(&mut self, kind: u16, extra: &[u8]) -> Result<Vec<u8>, FrameTooLong> {
        let mut data = Vec::with_capacity(14 + extra.len());
        data.extend_from_slice(&self.next_counter().to_be_bytes());
        data.extend_from_slice(&[0x0B, 0x01, 0x01, 0x00, 0x01, 0x00]);
        data.extend_from_slice(&self.tag.to_be_bytes());
        data.extend_from_slice(&[0x05, 0x82]);
        data.extend_from_slice(extra);
        let mut out = Vec::new();
        push_frame(&mut out, kind, &data)?;
        Ok(out)
    }

    /// First handshake packet. The console answers with `INIT_RESPONSE`.
    pub fn init(&mut self) -> Vec<u8> {
        self.handshake(kind::INIT_REQUEST, &[]).expect("fixed size")
    }

    /// Second handshake packet, echoing `Frame::cookie` of the init response. The console
    /// answers with `COOKIE_RESPONSE`.
    pub fn cookie(&mut self, cookie: &[u8]) -> Result<Vec<u8>, FrameTooLong> {
        self.handshake(kind::COOKIE_REQUEST, cookie)
    }

    /// A session message: a `SESSION_MESSAGE` frame acknowledging `remote_counter`, followed by
    /// a `CTRL_MESSAGE` frame holding `payload`.
    pub fn session(&mut self, remote_counter: u16, payload: &[u8]) -> Result<Vec<u8>, FrameTooLong> {
        let counter = self.next_counter().to_be_bytes();
        let mut out = Vec::new();
        push_frame(&mut out, kind::SESSION_MESSAGE, &[counter, remote_counter.to_be_bytes()].concat())?;
        push_frame(&mut out, kind::CTRL_MESSAGE, &[&counter[..], payload].concat())?;
        Ok(out)
    }

    /// Acknowledges everything before `remote_counter` (`Frame::next_counter` of what arrived).
    /// Does not use up a counter.
    pub fn ack(&self, remote_counter: u16) -> Vec<u8> {
        let mut data = [0u8; 6];
        data[..2].copy_from_slice(&self.counter.to_be_bytes());
        data[2..4].copy_from_slice(&remote_counter.to_be_bytes());
        data[4..].copy_from_slice(&[0x00, 0x92]);
        let mut out = Vec::new();
        push_frame(&mut out, kind::ACK, &data).expect("fixed size");
        out
    }

    /// A control-channel message. Returns the packet and the ack counter the console will
    /// send once it has it; keep the packet for resending until then ([`Link`] does).
    pub fn ctrl(&mut self, payload: &[u8]) -> Result<(Vec<u8>, u16), FrameTooLong> {
        let counter = self.next_counter().to_be_bytes();
        let mut out = Vec::new();
        push_frame(&mut out, kind::CTRL_MESSAGE, &[&counter[..], payload].concat())?;
        Ok((out, self.counter))
    }

    /// Tells the console to move to the stream connection. `nonce` is 16 random bytes.
    /// Returns the packet and its ack counter, like `ctrl`.
    pub fn switch_to_stream(&mut self, nonce: [u8; 16]) -> (Vec<u8>, u16) {
        self.ctrl(&[&[0x00, 0x00, 0x00, 0x10, 0x00, 0x0D, 0x00, 0x00][..], &nonce].concat()).expect("fixed size")
    }
}

fn push_frame(out: &mut Vec<u8>, kind: u16, data: &[u8]) -> Result<(), FrameTooLong> {
    let len = HEADER + data.len();
    if len >= 0x1000 {
        return Err(FrameTooLong);
    }
    out.extend_from_slice(&(0xC000 | len as u16).to_be_bytes());
    out.extend_from_slice(&MAGIC.to_be_bytes());
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(data);
    Ok(())
}

/// One received frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame<'a> {
    pub kind: u16,
    pub data: &'a [u8],
}

impl<'a> Frame<'a> {
    /// The high byte of `kind`, which received frames are dispatched on.
    pub fn subtype(&self) -> u8 {
        (self.kind >> 8) as u8
    }

    /// The sender's counter plus one: what to pass to `Rudp::ack`. None if the frame is too
    /// short to carry a counter.
    pub fn next_counter(&self) -> Option<u16> {
        Some(u16::from_be_bytes([*self.data.first()?, *self.data.get(1)?]).wrapping_add(1))
    }

    /// Our counter the console is acknowledging (bytes 2..4), for frames that carry one.
    pub fn acked_counter(&self) -> Option<u16> {
        Some(u16::from_be_bytes([*self.data.get(2)?, *self.data.get(3)?]))
    }

    /// For an `INIT_RESPONSE`: the bytes to echo back with `Rudp::cookie`.
    pub fn cookie(&self) -> Option<&'a [u8]> {
        self.data.get(8..)
    }

    /// For the `CTRL_MESSAGE` frame that answers a session message: the payload after the
    /// counter (an HTTP response).
    pub fn payload(&self) -> Option<&'a [u8]> {
        self.data.get(2..)
    }
}

/// Splits a received datagram into its frames. A frame whose length runs
/// past the datagram is cut at the end, and a tail shorter than a header is dropped. Parsing
/// stops at a frame without the RUDP magic: the same socket also sees the
/// console's late hole-punch probes, and nothing after such a frame can be trusted.
pub fn frames(mut packet: &[u8]) -> Vec<Frame<'_>> {
    let mut out = Vec::new();
    while packet.len() >= HEADER {
        if packet[2..6] != MAGIC.to_be_bytes() {
            break;
        }
        let len = (be16(packet) & 0x0FFF) as usize;
        let end = len.clamp(HEADER, packet.len());
        out.push(Frame { kind: be16(&packet[6..]), data: &packet[HEADER..end] });
        packet = &packet[end..];
    }
    out
}

/// What a handshake step waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// Answer to `Rudp::init`; carries the cookie.
    InitResponse,
    /// Answer to `Rudp::cookie`.
    CookieResponse,
    /// Answer to `Rudp::session`; carries the HTTP response.
    CtrlMessage,
    /// The console closing the exchange after its response was acknowledged.
    Finish,
}

impl Want {
    fn matches(self, subtype: u8) -> bool {
        match self {
            Want::InitResponse => subtype == 0xD0,
            Want::CookieResponse => subtype == 0xA0,
            Want::CtrlMessage => matches!(subtype & 0x0F, 0x2 | 0x6),
            Want::Finish => subtype == 0xC0,
        }
    }

    /// The least data the frame must carry.
    fn min_data(self) -> usize {
        match self {
            Want::InitResponse => 8,
            Want::CookieResponse | Want::CtrlMessage => 2,
            Want::Finish => 0,
        }
    }
}

/// The first frame of `datagram` of the wanted kind, if it carries enough data. A datagram of 8 bytes or fewer is not a message at all.
pub fn find(datagram: &[u8], want: Want) -> Option<Frame<'_>> {
    if datagram.len() <= HEADER {
        return None;
    }
    let frame = frames(datagram).into_iter().find(|f| want.matches(f.subtype()))?;
    (frame.data.len() >= want.min_data()).then_some(frame)
}

struct Unacked {
    ack: u16,
    packet: Vec<u8>,
    tries: u32,
    last_send: Instant,
}

/// What one received datagram amounts to.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Received {
    /// Acknowledgements to send back, in order.
    pub send: Vec<Vec<u8>>,
    /// Control-channel bytes it carried (whole control messages, header first).
    pub ctrl: Vec<u8>,
    /// The console closed the channel.
    pub finished: bool,
}

/// An open control channel over RUDP: sends control messages reliably and sorts what arrives.
pub struct Link {
    rudp: Rudp,
    /// The console's counter to acknowledge next, learned from its answers.
    remote_counter: u16,
    unacked: Vec<Unacked>,
    /// The last few control messages handed on, with the console's counter for each, to
    /// tell a repeat from a new message.
    delivered: std::collections::VecDeque<(u16, Vec<u8>)>,
}

/// How many delivered messages are remembered for spotting repeats.
const DELIVERED_MEMORY: usize = 8;

impl Link {
    pub fn new(rudp: Rudp) -> Link {
        Link { rudp, remote_counter: 0, unacked: Vec::new(), delivered: Default::default() }
    }

    /// Packs one control message for sending now and keeps it until the console acknowledges
    /// it. With [`SEND_BUFFER_SIZE`] messages already waiting it is still sent, but not kept.
    pub fn ctrl(&mut self, message: &[u8], now: Instant) -> Result<Vec<u8>, FrameTooLong> {
        let (packet, ack) = self.rudp.ctrl(message)?;
        self.keep(packet.clone(), ack, now);
        Ok(packet)
    }

    /// Like `ctrl`, for the switch-to-stream message.
    pub fn switch_to_stream(&mut self, nonce: [u8; 16], now: Instant) -> Vec<u8> {
        let (packet, ack) = self.rudp.switch_to_stream(nonce);
        self.keep(packet.clone(), ack, now);
        packet
    }

    fn keep(&mut self, packet: Vec<u8>, ack: u16, now: Instant) {
        if self.unacked.len() < SEND_BUFFER_SIZE && self.unacked.iter().all(|u| u.ack != ack) {
            self.unacked.push(Unacked { ack, packet, tries: 0, last_send: now });
        }
    }

    /// Messages still waiting for an acknowledgement.
    pub fn unacked(&self) -> usize {
        self.unacked.len()
    }

    /// The packets to send again now. Call every [`RESEND_POLL`]. A message resent
    /// [`RESEND_TRIES_MAX`] times is dropped, along with any older ones.
    pub fn resend(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.unacked.len() {
            if now.saturating_duration_since(self.unacked[i].last_send) <= RESEND_AFTER {
                i += 1;
            } else if self.unacked[i].tries >= RESEND_TRIES_MAX {
                let ack = self.unacked[i].ack;
                self.acked(ack);
                i = 0;
            } else {
                let u = &mut self.unacked[i];
                u.last_send = now;
                u.tries += 1;
                out.push(u.packet.clone());
                i += 1;
            }
        }
        out
    }

    /// The console acknowledged everything up to `ack`.
    fn acked(&mut self, ack: u16) {
        self.unacked.retain(|u| !(u.ack == ack || seq16_lt(u.ack, ack)));
    }

    /// Sorts one received datagram: frames
    /// that carry an ack counter retire our messages, frames that carry data are acknowledged
    /// (always with the first frame's counter) and their control bytes handed on.
    pub fn receive(&mut self, datagram: &[u8]) -> Received {
        let mut r = Received::default();
        if datagram.len() <= HEADER {
            return r;
        }
        let all = frames(datagram);
        let remote_counter = all.first().and_then(Frame::next_counter).unwrap_or(0);
        let mut wants_ack = false;
        for f in all {
            let subtype = f.subtype();
            if f.data.len() < 4 && subtype != 0xC0 {
                continue;
            }
            // Where the control message starts inside the frame's data.
            let offset = match subtype {
                0x12 => 8,
                0x26 => 6,
                0x36 | 0x02 => 2,
                0x24 => {
                    self.acked(f.acked_counter().unwrap_or(0));
                    continue;
                }
                0xC0 => {
                    r.finished = true;
                    continue;
                }
                _ => 4,
            };
            if matches!(subtype, 0x12 | 0x26 | 0x36) {
                self.acked(f.acked_counter().unwrap_or(0));
            }
            wants_ack = true;
            // Only a whole control message counts: its 8-byte header says how long it is.
            if let Some(msg) = f.data.get(offset..)
                && msg.len() >= 8
                && be32(msg) as usize == msg.len() - 8
            {
                // The console sends a message again when our acknowledgement was lost. The
                // control channel's cipher counts messages, so a repeat handed on would
                // garble everything after it: same counter and same bytes means a repeat.
                let counter = be16(f.data);
                if self.delivered.iter().any(|(c, m)| *c == counter && m == msg) {
                    continue;
                }
                if self.delivered.len() == DELIVERED_MEMORY {
                    self.delivered.pop_front();
                }
                self.delivered.push_back((counter, msg.to_vec()));
                r.ctrl.extend_from_slice(msg);
            }
        }
        // One acknowledgement covers the datagram (not one per frame).
        if wants_ack {
            r.send.push(self.rudp.ack(remote_counter));
        }
        r
    }

    /// First handshake packet; the console answers with [`Want::InitResponse`].
    pub fn init(&mut self) -> Vec<u8> {
        self.rudp.init()
    }

    /// Second handshake packet, echoing the cookie in the data of the init response (what
    /// [`Link::answer`] returned for [`Want::InitResponse`]).
    pub fn cookie(&mut self, init_response: &[u8]) -> Result<Vec<u8>, FrameTooLong> {
        let cookie = Frame { kind: kind::INIT_RESPONSE, data: init_response }.cookie().unwrap_or(&[]);
        self.rudp.cookie(cookie)
    }

    /// A session message carrying `request` (an HTTP request), acknowledging the console's
    /// last counter.
    pub fn request(&mut self, request: &[u8]) -> Result<Vec<u8>, FrameTooLong> {
        self.rudp.session(self.remote_counter, request)
    }

    /// Acknowledges the console's last counter. Does not use up one of ours.
    pub fn ack(&self) -> Vec<u8> {
        self.rudp.ack(self.remote_counter)
    }

    /// The data of the first frame of `datagram` that is the wanted answer, or None for
    /// anything else (a late hole-punch probe, a stray ack). The cookie and session answers
    /// also move the console's counter on.
    pub fn answer(&mut self, datagram: &[u8], want: Want) -> Option<Vec<u8>> {
        let frame = find(datagram, want)?;
        if matches!(want, Want::CookieResponse | Want::CtrlMessage) {
            self.remote_counter = frame.next_counter().unwrap_or(self.remote_counter);
        }
        Some(frame.data.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counter starts at 0x0200, tag is 0x12348000.
    fn rudp() -> Rudp {
        Rudp::new(1, 0x1234_0000)
    }

    #[test]
    fn start_values_follow_the_reference_ranges() {
        let r = Rudp::new(0x5E00 * 3 + 5, u32::MAX);
        assert_eq!(r.counter, 5 + 0x1FF);
        assert_eq!(r.tag, 0x7FFF);
        assert_eq!(Rudp::new(0x5DFF, 0).counter, 0x5DFF + 0x1FF);
    }

    #[test]
    fn init_request_bytes() {
        let mut r = rudp();
        assert_eq!(
            r.init(),
            [
                0xC0, 0x16, 0x24, 0x4F, 0x24, 0x4F, 0x80, 0x30, // len 22, magic, INIT_REQUEST
                0x02, 0x00, 0x0B, 0x01, 0x01, 0x00, 0x01, 0x00, // counter, constant
                0x12, 0x34, 0x80, 0x00, 0x05, 0x82, // tag, constant
            ]
        );
        assert_eq!(r.counter, 0x0201);
    }

    #[test]
    fn cookie_request_echoes_the_init_response() {
        let mut r = rudp();
        let response = [0xC0, 0x14, 0x24, 0x4F, 0x24, 0x4F, 0xD0, 0x00, 1, 2, 3, 4, 5, 6, 7, 8, 0xAA, 0xBB, 0xCC, 0xDD];
        let frame = frames(&response)[0];
        assert_eq!((frame.kind, frame.subtype()), (kind::INIT_RESPONSE, 0xD0));
        let cookie = frame.cookie().unwrap();
        assert_eq!(cookie, [0xAA, 0xBB, 0xCC, 0xDD]);

        let packet = r.cookie(cookie).unwrap();
        assert_eq!(packet[..2], [0xC0, 0x1A]);
        assert_eq!(packet[6..8], [0x90, 0x30]);
        assert_eq!(packet[8..22], r_handshake_data(0x0200));
        assert_eq!(packet[22..], [0xAA, 0xBB, 0xCC, 0xDD]);
    }

    fn r_handshake_data(counter: u16) -> [u8; 14] {
        let c = counter.to_be_bytes();
        [c[0], c[1], 0x0B, 0x01, 0x01, 0x00, 0x01, 0x00, 0x12, 0x34, 0x80, 0x00, 0x05, 0x82]
    }

    #[test]
    fn session_message_is_two_frames_sharing_one_counter() {
        let mut r = rudp();
        let packet = r.session(0x0A0B, b"hi").unwrap();
        assert_eq!(
            packet,
            [
                0xC0, 0x0C, 0x24, 0x4F, 0x24, 0x4F, 0x20, 0x30, 0x02, 0x00, 0x0A, 0x0B, // SESSION_MESSAGE
                0xC0, 0x0C, 0x24, 0x4F, 0x24, 0x4F, 0x02, 0x30, 0x02, 0x00, b'h', b'i', // CTRL_MESSAGE
            ]
        );
        assert_eq!(r.counter, 0x0201);
        let parsed = frames(&packet);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].acked_counter(), Some(0x0A0B));
        assert_eq!(parsed[1], Frame { kind: kind::CTRL_MESSAGE, data: &[0x02, 0x00, b'h', b'i'] });
        assert_eq!(parsed[1].payload(), Some(&b"hi"[..]));
    }

    #[test]
    fn ack_reports_both_counters_and_uses_none() {
        let r = rudp();
        assert_eq!(r.ack(0x0102), [0xC0, 0x0E, 0x24, 0x4F, 0x24, 0x4F, 0x24, 0x30, 0x02, 0x00, 0x01, 0x02, 0x00, 0x92]);
        assert_eq!(r.counter, 0x0200);
    }

    #[test]
    fn ctrl_message_returns_the_counter_its_ack_will_carry() {
        let mut r = rudp();
        let (packet, ack) = r.ctrl(&[9, 8, 7]).unwrap();
        assert_eq!(packet, [0xC0, 0x0D, 0x24, 0x4F, 0x24, 0x4F, 0x02, 0x30, 0x02, 0x00, 9, 8, 7]);
        assert_eq!(ack, 0x0201);
    }

    #[test]
    fn switch_to_stream_carries_the_nonce() {
        let mut r = rudp();
        let (packet, ack) = r.switch_to_stream([0x5A; 16]);
        assert_eq!(packet.len(), 34);
        assert_eq!(packet[..2], [0xC0, 0x22]);
        assert_eq!(packet[8..18], [0x02, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x0D, 0x00, 0x00]);
        assert_eq!(packet[18..], [0x5A; 16]);
        assert_eq!(ack, 0x0201);
    }

    #[test]
    fn counter_wraps() {
        let mut r = Rudp { counter: u16::MAX, tag: 0 };
        assert_eq!(r.ctrl(&[]).unwrap().1, 0);
    }

    #[test]
    fn an_oversized_frame_is_refused_not_corrupted() {
        let mut r = rudp();
        // 4095 is the longest frame: 8 header + 2 counter + 4085 payload.
        assert_eq!(r.ctrl(&[0; 4085]).unwrap().0.len(), 4095);
        assert_eq!(r.ctrl(&[0; 4086]), Err(FrameTooLong));
        assert_eq!(r.cookie(&[0; 5000]), Err(FrameTooLong));
        assert_eq!(r.session(0, &[0; 5000]), Err(FrameTooLong));
    }

    #[test]
    fn next_counter_is_the_senders_plus_one() {
        let packet = [0xC0, 0x0A, 0x24, 0x4F, 0x24, 0x4F, 0xA0, 0x30, 0xFF, 0xFF];
        let frame = frames(&packet)[0];
        assert_eq!(frame.subtype(), 0xA0);
        assert_eq!(frame.next_counter(), Some(0));
        assert_eq!(frame.acked_counter(), None);
        assert_eq!(frame.cookie(), None);
    }

    #[test]
    fn frames_tolerates_truncated_and_odd_packets() {
        assert!(frames(&[]).is_empty());
        assert!(frames(&[0xC0, 0x08, 0x24]).is_empty());
        // Length claims 32 bytes, only 2 data bytes arrived.
        let cut = [0xC0, 0x20, 0x24, 0x4F, 0x24, 0x4F, 0x02, 0x30, 1, 2];
        assert_eq!(frames(&cut), [Frame { kind: kind::CTRL_MESSAGE, data: &[1, 2] }]);
        // Length below the header size: an empty frame, then the rest parses as the next one.
        let short = [0xC0, 0x00, 0x24, 0x4F, 0x24, 0x4F, 0xC0, 0x00, 0xC0, 0x08, 0x24, 0x4F, 0x24, 0x4F, 0x24, 0x30, 7];
        let parsed = frames(&short);
        assert_eq!(parsed.len(), 2);
        assert_eq!((parsed[0].kind, parsed[0].data.len()), (kind::FINISH, 0));
        assert_eq!((parsed[1].kind, parsed[1].data.len()), (kind::ACK, 0));
    }

    #[test]
    fn frames_without_the_magic_are_dropped() {
        // An 88-byte hole-punch probe (starts 06 00 00 00) is not RUDP.
        let mut probe = [0u8; 88];
        probe[0] = 0x06;
        assert!(frames(&probe).is_empty());
        // A good frame followed by garbage: the good one stays, the rest goes.
        let mut packet = frame(kind::ACK, &[0, 1, 0, 2, 0, 0x92]);
        packet.extend_from_slice(&[0xC0, 0x0A, 0xDE, 0xAD, 0xBE, 0xEF, 0x02, 0x30, 1, 2]);
        assert_eq!(frames(&packet).len(), 1);
    }

    fn frame(kind: u16, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        push_frame(&mut out, kind, data).unwrap();
        out
    }

    #[test]
    fn find_picks_the_wanted_frame_and_checks_its_size() {
        let init = frame(kind::INIT_RESPONSE, &[0, 9, 0, 0, 0, 0, 0, 0, 0xAA]);
        assert_eq!(find(&init, Want::InitResponse).unwrap().cookie(), Some(&[0xAA][..]));
        assert!(find(&init, Want::CookieResponse).is_none());
        // Too little data for a cookie.
        assert!(find(&frame(kind::INIT_RESPONSE, &[0, 9, 0, 0]), Want::InitResponse).is_none());
        // The response to a session message rides behind an ack frame.
        let mut packet = frame(kind::ACK, &[0, 1, 0, 2, 0, 0x92]);
        packet.extend_from_slice(&frame(kind::CTRL_MESSAGE, &[0, 0x41, b'O', b'K']));
        let f = find(&packet, Want::CtrlMessage).unwrap();
        assert_eq!((f.payload(), f.next_counter()), (Some(&b"OK"[..]), Some(0x42)));
        // Kinds 0x26xx and 0x12xx also count as control messages (low nibble 6 or 2).
        assert!(find(&frame(0x2630, &[0, 1, 0, 2]), Want::CtrlMessage).is_some());
        assert!(find(&frame(kind::FINISH, &[]), Want::Finish).is_none(), "8 bytes is not a message");
        assert!(find(&frame(kind::FINISH, &[0]), Want::Finish).is_some());
    }

    #[test]
    fn handshake_packets_are_the_builders_and_ack_with_the_console_counter() {
        let mut l = Link::new(rudp());
        let mut r = rudp();
        assert_eq!(l.init(), r.init());
        let init = frame(kind::INIT_RESPONSE, &[0x40, 0x00, 1, 2, 3, 4, 5, 6, 0xAA, 0xBB, 0xCC, 0xDD]);
        // The init answer hands back the data the cookie request needs, and moves no counter.
        let data = l.answer(&init, Want::InitResponse).unwrap();
        assert_eq!(l.remote_counter, 0);
        assert_eq!(l.cookie(&data).unwrap(), r.cookie(&[0xAA, 0xBB, 0xCC, 0xDD]).unwrap());
        // The cookie answer carries the console's counter; the next packets acknowledge it.
        let cookie = frame(kind::COOKIE_RESPONSE, &[0x40, 0x01]);
        assert!(l.answer(&cookie, Want::CookieResponse).is_some());
        assert_eq!(l.remote_counter, 0x4002);
        assert_eq!(l.request(b"hi").unwrap(), r.session(0x4002, b"hi").unwrap());
        assert_eq!(l.ack(), r.ack(0x4002));
        assert_eq!(l.ack(), l.ack(), "an ack uses no counter");
    }

    #[test]
    fn answer_skips_other_frames_and_keeps_the_counter_for_them() {
        let mut l = Link::new(rudp());
        l.remote_counter = 7;
        assert_eq!(l.answer(&console_ack(1), Want::CtrlMessage), None);
        assert_eq!(l.answer(&frame(kind::COOKIE_RESPONSE, &[0x40]), Want::CookieResponse), None, "too short");
        assert_eq!(l.remote_counter, 7);
        let mut packet = console_ack(1);
        packet.extend_from_slice(&frame(kind::CTRL_MESSAGE, &[0x00, 0x41, b'O', b'K']));
        assert_eq!(l.answer(&packet, Want::CtrlMessage), Some(vec![0x00, 0x41, b'O', b'K']));
        assert_eq!(l.remote_counter, 0x42);
        // A finish frame ends the exchange; its counter is not needed.
        assert!(l.answer(&frame(kind::FINISH, &[0x50, 0x02]), Want::Finish).is_some());
        assert_eq!(l.remote_counter, 0x42);
    }

    fn link() -> (Link, Instant) {
        (Link::new(rudp()), Instant::now())
    }

    /// An ack frame for `counter`, as the console sends it.
    fn console_ack(counter: u16) -> Vec<u8> {
        let c = counter.to_be_bytes();
        frame(kind::ACK, &[0x40, 0x00, c[0], c[1], 0x00, 0x92])
    }

    #[test]
    fn an_unacked_message_is_resent_until_acked() {
        let (mut l, t0) = link();
        let packet = l.ctrl(&[1, 2, 3], t0).unwrap();
        assert_eq!(l.unacked(), 1);
        assert!(l.resend(t0 + RESEND_AFTER).is_empty(), "not before the timeout has passed");
        let t1 = t0 + RESEND_AFTER + Duration::from_millis(1);
        assert_eq!(l.resend(t1), std::slice::from_ref(&packet));
        assert!(l.resend(t1 + Duration::from_millis(100)).is_empty(), "the timeout restarts on a resend");
        assert_eq!(l.resend(t1 + RESEND_AFTER + Duration::from_millis(1)), [packet]);

        let r = l.receive(&console_ack(0x0201));
        assert_eq!(r, Received::default(), "a bare ack needs no answer");
        assert_eq!(l.unacked(), 0);
        assert!(l.resend(t1 + Duration::from_secs(60)).is_empty());
    }

    #[test]
    fn an_ack_retires_everything_up_to_it_and_nothing_after() {
        let (mut l, t0) = link();
        for i in 0..3 {
            l.ctrl(&[i], t0).unwrap(); // acks 0x0201, 0x0202, 0x0203
        }
        l.receive(&console_ack(0x0200));
        assert_eq!(l.unacked(), 3, "an ack for an earlier counter retires nothing");
        l.receive(&console_ack(0x0202));
        assert_eq!(l.unacked(), 1);
        assert_eq!(l.resend(t0 + Duration::from_secs(1)).len(), 1);
    }

    #[test]
    fn a_message_is_given_up_after_the_reference_number_of_resends() {
        let (mut l, t0) = link();
        l.ctrl(&[1], t0).unwrap();
        let step = RESEND_AFTER + Duration::from_millis(1);
        let mut now = t0;
        for _ in 0..RESEND_TRIES_MAX {
            now += step;
            assert_eq!(l.resend(now).len(), 1);
        }
        // A newer message goes out fresh while the old one runs out of tries.
        let newer = l.ctrl(&[2], now).unwrap();
        now += step;
        assert_eq!(l.resend(now), [newer], "the old message is dropped, the newer one resent");
        assert_eq!(l.unacked(), 1);
    }

    #[test]
    fn the_send_buffer_is_bounded() {
        let (mut l, t0) = link();
        for i in 0..SEND_BUFFER_SIZE as u8 + 4 {
            assert!(!l.ctrl(&[i], t0).unwrap().is_empty(), "still sent");
        }
        assert_eq!(l.unacked(), SEND_BUFFER_SIZE);
    }

    /// A control message (8-byte header + payload) as it sits inside a frame.
    fn ctrl_msg(msg_type: u16, payload: &[u8]) -> Vec<u8> {
        let mut m = (payload.len() as u32).to_be_bytes().to_vec();
        m.extend_from_slice(&msg_type.to_be_bytes());
        m.extend_from_slice(&[0, 0]);
        m.extend_from_slice(payload);
        m
    }

    #[test]
    fn received_control_messages_are_acked_and_handed_on() {
        let (mut l, t0) = link();
        l.ctrl(&[1], t0).unwrap(); // waits for ack 0x0201
        let msg = ctrl_msg(0x33, b"session");

        // 0x02: counter, then the message. Carries no ack for us.
        let r = l.receive(&frame(kind::CTRL_MESSAGE, &[&[0x10, 0x00][..], &msg].concat()));
        assert_eq!(r.ctrl, msg);
        assert_eq!(r.send, [l.rudp.ack(0x1001)]);
        assert_eq!(l.unacked(), 1);

        // 0x26: counter, our acked counter, 2 more bytes, then the message.
        let r = l.receive(&frame(0x2630, &[&[0x10, 0x01, 0x02, 0x01, 0, 0][..], &msg].concat()));
        assert_eq!(r.ctrl, msg);
        assert_eq!(r.send.len(), 1);
        assert_eq!(l.unacked(), 0, "0x26 acknowledges as well");

        // 0x12: the message starts at 8. 0x36: at 2, like 0x02, but it also acknowledges.
        let r = l.receive(&frame(0x1230, &[&[0x10, 0x02, 0, 0, 0, 0, 0, 0][..], &msg].concat()));
        assert_eq!(r.ctrl, msg);
        // An unknown kind: acknowledged, message looked for at 4.
        let r = l.receive(&frame(0x7730, &[&[0x10, 0x03, 0, 0][..], &msg].concat()));
        assert_eq!((r.ctrl, r.send.len()), (msg.clone(), 1));
    }

    #[test]
    fn data_that_is_not_one_whole_control_message_is_acked_but_not_handed_on() {
        let (mut l, _) = link();
        let mut msg = ctrl_msg(0x33, b"session");
        msg.pop();
        let r = l.receive(&frame(kind::CTRL_MESSAGE, &[&[0x10, 0x00][..], &msg].concat()));
        assert!(r.ctrl.is_empty());
        assert_eq!(r.send.len(), 1);
        // Too short to carry counters: skipped whole.
        assert_eq!(l.receive(&frame(kind::CTRL_MESSAGE, &[0x10, 0x00, 1])), Received::default());
    }

    #[test]
    fn every_frame_of_a_packet_is_sorted_and_acks_use_the_first_counter() {
        let (mut l, t0) = link();
        l.ctrl(&[1], t0).unwrap();
        let (a, b) = (ctrl_msg(0xFE, &[]), ctrl_msg(0x05, &[0]));
        let mut packet = console_ack(0x0201);
        packet.extend_from_slice(&frame(kind::CTRL_MESSAGE, &[&[0x20, 0x00][..], &a].concat()));
        packet.extend_from_slice(&frame(kind::CTRL_MESSAGE, &[&[0x20, 0x01][..], &b].concat()));
        let r = l.receive(&packet);
        assert_eq!(l.unacked(), 0);
        assert_eq!(r.ctrl, [a, b].concat());
        // One ack for the datagram, with the first frame's counter + 1 (0x4000 + 1).
        assert_eq!(r.send, [l.rudp.ack(0x4001)]);
        assert!(!r.finished);
    }

    #[test]
    fn a_repeated_message_is_acknowledged_but_handed_on_once() {
        let (mut l, _) = link();
        let msg = ctrl_msg(0x33, b"session");
        let packet = frame(kind::CTRL_MESSAGE, &[&[0x10, 0x00][..], &msg].concat());
        assert_eq!(l.receive(&packet).ctrl, msg);
        // Our ack was lost; the console sends the same packet again.
        let again = l.receive(&packet);
        assert!(again.ctrl.is_empty());
        assert_eq!(again.send.len(), 1, "still acknowledged, or it would come a third time");
        // The same bytes under a new counter are a new message (heartbeats all look alike).
        assert_eq!(l.receive(&frame(kind::CTRL_MESSAGE, &[&[0x10, 0x01][..], &msg].concat())).ctrl, msg);
        // An older repeat, after newer messages, is still recognised.
        assert!(l.receive(&packet).ctrl.is_empty());
    }

    #[test]
    fn a_finish_frame_closes_the_channel() {
        let (mut l, _) = link();
        assert!(l.receive(&frame(kind::FINISH, &[0, 1])).finished);
        assert!(!l.receive(&frame(kind::FINISH, &[])).finished, "8 bytes is not a message");
        let mut probe = [0u8; 88];
        probe[0] = 0x06;
        assert_eq!(l.receive(&probe), Received::default(), "a hole-punch probe is ignored");
    }
}
