//! Takion transport: SCTP-like control channel plus unreliable AV packets over one UDP socket.
//!
//! Sans-IO (ADR-2): every entry point takes the current monotonic time in microseconds
//! (`now_us`) and a [`TakionSink`] that receives datagrams to transmit and events. Nothing here
//! opens sockets, spawns threads or reads a clock.
//!
//! Spec: `docs/protocol/takion.md` sections 1, 2.4, 5.1, 7. Deliberate choices:
//! - Video AV packets are NOT put through a reorder queue. They are handed
//!   to the caller as they arrive; `frame::FrameAssembler` places units by `unit_index`.
//! - The send buffer resends exactly when a packet is older than the RTO instead of on a 100 ms
//!   polling tick, so the retransmit delay is 200 ms instead of 200-300 ms.
//! - When remote crypto is set, AV payloads are decrypted in place at `key_pos + 16` before the
//!   [`TakionEvent::Av`] event.
//!
//! Crypto is abstracted behind [`PacketCrypto`]; `gkcrypt` implements it.
//!
//! The local (send) crypto and key position sit behind their own lock, shared with
//! [`FeedbackTx`], so controller feedback can be sent from another thread while this one is
//! busy in [`Takion::handle_datagram`].

use crate::av::{self, AvHeader, AvVersion};
use crate::packet::{be16, be32};
pub use crate::packet::{
    GMAC_SIZE, KeyState, PACKET_BASE_TYPE_MASK, PACKET_TYPE_AUDIO, PACKET_TYPE_CLIENT_INFO, PACKET_TYPE_CONGESTION,
    PACKET_TYPE_CONTROL, PACKET_TYPE_FEEDBACK_HISTORY, PACKET_TYPE_FEEDBACK_STATE, PACKET_TYPE_HANDSHAKE,
    PACKET_TYPE_VIDEO, seq16_gt, seq16_lt, seq32_gt, seq32_lt,
};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

// ---------------------------------------------------------------------------------------------
// Constants

pub const CHUNK_TYPE_DATA: u8 = 0;
pub const CHUNK_TYPE_INIT: u8 = 1;
pub const CHUNK_TYPE_INIT_ACK: u8 = 2;
pub const CHUNK_TYPE_DATA_ACK: u8 = 3;
pub const CHUNK_TYPE_COOKIE: u8 = 0xa;
pub const CHUNK_TYPE_COOKIE_ACK: u8 = 0xb;

pub const MESSAGE_HEADER_SIZE: usize = 0x10;
pub const COOKIE_SIZE: usize = 0x20;
pub const A_RWND: u32 = 0x19000;
pub const OUTBOUND_STREAMS: u16 = 0x64;
pub const INBOUND_STREAMS: u16 = 0x64;
pub const CRYPT_BLOCK_SIZE: usize = 16;

/// INIT datagram size: `1 + 0x10 + 0x10`.
pub const INIT_SIZE: usize = 1 + MESSAGE_HEADER_SIZE + 0x10;
/// INIT_ACK datagram size: `1 + 0x10 + 0x10 + 0x20`.
pub const INIT_ACK_SIZE: usize = 1 + MESSAGE_HEADER_SIZE + 0x10 + COOKIE_SIZE;
/// COOKIE datagram size: `1 + 0x10 + 0x20`.
pub const COOKIE_PACKET_SIZE: usize = 1 + MESSAGE_HEADER_SIZE + COOKIE_SIZE;
/// COOKIE_ACK datagram size: `1 + 0x10`.
pub const COOKIE_ACK_SIZE: usize = 1 + MESSAGE_HEADER_SIZE;
/// DATA_ACK datagram size: `1 + 0x10 + 0xc`.
pub const DATA_ACK_SIZE: usize = 1 + MESSAGE_HEADER_SIZE + 0xc;
/// Congestion datagram size.
pub const CONGESTION_PACKET_SIZE: usize = 0xf;
/// Per-datagram receive buffer; larger datagrams are truncated.
pub const MAX_DATAGRAM: usize = 1500;

/// Wait for INIT_ACK / COOKIE_ACK.
pub const EXPECT_TIMEOUT_US: u64 = 5_000_000;
/// Sends of INIT and of COOKIE before giving up.
pub const MAX_CONNECT_TRIES: u8 = 3;
/// Reliable DATA retransmit timeout.
pub const RESEND_TIMEOUT_US: u64 = 200_000;
/// Resends per DATA packet before it is dropped.
pub const RESEND_TRIES_MAX: u32 = 25;
/// Send buffer capacity.
pub const SEND_BUFFER_SIZE: usize = 1024;
/// DATA reorder queue: 2^4 = 16 entries.
pub const DATA_QUEUE_SIZE_EXP: u32 = 4;
/// AV packets held while waiting for remote crypto.
pub const POSTPONE_PACKETS_MAX: usize = 32;
/// Congestion report period.
pub const CONGESTION_INTERVAL_US: u64 = 200_000;

/// DATA chunk `data_type` byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataType {
    Protobuf = 0,
    Rumble = 7,
    PadInfo = 9,
    TriggerEffects = 11,
}

impl DataType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Protobuf),
            7 => Some(Self::Rumble),
            9 => Some(Self::PadInfo),
            11 => Some(Self::TriggerEffects),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakionError {
    BufTooSmall,
    InvalidData,
    InvalidMac,
    InvalidResponse,
    HandshakeTimeout,
    Disconnected,
    Overflow,
    Duplicate,
}

impl std::fmt::Display for TakionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::BufTooSmall => "buffer too small",
            Self::InvalidData => "invalid data",
            Self::InvalidMac => "MAC mismatch",
            Self::InvalidResponse => "invalid handshake response",
            Self::HandshakeTimeout => "handshake timed out",
            Self::Disconnected => "disconnected",
            Self::Overflow => "send buffer overflow",
            Self::Duplicate => "duplicate sequence number",
        };
        f.write_str(s)
    }
}

impl std::error::Error for TakionError {}

// ---------------------------------------------------------------------------------------------
// Crypto seam

/// Per-direction packet crypto. `gkcrypt` implements this.
pub trait PacketCrypto {
    /// 4-byte GMAC over `data` at key position `key_pos`.
    fn gmac(&mut self, key_pos: u64, data: &[u8]) -> [u8; GMAC_SIZE];
    /// XOR the keystream starting at `key_pos` into `buf` (the same
    /// operation encrypts).
    fn decrypt(&mut self, key_pos: u64, buf: &mut [u8]);
}

/// Crypto disabled: zero MAC, identity transform. For tests and `enable_crypt = false` sessions.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCrypto;

impl PacketCrypto for NoCrypto {
    fn gmac(&mut self, _key_pos: u64, _data: &[u8]) -> [u8; GMAC_SIZE] {
        [0; GMAC_SIZE]
    }
    fn decrypt(&mut self, _key_pos: u64, _buf: &mut [u8]) {}
}

/// MAC field offset for a packet base type.
pub fn mac_offset(base_type: u8) -> Option<usize> {
    match base_type {
        PACKET_TYPE_CONTROL => Some(5),
        PACKET_TYPE_VIDEO | PACKET_TYPE_AUDIO => Some(0xa),
        PACKET_TYPE_CONGESTION => Some(7),
        _ => None,
    }
}

/// key_pos field offset for a packet base type.
pub fn key_pos_offset(base_type: u8) -> Option<usize> {
    match base_type {
        PACKET_TYPE_CONTROL => Some(9),
        PACKET_TYPE_VIDEO | PACKET_TYPE_AUDIO => Some(0xe),
        PACKET_TYPE_CONGESTION => Some(0xb),
        _ => None,
    }
}

fn read_key_pos_low(buf: &[u8]) -> Result<u32, TakionError> {
    let base = *buf.first().ok_or(TakionError::BufTooSmall)? & PACKET_BASE_TYPE_MASK;
    let off = key_pos_offset(base).ok_or(TakionError::InvalidData)?;
    if buf.len() < off + 4 {
        return Err(TakionError::BufTooSmall);
    }
    Ok(be32(&buf[off..]))
}

/// Zeroes the MAC field, computes the GMAC (with
/// the key_pos field zeroed for CONTROL and CONGESTION) and writes it into the packet.
/// Returns `(new_mac, old_mac)`. With `crypt = None` the MAC field is left zeroed.
pub fn packet_mac<C: PacketCrypto + ?Sized>(
    crypt: Option<&mut C>,
    buf: &mut [u8],
    key_pos: u64,
) -> Result<([u8; GMAC_SIZE], [u8; GMAC_SIZE]), TakionError> {
    let base = *buf.first().ok_or(TakionError::BufTooSmall)? & PACKET_BASE_TYPE_MASK;
    let (mo, ko) = match (mac_offset(base), key_pos_offset(base)) {
        (Some(m), Some(k)) => (m, k),
        _ => return Err(TakionError::InvalidData),
    };
    if buf.len() < mo + GMAC_SIZE || buf.len() < ko + 4 {
        return Err(TakionError::BufTooSmall);
    }
    let mut old = [0u8; GMAC_SIZE];
    old.copy_from_slice(&buf[mo..mo + GMAC_SIZE]);
    buf[mo..mo + GMAC_SIZE].fill(0);
    if let Some(crypt) = crypt {
        let zero_kp = base == PACKET_TYPE_CONTROL || base == PACKET_TYPE_CONGESTION;
        let mut kp_tmp = [0u8; 4];
        if zero_kp {
            kp_tmp.copy_from_slice(&buf[ko..ko + 4]);
            buf[ko..ko + 4].fill(0);
        }
        let mac = crypt.gmac(key_pos, buf);
        buf[mo..mo + GMAC_SIZE].copy_from_slice(&mac);
        if zero_kp {
            buf[ko..ko + 4].copy_from_slice(&kp_tmp);
        }
    }
    let mut new = [0u8; GMAC_SIZE];
    new.copy_from_slice(&buf[mo..mo + GMAC_SIZE]);
    Ok((new, old))
}

// ---------------------------------------------------------------------------------------------
// Byte helpers

fn put16(b: &mut [u8], v: u16) {
    b[..2].copy_from_slice(&v.to_be_bytes());
}
fn put32(b: &mut [u8], v: u32) {
    b[..4].copy_from_slice(&v.to_be_bytes());
}

// ---------------------------------------------------------------------------------------------
// CONTROL message codec

/// Writes the 0x10-byte message header that follows the type byte. `payload_len` excludes the
/// 4 chunk-header bytes; the length field is `payload_len + 4`.
pub fn write_message_header(
    buf: &mut [u8],
    tag: u32,
    key_pos: u64,
    chunk_type: u8,
    chunk_flags: u8,
    payload_len: usize,
) {
    put32(&mut buf[0..], tag);
    buf[4..8].fill(0);
    put32(&mut buf[8..], key_pos as u32);
    buf[0xc] = chunk_type;
    buf[0xd] = chunk_flags;
    put16(&mut buf[0xe..], (payload_len + 4) as u16);
}

/// A parsed CONTROL message. `payload` excludes the chunk header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Message<'a> {
    pub tag: u32,
    pub key_pos_low: u32,
    pub chunk_type: u8,
    pub chunk_flags: u8,
    pub payload: &'a [u8],
}

/// Parses a CONTROL datagram (including the leading type byte). Checks the length field;
/// the caller checks the tag.
pub fn parse_message(datagram: &[u8]) -> Result<Message<'_>, TakionError> {
    if datagram.is_empty() || datagram[0] & PACKET_BASE_TYPE_MASK != PACKET_TYPE_CONTROL {
        return Err(TakionError::InvalidData);
    }
    let buf = &datagram[1..];
    if buf.len() < MESSAGE_HEADER_SIZE {
        return Err(TakionError::BufTooSmall);
    }
    let length = be16(&buf[0xe..]) as usize;
    if buf.len() != length + 0xc || length < 4 {
        return Err(TakionError::InvalidData);
    }
    Ok(Message {
        tag: be32(buf),
        key_pos_low: be32(&buf[8..]),
        chunk_type: buf[0xc],
        chunk_flags: buf[0xd],
        payload: &buf[MESSAGE_HEADER_SIZE..],
    })
}

/// INIT / INIT_ACK body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitPayload {
    pub tag: u32,
    pub a_rwnd: u32,
    pub outbound_streams: u16,
    pub inbound_streams: u16,
    pub initial_seq_num: u32,
}

impl InitPayload {
    fn write(&self, b: &mut [u8]) {
        put32(&mut b[0..], self.tag);
        put32(&mut b[4..], self.a_rwnd);
        put16(&mut b[8..], self.outbound_streams);
        put16(&mut b[0xa..], self.inbound_streams);
        put32(&mut b[0xc..], self.initial_seq_num);
    }
    fn read(b: &[u8]) -> Self {
        Self {
            tag: be32(&b[0..]),
            a_rwnd: be32(&b[4..]),
            outbound_streams: be16(&b[8..]),
            inbound_streams: be16(&b[0xa..]),
            initial_seq_num: be32(&b[0xc..]),
        }
    }
}

/// INIT datagram (sent raw, header tag = `tag_remote` which is 0 at this point).
pub fn encode_init(tag_remote: u32, init: &InitPayload) -> [u8; INIT_SIZE] {
    let mut m = [0u8; INIT_SIZE];
    m[0] = PACKET_TYPE_CONTROL;
    write_message_header(&mut m[1..], tag_remote, 0, CHUNK_TYPE_INIT, 0, 0x10);
    init.write(&mut m[1 + MESSAGE_HEADER_SIZE..]);
    m
}

/// INIT_ACK datagram (console side; used by tests).
pub fn encode_init_ack(tag: u32, init: &InitPayload, cookie: &[u8; COOKIE_SIZE]) -> [u8; INIT_ACK_SIZE] {
    let mut m = [0u8; INIT_ACK_SIZE];
    m[0] = PACKET_TYPE_CONTROL;
    write_message_header(&mut m[1..], tag, 0, CHUNK_TYPE_INIT_ACK, 0, 0x10 + COOKIE_SIZE);
    let pl = &mut m[1 + MESSAGE_HEADER_SIZE..];
    init.write(pl);
    pl[0x10..0x10 + COOKIE_SIZE].copy_from_slice(cookie);
    m
}

/// COOKIE datagram (sent raw).
pub fn encode_cookie(tag_remote: u32, cookie: &[u8; COOKIE_SIZE]) -> [u8; COOKIE_PACKET_SIZE] {
    let mut m = [0u8; COOKIE_PACKET_SIZE];
    m[0] = PACKET_TYPE_CONTROL;
    write_message_header(&mut m[1..], tag_remote, 0, CHUNK_TYPE_COOKIE, 0, COOKIE_SIZE);
    m[1 + MESSAGE_HEADER_SIZE..].copy_from_slice(cookie);
    m
}

/// COOKIE_ACK datagram (console side; used by tests).
pub fn encode_cookie_ack(tag: u32) -> [u8; COOKIE_ACK_SIZE] {
    let mut m = [0u8; COOKIE_ACK_SIZE];
    m[0] = PACKET_TYPE_CONTROL;
    write_message_header(&mut m[1..], tag, 0, CHUNK_TYPE_COOKIE_ACK, 0, 0);
    m
}

/// DATA datagram without MAC. `data_type = Some(t)` writes the normal 9-byte payload header
/// (`send_message_data`); `None` writes the 8-byte continuation header (`send_message_data_cont`).
/// Returns the datagram length.
#[allow(clippy::too_many_arguments)]
pub fn encode_data(
    out: &mut [u8],
    tag_remote: u32,
    key_pos: u64,
    chunk_flags: u8,
    seq_num: u32,
    channel: u16,
    data_type: Option<u8>,
    data: &[u8],
) -> Result<usize, TakionError> {
    let hdr = if data_type.is_some() { 9 } else { 8 };
    let len = 1 + MESSAGE_HEADER_SIZE + hdr + data.len();
    if out.len() < len {
        return Err(TakionError::BufTooSmall);
    }
    out[0] = PACKET_TYPE_CONTROL;
    write_message_header(&mut out[1..], tag_remote, key_pos, CHUNK_TYPE_DATA, chunk_flags, hdr + data.len());
    let pl = &mut out[1 + MESSAGE_HEADER_SIZE..len];
    put32(&mut pl[0..], seq_num);
    put16(&mut pl[4..], channel);
    put16(&mut pl[6..], 0);
    if let Some(t) = data_type {
        pl[8] = t;
    }
    pl[hdr..].copy_from_slice(data);
    Ok(len)
}

/// DATA_ACK datagram without MAC.
pub fn encode_data_ack(tag_remote: u32, key_pos: u64, cumulative_seq_num: u32, a_rwnd: u32) -> [u8; DATA_ACK_SIZE] {
    let mut m = [0u8; DATA_ACK_SIZE];
    m[0] = PACKET_TYPE_CONTROL;
    write_message_header(&mut m[1..], tag_remote, key_pos, CHUNK_TYPE_DATA_ACK, 0, 0xc);
    let pl = &mut m[1 + MESSAGE_HEADER_SIZE..];
    put32(&mut pl[0..], cumulative_seq_num);
    put32(&mut pl[4..], a_rwnd);
    put16(&mut pl[8..], 0);
    put16(&mut pl[0xa..], 0);
    m
}

/// Parsed DATA chunk payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataChunk<'a> {
    pub seq_num: u32,
    pub channel: u16,
    pub zero: u16,
    pub data_type: u8,
    pub data: &'a [u8],
}

impl<'a> DataChunk<'a> {
    pub fn parse(payload: &'a [u8]) -> Result<Self, TakionError> {
        if payload.len() < 9 {
            return Err(TakionError::BufTooSmall);
        }
        Ok(Self {
            seq_num: be32(payload),
            channel: be16(&payload[4..]),
            zero: be16(&payload[6..]),
            data_type: payload[8],
            data: &payload[9..],
        })
    }
}

/// Parsed DATA_ACK chunk payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataAck {
    pub cumulative_seq_num: u32,
    pub a_rwnd: u32,
    pub gap_ack_blocks: u16,
    pub dup_tsns: u16,
}

impl DataAck {
    /// Accepts only a 0xc-byte payload with zero gap blocks.
    pub fn parse(payload: &[u8]) -> Result<Self, TakionError> {
        if payload.len() != 0xc {
            return Err(TakionError::InvalidData);
        }
        let ack = Self {
            cumulative_seq_num: be32(payload),
            a_rwnd: be32(&payload[4..]),
            gap_ack_blocks: be16(&payload[8..]),
            dup_tsns: be16(&payload[0xa..]),
        };
        if payload.len() != ack.gap_ack_blocks as usize * 4 + 0xc {
            return Err(TakionError::InvalidData);
        }
        Ok(ack)
    }
}

// ---------------------------------------------------------------------------------------------
// Congestion packet and report computation

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CongestionPacket {
    pub word_0: u16,
    pub received: u16,
    pub lost: u16,
}

/// Congestion datagram with a zero MAC field. Apply [`packet_mac`] before sending.
pub fn encode_congestion(p: &CongestionPacket, key_pos: u64) -> [u8; CONGESTION_PACKET_SIZE] {
    let mut b = [0u8; CONGESTION_PACKET_SIZE];
    b[0] = PACKET_TYPE_CONGESTION;
    put16(&mut b[1..], p.word_0);
    put16(&mut b[3..], p.received);
    put16(&mut b[5..], p.lost);
    put32(&mut b[0xb..], key_pos as u32);
    b
}

/// Builds the report from accumulated counts, clamping the reported loss ratio to
/// `packet_loss_max`. Values are truncated to u16.
pub fn congestion_report(received: u64, lost: u64, packet_loss_max: f64) -> CongestionPacket {
    let total = received.wrapping_add(lost);
    let loss = if total > 0 { lost as f64 / total as f64 } else { 0.0 };
    let (mut r, mut l) = (received, lost);
    if loss > packet_loss_max {
        l = (total as f64 * packet_loss_max) as u64;
        r = total - l;
    }
    CongestionPacket { word_0: 0, received: r as u16, lost: l as u16 }
}

/// 200 ms congestion report cadence, sans-IO. Call [`CongestionControl::poll`] whenever the
/// timer from [`CongestionControl::next_timeout`] fires.
#[derive(Debug, Clone)]
pub struct CongestionControl {
    next_us: u64,
    pub packet_loss_max: f64,
    /// Last measured (unclamped) loss ratio.
    pub packet_loss: f64,
}

impl CongestionControl {
    pub fn new(now_us: u64, packet_loss_max: f64) -> Self {
        Self { next_us: now_us + CONGESTION_INTERVAL_US, packet_loss_max, packet_loss: 0.0 }
    }

    pub fn next_timeout(&self) -> u64 {
        self.next_us
    }

    /// Returns a report when the period elapsed; reads and resets `stats`.
    pub fn poll(&mut self, now_us: u64, stats: &mut av::PacketStats) -> Option<CongestionPacket> {
        if now_us < self.next_us {
            return None;
        }
        self.next_us = now_us + CONGESTION_INTERVAL_US;
        let (received, lost) = stats.get(true);
        let total = received.wrapping_add(lost);
        self.packet_loss = if total > 0 { lost as f64 / total as f64 } else { 0.0 };
        Some(congestion_report(received, lost, self.packet_loss_max))
    }
}

// ---------------------------------------------------------------------------------------------
// Reorder queue. Used for the DATA channel only.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqBits {
    U16,
    U32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropStrategy {
    /// Drop the oldest entries to make room (and rebase an empty queue on a far jump).
    Begin,
    /// Drop the new entry.
    End,
}

/// Fixed-size serial-number reorder window. Storage is allocated once in [`ReorderQueue::new`].
pub struct ReorderQueue<T> {
    bits: SeqBits,
    begin: u32,
    count: u32,
    slots: Vec<Option<T>>,
    mask: u32,
    strategy: DropStrategy,
}

impl<T> ReorderQueue<T> {
    pub fn new(bits: SeqBits, size_exp: u32, start: u32) -> Self {
        let size = 1usize << size_exp;
        let mut slots = Vec::with_capacity(size);
        slots.resize_with(size, || None);
        Self { bits, begin: start, count: 0, slots, mask: (size - 1) as u32, strategy: DropStrategy::End }
    }

    pub fn set_drop_strategy(&mut self, s: DropStrategy) {
        self.strategy = s;
    }
    pub fn size(&self) -> usize {
        self.slots.len()
    }
    pub fn count(&self) -> usize {
        self.count as usize
    }
    pub fn begin(&self) -> u32 {
        self.begin
    }

    fn gt(&self, a: u32, b: u32) -> bool {
        match self.bits {
            SeqBits::U16 => seq16_gt(a as u16, b as u16),
            SeqBits::U32 => seq32_gt(a, b),
        }
    }
    fn lt(&self, a: u32, b: u32) -> bool {
        match self.bits {
            SeqBits::U16 => seq16_lt(a as u16, b as u16),
            SeqBits::U32 => seq32_lt(a, b),
        }
    }
    fn ge(&self, a: u32, b: u32) -> bool {
        a == b || self.gt(a, b)
    }
    fn add(&self, a: u32, b: u32) -> u32 {
        match self.bits {
            SeqBits::U16 => (a as u16).wrapping_add(b as u16) as u32,
            SeqBits::U32 => a.wrapping_add(b),
        }
    }
    fn idx(&self, seq: u32) -> usize {
        (seq & self.mask) as usize
    }

    /// Inserts `item`. Items that are dropped (the new one, or old ones under
    /// [`DropStrategy::Begin`]) are passed to `on_drop`.
    pub fn push(&mut self, seq: u32, item: T, on_drop: &mut impl FnMut(u32, T)) {
        let size = self.slots.len() as u32;
        let mut end = self.add(self.begin, self.count);
        if self.ge(seq, self.begin) && self.lt(seq, end) {
            let i = self.idx(seq);
            if self.slots[i].is_some() {
                on_drop(seq, item);
            } else {
                self.slots[i] = Some(item);
            }
            return;
        }
        if self.lt(seq, self.begin) {
            on_drop(seq, item);
            return;
        }
        if !self.ge(seq, end) {
            // Exactly half the serial space away: rebase an empty BEGIN queue, else drop.
            if self.count == 0 && self.strategy == DropStrategy::Begin {
                self.begin = seq;
                end = seq;
            } else {
                on_drop(seq, item);
                return;
            }
        }
        let mut total_end = self.add(end, size - self.count);
        let new_end = self.add(seq, 1);
        if self.lt(total_end, new_end) {
            if self.strategy == DropStrategy::End {
                on_drop(seq, item);
                return;
            }
            while self.count > 0 && self.lt(total_end, new_end) {
                let b = self.begin;
                let i = self.idx(b);
                if let Some(old) = self.slots[i].take() {
                    on_drop(b, old);
                }
                self.begin = self.add(b, 1);
                self.count -= 1;
                total_end = self.add(end, size - self.count);
            }
            if self.count == 0 {
                self.begin = seq;
            }
        }
        end = self.add(self.begin, self.count);
        while self.lt(end, new_end) {
            self.count += 1;
            let i = self.idx(end);
            self.slots[i] = None;
            end = self.add(self.begin, self.count);
        }
        let i = self.idx(seq);
        self.slots[i] = Some(item);
    }

    /// Removes and returns the head if it is present.
    pub fn pull(&mut self) -> Option<(u32, T)> {
        if self.count == 0 {
            return None;
        }
        let b = self.begin;
        let i = self.idx(b);
        let item = self.slots[i].take()?;
        self.begin = self.add(b, 1);
        self.count -= 1;
        Some((b, item))
    }

    pub fn peek(&self, index: usize) -> Option<(u32, &T)> {
        if index >= self.count as usize {
            return None;
        }
        let seq = self.add(self.begin, index as u32);
        self.slots[self.idx(seq)].as_ref().map(|t| (seq, t))
    }

    /// Drops the entry at window offset `index`.
    pub fn drop_at(&mut self, index: usize, on_drop: &mut impl FnMut(u32, T)) {
        if index >= self.count as usize {
            return;
        }
        let seq = self.add(self.begin, index as u32);
        let i = self.idx(seq);
        let Some(item) = self.slots[i].take() else { return };
        on_drop(seq, item);
        if index == self.count as usize - 1 {
            loop {
                self.count -= 1;
                if self.count == 0 {
                    break;
                }
                let last = self.add(self.begin, self.count - 1);
                if self.slots[self.idx(last)].is_some() {
                    break;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Reliable send buffer

struct SendEntry {
    seq: u32,
    tries: u32,
    last_send_us: u64,
    buf: Vec<u8>,
}

/// Buffer of sent DATA packets awaiting a cumulative DATA_ACK. Packet byte buffers are recycled
/// through an internal pool, so steady-state pushes do not allocate.
pub struct SendBuffer {
    entries: Vec<SendEntry>,
    capacity: usize,
    pool: Vec<Vec<u8>>,
}

impl SendBuffer {
    pub fn new(capacity: usize) -> Self {
        Self { entries: Vec::with_capacity(capacity), capacity, pool: Vec::new() }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn contains(&self, seq: u32) -> bool {
        self.entries.iter().any(|e| e.seq == seq)
    }

    /// A byte buffer from the pool for building a packet to push.
    pub fn take_buf(&mut self) -> Vec<u8> {
        let mut b = self.pool.pop().unwrap_or_else(|| Vec::with_capacity(MAX_DATAGRAM));
        b.clear();
        b
    }

    fn recycle(&mut self, mut b: Vec<u8>) {
        b.clear();
        self.pool.push(b);
    }

    pub fn push(&mut self, seq: u32, buf: Vec<u8>, now_us: u64) -> Result<(), TakionError> {
        if self.entries.len() >= self.capacity {
            self.recycle(buf);
            return Err(TakionError::Overflow);
        }
        if self.contains(seq) {
            self.recycle(buf);
            return Err(TakionError::Duplicate);
        }
        self.entries.push(SendEntry { seq, tries: 0, last_send_us: now_us, buf });
        Ok(())
    }

    /// Removes every entry with `seq <= cumulative` (serial order). Each removed seq is passed to
    /// `acked`, in buffer order.
    pub fn ack(&mut self, cumulative: u32, acked: &mut impl FnMut(u32)) {
        let mut i = 0;
        while i < self.entries.len() {
            let s = self.entries[i].seq;
            if s == cumulative || seq32_lt(s, cumulative) {
                let e = self.entries.remove(i);
                acked(e.seq);
                self.recycle(e.buf);
            } else {
                i += 1;
            }
        }
    }

    /// Earliest time a resend is due.
    pub fn next_timeout(&self) -> Option<u64> {
        self.entries.iter().map(|e| e.last_send_us + RESEND_TIMEOUT_US + 1).min()
    }

    /// Resends packets older than the RTO through `send`; a packet that already used
    /// [`RESEND_TRIES_MAX`] resends is given up, which acks it and everything below it.
    pub fn poll(&mut self, now_us: u64, send: &mut impl FnMut(&[u8])) {
        let mut i = 0;
        while i < self.entries.len() {
            let e = &mut self.entries[i];
            if now_us.saturating_sub(e.last_send_us) > RESEND_TIMEOUT_US {
                if e.tries >= RESEND_TRIES_MAX {
                    let seq = e.seq;
                    self.ack(seq, &mut |_| {});
                    i = 0;
                    continue;
                }
                e.last_send_us = now_us;
                e.tries += 1;
                send(&e.buf);
            }
            i += 1;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Connection state machine

/// Events emitted by [`Takion`]. Borrowed data is valid only during the callback.
#[derive(Debug, PartialEq, Eq)]
pub enum TakionEvent<'a> {
    Connected,
    /// The connection ended (handshake failure, or an empty datagram, where
    /// `recv` returning 0 ends the receive loop).
    Disconnected(TakionError),
    Data { data_type: DataType, channel: u16, data: &'a [u8] },
    DataAck { seq_num: u32 },
    /// An AV packet. `data` is decrypted when remote crypto is set.
    Av { header: AvHeader, data: &'a [u8] },
}

/// Output side of the state machine. Events borrow the received datagram, which keeps the AV
/// path copy- and allocation-free; the `Takion` is mutably borrowed during the callback, so a
/// sink that needs to send (e.g. answer a DATA message) records what to do and the caller calls
/// `send_data` after `handle_datagram` returns.
pub trait TakionSink {
    fn transmit(&mut self, datagram: &[u8]);
    fn event(&mut self, event: TakionEvent<'_>);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakionState {
    Idle,
    InitSent { tries: u8, deadline_us: u64 },
    CookieSent { tries: u8, deadline_us: u64 },
    Connected,
    Closed,
}

#[derive(Debug, Clone, Copy)]
pub struct TakionConfig {
    /// Random 32-bit local tag; also the initial local DATA seq num.
    pub tag_local: u32,
    /// Protocol version: 7, 9 or 12.
    pub version: u8,
    /// When true, AV packets that arrive before remote crypto is set are postponed.
    pub enable_crypt: bool,
    pub send_buffer_capacity: usize,
}

impl TakionConfig {
    pub fn new(tag_local: u32, version: u8) -> Self {
        Self { tag_local, version, enable_crypt: true, send_buffer_capacity: SEND_BUFFER_SIZE }
    }
}

struct DataEntry {
    packet: Vec<u8>,
}

/// Outgoing crypto: the local key and the next local key position. A sealed datagram reserves
/// its key position, is encrypted and MAC'd, and goes to the sink under one lock of this, so no
/// position is used twice and datagrams leave in position order, whichever thread sends.
struct LocalCrypt<C> {
    crypt: Option<C>,
    key_pos: u64,
}

impl<C: PacketCrypto> LocalCrypt<C> {
    /// Advances the key position, including its
    /// `size + size % 16` quirk. Returns 0 without local crypto.
    fn advance(&mut self, size: usize) -> u64 {
        if self.crypt.is_none() {
            return 0;
        }
        let cur = self.key_pos;
        self.key_pos = cur + (size + size % CRYPT_BLOCK_SIZE) as u64;
        cur
    }

    /// `takion_send_feedback_packet`: header `[type, seq BE, n, key_pos BE,
    /// gmac]`, payload encrypted at `key_pos + 16`, GMAC over the whole packet with key_pos set.
    fn send_feedback(&mut self, base: u8, seq: u16, n: u8, payload: &[u8], sink: &mut impl TakionSink) -> bool {
        const HEADER: usize = 0xc;
        if self.crypt.is_none() || HEADER + payload.len() > MAX_DATAGRAM {
            return false;
        }
        let key_pos = self.advance(payload.len() + CRYPT_BLOCK_SIZE);
        let Some(crypt) = self.crypt.as_mut() else { return false };
        let mut b = [0u8; MAX_DATAGRAM];
        let len = HEADER + payload.len();
        b[0] = base;
        b[1..3].copy_from_slice(&seq.to_be_bytes());
        b[3] = n;
        b[4..8].copy_from_slice(&(key_pos as u32).to_be_bytes());
        b[HEADER..len].copy_from_slice(payload);
        crypt.decrypt(key_pos + CRYPT_BLOCK_SIZE as u64, &mut b[HEADER..len]);
        let mac = crypt.gmac(key_pos, &b[..len]);
        b[8..12].copy_from_slice(&mac);
        sink.transmit(&b[..len]);
        true
    }

    /// Header byte 3 is how many entries the payload holds: one state.
    fn send_feedback_state(&mut self, seq: u16, payload: &[u8], sink: &mut impl TakionSink) -> bool {
        self.send_feedback(PACKET_TYPE_FEEDBACK_STATE, seq, 1, payload, sink)
    }

    /// Header byte 3 is the number of events in the payload. With a lower count the console
    /// applies only that many of the newest events, so a burst (a press and its release in one
    /// packet) can lose the oldest.
    fn send_feedback_history(&mut self, seq: u16, event_count: u8, payload: &[u8], sink: &mut impl TakionSink) -> bool {
        self.send_feedback(PACKET_TYPE_FEEDBACK_HISTORY, seq, event_count, payload, sink)
    }
}

/// A panic while sealing leaves the position already advanced, never reused, so a poisoned lock
/// is safe to keep using.
fn lock_local<C>(m: &Mutex<LocalCrypt<C>>) -> MutexGuard<'_, LocalCrypt<C>> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Controller feedback send handle for a thread other than the one calling
/// [`Takion::handle_datagram`]. It shares only the local crypto with its [`Takion`], so a send
/// waits at most for another datagram being sealed, never for AV decrypt or frame work.
/// Sends nothing (returns false) before [`Takion::set_crypt`].
pub struct FeedbackTx<C> {
    local: Arc<Mutex<LocalCrypt<C>>>,
}

impl<C: PacketCrypto> FeedbackTx<C> {
    /// As [`Takion::send_feedback_state`].
    pub fn send_state(&self, seq: u16, payload: &[u8], sink: &mut impl TakionSink) -> bool {
        lock_local(&self.local).send_feedback_state(seq, payload, sink)
    }

    /// As [`Takion::send_feedback_history`].
    pub fn send_history(&self, seq: u16, event_count: u8, payload: &[u8], sink: &mut impl TakionSink) -> bool {
        lock_local(&self.local).send_feedback_history(seq, event_count, payload, sink)
    }
}

pub struct Takion<C: PacketCrypto> {
    cfg: TakionConfig,
    av_version: AvVersion,
    state: TakionState,
    tag_remote: u32,
    seq_num_local: u32,
    key_state: KeyState,
    local: Arc<Mutex<LocalCrypt<C>>>,
    crypt_remote: Option<C>,
    cookie: [u8; COOKIE_SIZE],
    send_buffer: SendBuffer,
    /// DATA messages sent but not filed for resend, because the send buffer was full.
    untracked: u64,
    data_queue: ReorderQueue<DataEntry>,
    data_pool: Vec<Vec<u8>>,
    postponed: Vec<Vec<u8>>,
}

impl<C: PacketCrypto> Takion<C> {
    pub fn new(cfg: TakionConfig) -> Result<Self, TakionError> {
        let av_version = AvVersion::from_protocol(cfg.version).ok_or(TakionError::InvalidData)?;
        Ok(Self {
            cfg,
            av_version,
            state: TakionState::Idle,
            tag_remote: 0,
            seq_num_local: cfg.tag_local,
            key_state: KeyState::new(),
            local: Arc::new(Mutex::new(LocalCrypt { crypt: None, key_pos: 0 })),
            crypt_remote: None,
            cookie: [0; COOKIE_SIZE],
            send_buffer: SendBuffer::new(cfg.send_buffer_capacity),
            untracked: 0,
            data_queue: ReorderQueue::new(SeqBits::U32, DATA_QUEUE_SIZE_EXP, 0),
            data_pool: Vec::new(),
            postponed: Vec::new(),
        })
    }

    pub fn state(&self) -> TakionState {
        self.state
    }
    pub fn tag_local(&self) -> u32 {
        self.cfg.tag_local
    }
    pub fn tag_remote(&self) -> u32 {
        self.tag_remote
    }
    pub fn send_buffer(&self) -> &SendBuffer {
        &self.send_buffer
    }
    /// DATA messages that went out but are not resent, because the send buffer was full (see
    /// [`Takion::send_data`]).
    pub fn untracked(&self) -> u64 {
        self.untracked
    }
    pub fn key_state(&self) -> KeyState {
        self.key_state
    }
    /// A send handle for controller feedback that shares this connection's local crypto.
    pub fn feedback_tx(&self) -> FeedbackTx<C> {
        FeedbackTx { local: self.local.clone() }
    }

    fn init_payload(&self) -> InitPayload {
        InitPayload {
            tag: self.cfg.tag_local,
            a_rwnd: A_RWND,
            outbound_streams: OUTBOUND_STREAMS,
            inbound_streams: INBOUND_STREAMS,
            initial_seq_num: self.cfg.tag_local,
        }
    }

    /// Starts the handshake by sending INIT.
    pub fn connect(&mut self, now_us: u64, sink: &mut impl TakionSink) {
        sink.transmit(&encode_init(self.tag_remote, &self.init_payload()));
        self.state = TakionState::InitSent { tries: 1, deadline_us: now_us + EXPECT_TIMEOUT_US };
    }

    /// Next time [`Takion::handle_timeout`] must be called.
    pub fn poll_timeout(&self) -> Option<u64> {
        match self.state {
            TakionState::InitSent { deadline_us, .. } | TakionState::CookieSent { deadline_us, .. } => {
                Some(deadline_us)
            }
            TakionState::Connected => self.send_buffer.next_timeout(),
            _ => None,
        }
    }

    pub fn handle_timeout(&mut self, now_us: u64, sink: &mut impl TakionSink) {
        match self.state {
            TakionState::InitSent { deadline_us, .. } | TakionState::CookieSent { deadline_us, .. }
                if now_us >= deadline_us =>
            {
                self.handshake_try_failed(now_us, TakionError::HandshakeTimeout, sink);
            }
            TakionState::Connected => self.send_buffer.poll(now_us, &mut |b| sink.transmit(b)),
            _ => {}
        }
    }

    /// A handshake attempt failed (timeout or unexpected datagram): resend, or give up after
    /// [`MAX_CONNECT_TRIES`] sends.
    fn handshake_try_failed(&mut self, now_us: u64, err: TakionError, sink: &mut impl TakionSink) {
        let deadline_us = now_us + EXPECT_TIMEOUT_US;
        match self.state {
            TakionState::InitSent { tries, .. } if tries < MAX_CONNECT_TRIES => {
                sink.transmit(&encode_init(self.tag_remote, &self.init_payload()));
                self.state = TakionState::InitSent { tries: tries + 1, deadline_us };
            }
            TakionState::CookieSent { tries, .. } if tries < MAX_CONNECT_TRIES => {
                sink.transmit(&encode_cookie(self.tag_remote, &self.cookie));
                self.state = TakionState::CookieSent { tries: tries + 1, deadline_us };
            }
            _ => self.fail(err, sink),
        }
    }

    fn fail(&mut self, err: TakionError, sink: &mut impl TakionSink) {
        self.state = TakionState::Closed;
        sink.event(TakionEvent::Disconnected(err));
    }

    /// Ends the connection locally; later sends return [`TakionError::Disconnected`].
    pub fn close(&mut self) {
        self.state = TakionState::Closed;
    }

    /// Feeds one received datagram. `buf` may be modified (MAC check, in-place decrypt).
    pub fn handle_datagram(&mut self, now_us: u64, buf: &mut [u8], sink: &mut impl TakionSink) {
        let len = buf.len().min(MAX_DATAGRAM);
        let buf = &mut buf[..len];
        if buf.is_empty() {
            if self.state != TakionState::Closed {
                self.fail(TakionError::Disconnected, sink);
            }
            return;
        }
        match self.state {
            TakionState::InitSent { .. } => self.handle_init_ack(now_us, buf, sink),
            TakionState::CookieSent { .. } => self.handle_cookie_ack(now_us, buf, sink),
            TakionState::Connected => self.handle_packet(buf, sink),
            TakionState::Idle | TakionState::Closed => {}
        }
    }

    fn handle_init_ack(&mut self, now_us: u64, buf: &mut [u8], sink: &mut impl TakionSink) {
        // Larger datagrams are truncated to INIT_ACK_SIZE.
        let buf = &buf[..buf.len().min(INIT_ACK_SIZE)];
        let parsed = (|| {
            if buf.len() < INIT_ACK_SIZE || buf[0] != PACKET_TYPE_CONTROL {
                return Err(TakionError::InvalidResponse);
            }
            let msg = parse_message(buf).map_err(|_| TakionError::InvalidResponse)?;
            if msg.tag != self.cfg.tag_local
                || msg.chunk_type != CHUNK_TYPE_INIT_ACK
                || msg.chunk_flags != 0
                || msg.payload.len() != 0x10 + COOKIE_SIZE
            {
                return Err(TakionError::InvalidResponse);
            }
            self.key_state.request_pos(msg.key_pos_low, true);
            Ok((InitPayload::read(msg.payload), &msg.payload[0x10..]))
        })();
        let (init_ack, cookie) = match parsed {
            Ok(v) => v,
            Err(e) => return self.handshake_try_failed(now_us, e, sink),
        };
        if init_ack.tag == 0 {
            return self.fail(TakionError::InvalidResponse, sink);
        }
        self.tag_remote = init_ack.tag;
        if init_ack.outbound_streams == 0
            || init_ack.inbound_streams == 0
            || init_ack.outbound_streams > INBOUND_STREAMS
            || init_ack.inbound_streams < OUTBOUND_STREAMS
        {
            return self.fail(TakionError::InvalidResponse, sink);
        }
        self.cookie.copy_from_slice(cookie);
        // The expected first remote DATA seq num is the remote tag, not initial_seq_num.
        self.data_queue = ReorderQueue::new(SeqBits::U32, DATA_QUEUE_SIZE_EXP, self.tag_remote);
        sink.transmit(&encode_cookie(self.tag_remote, &self.cookie));
        self.state = TakionState::CookieSent { tries: 1, deadline_us: now_us + EXPECT_TIMEOUT_US };
    }

    fn handle_cookie_ack(&mut self, now_us: u64, buf: &mut [u8], sink: &mut impl TakionSink) {
        // A duplicate INIT_ACK is skipped and the next datagram is read.
        if buf.len() > 0xd && buf[0xd] == CHUNK_TYPE_INIT_ACK {
            if let TakionState::CookieSent { tries, .. } = self.state {
                self.state = TakionState::CookieSent { tries, deadline_us: now_us + EXPECT_TIMEOUT_US };
            }
            return;
        }
        let buf = &buf[..buf.len().min(COOKIE_ACK_SIZE)];
        let ok = buf.len() >= COOKIE_ACK_SIZE
            && buf[0] == PACKET_TYPE_CONTROL
            && match parse_message(buf) {
                Ok(msg) => {
                    self.key_state.request_pos(msg.key_pos_low, true);
                    msg.tag == self.cfg.tag_local
                        && msg.chunk_type == CHUNK_TYPE_COOKIE_ACK
                        && msg.chunk_flags == 0
                        && msg.payload.is_empty()
                }
                Err(_) => false,
            };
        if !ok {
            return self.handshake_try_failed(now_us, TakionError::InvalidResponse, sink);
        }
        self.state = TakionState::Connected;
        sink.event(TakionEvent::Connected);
    }

    /// Verifies the MAC when remote crypto is set.
    fn check_mac(&mut self, buf: &mut [u8]) -> Result<(), TakionError> {
        let Some(crypt) = self.crypt_remote.as_mut() else { return Ok(()) };
        let low = read_key_pos_low(buf)?;
        let key_pos = self.key_state.request_pos(low, false);
        let (expected, got) = packet_mac(Some(crypt), buf, key_pos)?;
        if expected != got {
            return Err(TakionError::InvalidMac);
        }
        self.key_state.commit(key_pos);
        Ok(())
    }

    fn handle_packet(&mut self, buf: &mut [u8], sink: &mut impl TakionSink) {
        let base = buf[0] & PACKET_BASE_TYPE_MASK;
        if self.check_mac(buf).is_err() {
            return;
        }
        match base {
            PACKET_TYPE_CONTROL => self.handle_message(buf, sink),
            PACKET_TYPE_VIDEO | PACKET_TYPE_AUDIO => {
                if self.cfg.enable_crypt && self.crypt_remote.is_none() {
                    if self.postponed.len() < POSTPONE_PACKETS_MAX {
                        let mut v = self.data_pool.pop().unwrap_or_default();
                        v.clear();
                        v.extend_from_slice(buf);
                        self.postponed.push(v);
                    }
                } else {
                    self.handle_av(buf, sink);
                }
            }
            _ => {}
        }
    }

    fn handle_av(&mut self, buf: &mut [u8], sink: &mut impl TakionSink) {
        let Ok(header) = av::parse(self.av_version, buf, &mut self.key_state) else { return };
        let data = &mut buf[header.data_offset..header.data_offset + header.data_len];
        if let Some(c) = self.crypt_remote.as_mut() {
            c.decrypt(header.key_pos + CRYPT_BLOCK_SIZE as u64, data);
        }
        sink.event(TakionEvent::Av { header, data });
    }

    fn handle_message(&mut self, buf: &[u8], sink: &mut impl TakionSink) {
        let Ok(msg) = parse_message(buf) else { return };
        self.key_state.request_pos(msg.key_pos_low, true);
        if msg.tag != self.cfg.tag_local {
            return;
        }
        match msg.chunk_type {
            CHUNK_TYPE_DATA => {
                let Ok(chunk) = DataChunk::parse(msg.payload) else { return };
                let mut v = self.data_pool.pop().unwrap_or_default();
                v.clear();
                v.extend_from_slice(buf);
                let pool = &mut self.data_pool;
                self.data_queue.push(chunk.seq_num, DataEntry { packet: v }, &mut |_, e| pool.push(e.packet));
                self.flush_data_queue(sink);
            }
            CHUNK_TYPE_DATA_ACK => {
                let Ok(ack) = DataAck::parse(msg.payload) else { return };
                self.send_buffer.ack(ack.cumulative_seq_num, &mut |seq_num| {
                    sink.event(TakionEvent::DataAck { seq_num })
                });
            }
            _ => {}
        }
    }

    fn flush_data_queue(&mut self, sink: &mut impl TakionSink) {
        let mut last = None;
        while let Some((seq, entry)) = self.data_queue.pull() {
            last = Some(seq);
            // Already validated on push.
            if let Ok(msg) = parse_message(&entry.packet)
                && let Ok(chunk) = DataChunk::parse(msg.payload)
                && let Some(data_type) = DataType::from_u8(chunk.data_type)
            {
                sink.event(TakionEvent::Data { data_type, channel: chunk.channel, data: chunk.data });
            }
            self.data_pool.push(entry.packet);
        }
        if let Some(seq) = last {
            self.send_data_ack(seq, sink);
        }
    }

    fn send_data_ack(&mut self, seq: u32, sink: &mut impl TakionSink) {
        let mut l = lock_local(&self.local);
        let key_pos = l.advance(DATA_ACK_SIZE);
        let mut b = encode_data_ack(self.tag_remote, key_pos, seq, A_RWND);
        let _ = packet_mac(l.crypt.as_mut(), &mut b, key_pos);
        sink.transmit(&b);
    }

    /// Sends a reliable DATA message (data_type byte 0).
    /// Returns its seq num whenever the datagram went out. It is filed for resend until acked,
    /// except when the send buffer is full: then it is sent once, never resent and never reported
    /// in a [`TakionEvent::DataAck`], and [`Takion::untracked`] counts it.
    pub fn send_data(
        &mut self,
        now_us: u64,
        chunk_flags: u8,
        channel: u16,
        data: &[u8],
        sink: &mut impl TakionSink,
    ) -> Result<u32, TakionError> {
        self.send_data_inner(now_us, chunk_flags, channel, Some(0), data, sink)
    }

    /// Continuation fragment without the data_type byte (`send_message_data_cont`).
    pub fn send_data_cont(
        &mut self,
        now_us: u64,
        chunk_flags: u8,
        channel: u16,
        data: &[u8],
        sink: &mut impl TakionSink,
    ) -> Result<u32, TakionError> {
        self.send_data_inner(now_us, chunk_flags, channel, None, data, sink)
    }

    /// Sends one message that may exceed a datagram, fragmented like a BIG
    /// send: `mtu = path_mtu - 50`; while `mtu < remaining + 26`
    /// send `mtu - 26` bytes (first piece, `send_data`, flags 0) or `mtu - 25` bytes
    /// (`send_data_cont`, flags 0); the final piece goes with flags 1 through `send_data` if it is
    /// the only piece, else `send_data_cont`. `path_mtu` is `min(mtu_in, mtu_out)`.
    /// Returns the seq num of the last piece.
    pub fn send_data_fragmented(
        &mut self,
        now_us: u64,
        path_mtu: usize,
        channel: u16,
        data: &[u8],
        sink: &mut impl TakionSink,
    ) -> Result<u32, TakionError> {
        let mtu = path_mtu.checked_sub(50).filter(|&m| m > 26).ok_or(TakionError::InvalidData)?;
        let mut rest = data;
        let mut first = true;
        let mut seq = 0;
        while mtu < rest.len() + 26 {
            let (piece, tail) = rest.split_at(if first { mtu - 26 } else { mtu - 25 }.min(rest.len()));
            seq = if first {
                self.send_data(now_us, 0, channel, piece, sink)?
            } else {
                self.send_data_cont(now_us, 0, channel, piece, sink)?
            };
            first = false;
            rest = tail;
        }
        if !rest.is_empty() {
            seq = if first {
                self.send_data(now_us, 1, channel, rest, sink)?
            } else {
                self.send_data_cont(now_us, 1, channel, rest, sink)?
            };
        }
        Ok(seq)
    }

    fn send_data_inner(
        &mut self,
        now_us: u64,
        chunk_flags: u8,
        channel: u16,
        data_type: Option<u8>,
        data: &[u8],
        sink: &mut impl TakionSink,
    ) -> Result<u32, TakionError> {
        if self.state != TakionState::Connected {
            return Err(TakionError::Disconnected);
        }
        let mut l = lock_local(&self.local);
        let key_pos = l.advance(data.len());
        let seq = self.seq_num_local;
        self.seq_num_local = seq.wrapping_add(1);
        let mut b = self.send_buffer.take_buf();
        b.resize(1 + MESSAGE_HEADER_SIZE + 9 + data.len(), 0);
        let len = encode_data(&mut b, self.tag_remote, key_pos, chunk_flags, seq, channel, data_type, data)?;
        b.truncate(len);
        packet_mac(l.crypt.as_mut(), &mut b, key_pos)?;
        sink.transmit(&b);
        drop(l);
        // The seq is fresh, so only a full buffer refuses it; the datagram is out either way.
        if self.send_buffer.push(seq, b, now_us).is_err() {
            self.untracked += 1;
        }
        Ok(seq)
    }

    /// Sends a congestion report (MAC'ed, fire-and-forget).
    pub fn send_congestion(&mut self, packet: &CongestionPacket, sink: &mut impl TakionSink) {
        let mut l = lock_local(&self.local);
        let key_pos = l.advance(CONGESTION_PACKET_SIZE);
        let mut b = encode_congestion(packet, key_pos);
        let _ = packet_mac(l.crypt.as_mut(), &mut b, key_pos);
        sink.transmit(&b);
    }

    /// FEEDBACK_STATE (type 6) packet around a `controller::OutgoingFeedback::State` payload.
    /// Returns false (nothing sent) before local crypto is installed.
    pub fn send_feedback_state(&mut self, seq: u16, payload: &[u8], sink: &mut impl TakionSink) -> bool {
        lock_local(&self.local).send_feedback_state(seq, payload, sink)
    }

    /// FEEDBACK_HISTORY (type 1) packet; `event_count` goes into header byte 3.
    pub fn send_feedback_history(
        &mut self,
        seq: u16,
        event_count: u8,
        payload: &[u8],
        sink: &mut impl TakionSink,
    ) -> bool {
        lock_local(&self.local).send_feedback_history(seq, event_count, payload, sink)
    }

    /// Seals and sends one mic datagram.
    /// Returns false (nothing sent) before local crypto is installed.
    pub fn send_mic(&mut self, packet: crate::mic::MicPacket, sink: &mut impl TakionSink) -> bool {
        let mut l = lock_local(&self.local);
        if l.crypt.is_none() {
            return false;
        }
        let key_pos = l.advance(packet.key_stream_len());
        let Some(crypt) = l.crypt.as_mut() else { return false };
        let crypt = std::cell::RefCell::new(crypt);
        let b = packet.seal(
            key_pos,
            |pos, buf| crypt.borrow_mut().decrypt(pos, buf),
            |pos, data| crypt.borrow_mut().gmac(pos, data),
        );
        sink.transmit(&b);
        true
    }

    /// Installs crypto. When remote crypto becomes available, queued
    /// DATA packets have their MACs re-checked (invalid ones dropped) and postponed AV packets
    /// are processed.
    pub fn set_crypt(&mut self, local: C, remote: C, sink: &mut impl TakionSink) {
        let had_remote = self.crypt_remote.is_some();
        lock_local(&self.local).crypt = Some(local);
        self.crypt_remote = Some(remote);
        if had_remote {
            return;
        }
        if self.cfg.enable_crypt {
            let mut i = 0;
            while i < self.data_queue.count() {
                let bad = match self.data_queue.peek(i) {
                    Some((_, e)) => {
                        let mut tmp = [0u8; MAX_DATAGRAM];
                        let n = e.packet.len();
                        tmp[..n].copy_from_slice(&e.packet);
                        self.check_mac(&mut tmp[..n]).is_err()
                    }
                    None => false,
                };
                if bad {
                    let pool = &mut self.data_pool;
                    self.data_queue.drop_at(i, &mut |_, e| pool.push(e.packet));
                }
                i += 1;
            }
        }
        let postponed = std::mem::take(&mut self.postponed);
        for mut p in postponed {
            if self.state == TakionState::Connected {
                self.handle_packet(&mut p, sink);
            }
            self.data_pool.push(p);
        }
    }
}

// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // ---- seqnum ----

    #[test]
    fn seqnum_16() {
        for a in 0..=u16::MAX {
            let b = a.wrapping_add(1);
            assert!(seq16_gt(b, a) && seq16_lt(a, b) && !seq16_gt(a, b) && !seq16_lt(b, a));
            let b = a.wrapping_add(0xfff);
            assert!(seq16_gt(b, a) && seq16_lt(a, b) && !seq16_gt(a, b) && !seq16_lt(b, a));
        }
        assert!(seq16_gt(1, 0xfff5));
        assert!(!seq16_gt(0xfff5, 1));
        // Exactly half apart: neither.
        assert!(!seq16_lt(0, 0x8000) && !seq16_gt(0, 0x8000));
    }

    #[test]
    fn seqnum_32() {
        assert!(seq32_gt(1, 0));
        assert!(seq32_lt(0, 1));
        assert!(seq32_gt(1, 0xfffffff5));
        assert!(!seq32_gt(0xfffffff5, 1));
        assert!(seq32_lt(0xfffffff5, 1));
        assert!(!seq32_lt(1, 0xfffffff5));
    }

    #[test]
    fn key_state_wraps_high_word() {
        let mut ks = KeyState::new();
        assert_eq!(ks.request_pos(0xffff_ff00, true), 0xffff_ff00);
        assert_eq!(ks.request_pos(0x10, true), 0x1_0000_0010);
        // Slightly older packet across the wrap goes back to the old high word.
        assert_eq!(ks.request_pos(0xffff_fff0, false), 0xffff_fff0);
        assert_eq!(ks.request_pos(0x20, false), 0x1_0000_0020);
    }

    // ---- reorder queue ----

    #[derive(Default)]
    struct DropRecord {
        count: [u64; 16],
        seq: [u32; 16],
    }

    impl DropRecord {
        fn cb(&mut self) -> impl FnMut(u32, usize) + '_ {
            |seq, v| {
                self.count[v] += 1;
                self.seq[v] = seq;
            }
        }
    }

    #[test]
    fn reorder_queue_16() {
        let mut q = ReorderQueue::<usize>::new(SeqBits::U16, 2, 42);
        assert_eq!(q.size(), 4);
        assert_eq!(q.count(), 0);
        q.set_drop_strategy(DropStrategy::End);
        let mut rec = DropRecord::default();

        assert!(q.pull().is_none());
        q.push(42, 0, &mut rec.cb());
        assert_eq!(q.count(), 1);
        assert_eq!(q.pull(), Some((42, 0)));
        assert_eq!(q.count(), 0);
        assert_eq!(rec.count[0], 0);

        // outdated
        q.push(42, 0, &mut rec.cb());
        assert_eq!(q.count(), 0);
        assert_eq!((rec.count[0], rec.seq[0]), (1, 42));
        rec = DropRecord::default();

        q.push(46, 1, &mut rec.cb());
        assert!(q.pull().is_none());
        q.push(45, 2, &mut rec.cb());
        assert!(q.pull().is_none());
        q.push(44, 3, &mut rec.cb());
        assert!(q.pull().is_none());
        q.push(43, 4, &mut rec.cb());
        assert!(rec.count.iter().all(|&c| c == 0));

        // full, END strategy drops the new element
        q.push(47, 5, &mut rec.cb());
        for (i, &c) in rec.count.iter().enumerate() {
            assert_eq!(c, if i == 5 { 1 } else { 0 });
        }
        assert_eq!(rec.seq[5], 47);
        rec = DropRecord::default();

        // BEGIN strategy drops the oldest
        q.set_drop_strategy(DropStrategy::Begin);
        q.push(47, 5, &mut rec.cb());
        for (i, &c) in rec.count.iter().enumerate() {
            assert_eq!(c, if i == 4 { 1 } else { 0 });
        }
        assert_eq!(rec.seq[4], 43);
        rec = DropRecord::default();

        assert_eq!(q.pull(), Some((44, 3)));
        assert_eq!(q.pull(), Some((45, 2)));
        assert_eq!(q.pull(), Some((46, 1)));
        assert_eq!(q.pull(), Some((47, 5)));
        assert!(q.pull().is_none());
        assert_eq!(q.count(), 0);
        assert!(rec.count.iter().all(|&c| c == 0));

        // far jump relocates the queue
        q.push(1337, 6, &mut rec.cb());
        assert_eq!(q.count(), 1);
        assert!(rec.count.iter().all(|&c| c == 0));
        assert_eq!(q.pull(), Some((1337, 6)));
        assert_eq!(q.count(), 0);

        q.push(1338, 7, &mut rec.cb());
        assert_eq!(q.count(), 1);
        q.push(2000, 8, &mut rec.cb());
        assert_eq!(q.count(), 1);
        for (i, &c) in rec.count.iter().enumerate() {
            assert_eq!(c, if i == 7 { 1 } else { 0 });
        }
        assert_eq!(rec.seq[7], 1338);
        assert_eq!(q.pull(), Some((2000, 8)));
        assert_eq!(q.count(), 0);
    }

    #[test]
    fn reorder_queue_drop() {
        let mut q = ReorderQueue::<usize>::new(SeqBits::U16, 2, 42);
        let mut rec = DropRecord::default();
        q.push(42, 0, &mut rec.cb());
        q.push(43, 1, &mut rec.cb());
        q.push(44, 2, &mut rec.cb());
        assert_eq!(q.count(), 3);

        q.drop_at(0, &mut rec.cb());
        assert_eq!((rec.count[0], rec.seq[0]), (1, 42));
        assert!(q.peek(0).is_none());
        assert!(q.pull().is_none());

        q.drop_at(0, &mut rec.cb());
        assert_eq!(rec.count[0], 1);

        q.drop_at(2, &mut rec.cb());
        assert_eq!(rec.count[2], 1);
        assert_eq!(q.count(), 2);

        q.push(42, 3, &mut rec.cb());
        assert_eq!(rec.count[3], 0);
        assert_eq!(q.pull(), Some((42, 3)));
        assert_eq!(q.pull(), Some((43, 1)));
        assert_eq!(q.count(), 0);
    }

    #[test]
    fn reorder_queue_u32_wraparound() {
        let mut q = ReorderQueue::<u32>::new(SeqBits::U32, 4, 0xffff_fffe);
        let mut drops = 0;
        for s in [1u32, 0, 0xffff_ffff, 0xffff_fffe] {
            q.push(s, s, &mut |_, _| drops += 1);
        }
        let mut out = vec![];
        while let Some((s, _)) = q.pull() {
            out.push(s);
        }
        assert_eq!(out, vec![0xffff_fffe, 0xffff_ffff, 0, 1]);
        assert_eq!(drops, 0);
    }

    // ---- send buffer ----

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as u32
        }
        fn range(&mut self, lo: i64, hi: i64) -> i64 {
            lo + (self.next() as i64).rem_euclid(hi - lo + 1)
        }
    }

    #[test]
    fn send_buffer_random_acks() {
        const N: usize = 0x30;
        for seed in 1..=20u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let mut sb = SendBuffer::new(N);
            let mut nums: Vec<u32> = Vec::new();
            while nums.len() < N + 1 {
                let s = rng.next();
                if !nums.contains(&s) {
                    nums.push(s);
                }
            }
            for &s in &nums[..N] {
                sb.push(s, vec![0; 8], 0).unwrap();
            }
            assert_eq!(sb.push(nums[N], vec![0; 8], 0), Err(TakionError::Overflow));
            nums.truncate(N);

            while !nums.is_empty() {
                let delta = rng.range(-1, 1) * rng.range(1, 32);
                let ack = nums[nums.len() - 1].wrapping_add(delta as u32);
                let mut acked = vec![];
                sb.ack(ack, &mut |s| acked.push(s));
                let before = nums.len();
                nums.retain(|&s| !(s == ack || seq32_lt(s, ack)));
                assert_eq!(acked.len(), before - nums.len());
                assert_eq!(sb.len(), nums.len());
                assert!(nums.iter().all(|&s| sb.contains(s)));
            }
        }
    }

    #[test]
    fn send_buffer_duplicate_rejected() {
        let mut sb = SendBuffer::new(4);
        sb.push(7, vec![1], 0).unwrap();
        assert_eq!(sb.push(7, vec![2], 0), Err(TakionError::Duplicate));
    }

    #[test]
    fn send_buffer_resend_timing_and_give_up() {
        let mut sb = SendBuffer::new(4);
        sb.push(10, vec![0xaa], 0).unwrap();
        sb.push(11, vec![0xbb], 50_000).unwrap();
        assert_eq!(sb.next_timeout(), Some(RESEND_TIMEOUT_US + 1));
        let mut sent = vec![];
        sb.poll(RESEND_TIMEOUT_US, &mut |b| sent.push(b[0]));
        assert!(sent.is_empty(), "exactly RTO is not yet a resend");
        sb.poll(RESEND_TIMEOUT_US + 1, &mut |b| sent.push(b[0]));
        assert_eq!(sent, vec![0xaa]);
        // Drive seq 10 through all its tries.
        let mut now = RESEND_TIMEOUT_US + 1;
        let mut resends_10 = 1;
        while sb.contains(10) {
            now += RESEND_TIMEOUT_US + 1;
            sb.poll(now, &mut |b| {
                if b[0] == 0xaa {
                    resends_10 += 1
                }
            });
        }
        assert_eq!(resends_10, RESEND_TRIES_MAX);
        assert!(sb.contains(11), "a higher seq survives giving up on a lower one");
    }

    #[test]
    fn congestion_format_vector() {
        // Format part only; the GMAC part needs gkcrypt.
        let p = CongestionPacket { word_0: 0x42, received: 26, lost: 10 };
        let b = encode_congestion(&p, 0x1e5);
        assert_eq!(b, [0x05, 0x00, 0x42, 0x00, 0x1a, 0x00, 0x0a, 0, 0, 0, 0, 0x00, 0x00, 0x01, 0xe5]);
    }

    #[test]
    fn congestion_report_clamps_loss() {
        assert_eq!(congestion_report(90, 10, 0.5), CongestionPacket { word_0: 0, received: 90, lost: 10 });
        assert_eq!(congestion_report(50, 50, 0.2), CongestionPacket { word_0: 0, received: 80, lost: 20 });
        assert_eq!(congestion_report(0, 0, 0.2), CongestionPacket::default());
        assert_eq!(congestion_report(0x1_0005, 0, 1.0).received, 5);
    }

    #[test]
    fn congestion_control_cadence() {
        let mut cc = CongestionControl::new(0, 0.05);
        let mut stats = av::PacketStats::new();
        stats.push_generation(18, 2);
        assert!(cc.poll(199_999, &mut stats).is_none());
        let p = cc.poll(200_000, &mut stats).unwrap();
        assert_eq!((p.received, p.lost), (19, 1));
        assert_eq!(cc.next_timeout(), 400_000);
        assert_eq!(stats.get(false), (0, 0));
    }

    // ---- connection state machine ----

    #[derive(Default)]
    struct Rec {
        tx: Vec<Vec<u8>>,
        events: Vec<String>,
        data: Vec<(DataType, u16, Vec<u8>)>,
        acks: Vec<u32>,
        av: Vec<(AvHeader, Vec<u8>)>,
    }

    impl TakionSink for Rec {
        fn transmit(&mut self, d: &[u8]) {
            self.tx.push(d.to_vec());
        }
        fn event(&mut self, e: TakionEvent<'_>) {
            match e {
                TakionEvent::Data { data_type, channel, data } => self.data.push((data_type, channel, data.to_vec())),
                TakionEvent::DataAck { seq_num } => self.acks.push(seq_num),
                TakionEvent::Av { header, data } => self.av.push((header, data.to_vec())),
                other => self.events.push(format!("{other:?}")),
            }
        }
    }

    /// `takion_test_write_header`.
    fn test_header(buf: &mut [u8], tag: u32, chunk_type: u8, payload_size: usize) {
        buf[..17].fill(0);
        put32(&mut buf[1..], tag);
        buf[1 + 0xc] = chunk_type;
        put16(&mut buf[1 + 0xe..], (payload_size + 4) as u16);
    }

    const TAG_LOCAL: u32 = 0x4823_1234;

    fn fake_init_ack(tag_local: u32) -> [u8; INIT_ACK_SIZE] {
        let mut m = [0u8; INIT_ACK_SIZE];
        test_header(&mut m, tag_local, 2, 0x10 + 0x20);
        let pl = &mut m[17..];
        put32(&mut pl[0..], 0x1337);
        put32(&mut pl[4..], 0x19000);
        put16(&mut pl[8..], 0x64);
        put16(&mut pl[0xa..], 0x64);
        put32(&mut pl[0xc..], 0x1337);
        m
    }

    fn connected() -> (Takion<NoCrypto>, Rec) {
        connected_with(TakionConfig::new(TAG_LOCAL, 12))
    }

    fn connected_with(cfg: TakionConfig) -> (Takion<NoCrypto>, Rec) {
        connected_at(cfg, 0)
    }

    /// The handshake with `connect` at `t0`, INIT_ACK at `t0 + 10`, COOKIE_ACK at `t0 + 20`.
    fn connected_at(cfg: TakionConfig, t0: u64) -> (Takion<NoCrypto>, Rec) {
        let mut t = Takion::<NoCrypto>::new(cfg).unwrap();
        let mut rec = Rec::default();
        t.connect(t0, &mut rec);
        assert_eq!(t.poll_timeout(), Some(t0 + EXPECT_TIMEOUT_US));
        t.handle_datagram(t0 + 10, &mut fake_init_ack(TAG_LOCAL), &mut rec);
        assert_eq!(t.poll_timeout(), Some(t0 + 10 + EXPECT_TIMEOUT_US));
        let mut ca = [0u8; 17];
        test_header(&mut ca, TAG_LOCAL, 0xb, 0);
        t.handle_datagram(t0 + 20, &mut ca, &mut rec);
        assert_eq!(t.state(), TakionState::Connected);
        assert_eq!(rec.events, vec!["Connected"]);
        assert_eq!(t.poll_timeout(), None);
        rec.tx.clear();
        rec.events.clear();
        (t, rec)
    }

    #[test]
    fn handshake_fake_console() {
        // Handshake against a fake console, without sockets.
        let mut t = Takion::<NoCrypto>::new(TakionConfig::new(TAG_LOCAL, 12)).unwrap();
        let mut rec = Rec::default();
        t.connect(0, &mut rec);
        assert_eq!(rec.tx.len(), 1);
        let init = &rec.tx[0];
        assert_eq!(init.len(), 1 + 0x10 + 0x10);
        assert_eq!(be32(&init[1..]), 0, "INIT carries tag_remote = 0");
        assert_eq!(be32(&init[1 + 0x10..]), TAG_LOCAL);
        assert_eq!(&init[1 + 0xc..1 + 0x10], &[1, 0, 0, 0x14]);
        assert_eq!(be32(&init[1 + 0x14..]), A_RWND);
        assert_eq!(be16(&init[1 + 0x18..]), 0x64);
        assert_eq!(be16(&init[1 + 0x1a..]), 0x64);
        assert_eq!(be32(&init[1 + 0x1c..]), TAG_LOCAL);

        t.handle_datagram(1000, &mut fake_init_ack(TAG_LOCAL), &mut rec);
        assert_eq!(rec.tx.len(), 2);
        let cookie = &rec.tx[1];
        assert_eq!(cookie.len(), 1 + 0x10 + 0x20);
        assert_eq!(be32(&cookie[1..]), 0x1337);
        assert_eq!(&cookie[1 + 0xc..1 + 0x10], &[0xa, 0, 0, 0x24]);
        assert!(cookie[17..].iter().all(|&b| b == 0));
        assert_eq!(t.tag_remote(), 0x1337);

        let mut ca = [0u8; 17];
        test_header(&mut ca, TAG_LOCAL, 0xb, 0);
        t.handle_datagram(2000, &mut ca, &mut rec);
        assert_eq!(rec.events, vec!["Connected"]);

        // An empty datagram ends the connection; later sends fail with Disconnected.
        t.handle_datagram(3000, &mut [], &mut rec);
        assert_eq!(rec.events[1], "Disconnected(Disconnected)");
        assert_eq!(t.send_data(4000, 1, 1, &[0; 8], &mut rec), Err(TakionError::Disconnected));
    }

    #[test]
    fn handshake_retries_then_fails() {
        let mut t = Takion::<NoCrypto>::new(TakionConfig::new(TAG_LOCAL, 9)).unwrap();
        let mut rec = Rec::default();
        t.connect(0, &mut rec);
        assert_eq!(t.poll_timeout(), Some(EXPECT_TIMEOUT_US));
        t.handle_timeout(EXPECT_TIMEOUT_US - 1, &mut rec);
        assert_eq!(rec.tx.len(), 1);
        t.handle_timeout(EXPECT_TIMEOUT_US, &mut rec);
        assert_eq!(rec.tx.len(), 2);
        // A wrong datagram aborts the try and resends at once (third and last INIT).
        t.handle_datagram(EXPECT_TIMEOUT_US + 5, &mut [0u8; 0x41], &mut rec);
        assert_eq!(rec.tx.len(), 3);
        assert!(rec.tx.iter().all(|d| d.len() == INIT_SIZE));
        t.handle_timeout(3 * EXPECT_TIMEOUT_US, &mut rec);
        assert_eq!(rec.tx.len(), 3);
        assert_eq!(rec.events, vec!["Disconnected(HandshakeTimeout)"]);
        assert_eq!(t.state(), TakionState::Closed);
    }

    /// The caller's clock is µs on a session clock: from a session's second stream on, Takion
    /// starts far above 0. Handshake, resend and congestion timers keep the same outcomes and
    /// the same deadlines relative to the start.
    #[test]
    fn timers_behave_the_same_an_hour_into_the_session() {
        for t0 in [0, 3_600_000_000] {
            let (mut t, mut rec) = connected_at(TakionConfig::new(TAG_LOCAL, 12), t0);

            // A data message and its resend.
            let sent = t0 + 1_000;
            let seq = t.send_data(sent, 1, 2, &[0x08, 0x19], &mut rec).unwrap();
            let d = rec.tx[0].clone();
            let due = sent + RESEND_TIMEOUT_US + 1;
            assert_eq!(t.poll_timeout(), Some(due), "t0 {t0}");
            t.handle_timeout(due - 1, &mut rec);
            assert_eq!(rec.tx.len(), 1, "t0 {t0}: not yet due");
            t.handle_timeout(due, &mut rec);
            assert_eq!(rec.tx.len(), 2, "t0 {t0}");
            assert_eq!(rec.tx[1], d, "t0 {t0}: resend uses the stored bytes");
            assert_eq!(t.poll_timeout(), Some(due + RESEND_TIMEOUT_US + 1), "t0 {t0}");
            t.handle_datagram(due + 10, &mut encode_data_ack(TAG_LOCAL, 0, seq, A_RWND), &mut rec);
            assert_eq!(rec.acks, vec![seq]);
            assert_eq!(t.poll_timeout(), None, "t0 {t0}");

            // Congestion reports from the stream connecting.
            let mut cc = CongestionControl::new(t0 + 20, 0.05);
            let mut stats = av::PacketStats::new();
            stats.push_generation(18, 2);
            assert_eq!(cc.next_timeout(), t0 + 20 + CONGESTION_INTERVAL_US);
            assert!(cc.poll(t0 + 20 + CONGESTION_INTERVAL_US - 1, &mut stats).is_none(), "t0 {t0}");
            let p = cc.poll(t0 + 20 + CONGESTION_INTERVAL_US, &mut stats).unwrap();
            assert_eq!((p.received, p.lost), (19, 1));
            assert_eq!(cc.next_timeout(), t0 + 20 + 2 * CONGESTION_INTERVAL_US);

            // A handshake nobody answers: three INITs, then HandshakeTimeout.
            let mut t = Takion::<NoCrypto>::new(TakionConfig::new(TAG_LOCAL, 12)).unwrap();
            let mut rec = Rec::default();
            t.connect(t0, &mut rec);
            for k in 1..u64::from(MAX_CONNECT_TRIES) {
                let deadline = t0 + k * EXPECT_TIMEOUT_US;
                assert_eq!(t.poll_timeout(), Some(deadline), "t0 {t0}");
                t.handle_timeout(deadline - 1, &mut rec);
                assert_eq!(rec.tx.len() as u64, k, "t0 {t0}: not yet due");
                t.handle_timeout(deadline, &mut rec);
                assert_eq!(rec.tx.len() as u64, k + 1, "t0 {t0}");
            }
            let last = t0 + u64::from(MAX_CONNECT_TRIES) * EXPECT_TIMEOUT_US;
            assert_eq!(t.poll_timeout(), Some(last), "t0 {t0}");
            t.handle_timeout(last - 1, &mut rec);
            assert!(rec.events.is_empty(), "t0 {t0}");
            t.handle_timeout(last, &mut rec);
            assert!(rec.tx.iter().all(|d| d.len() == INIT_SIZE));
            assert_eq!(rec.events, vec!["Disconnected(HandshakeTimeout)"], "t0 {t0}");
            assert_eq!(t.state(), TakionState::Closed);
        }
    }

    #[test]
    fn handshake_rejects_bad_streams_and_zero_tag() {
        let patches: [fn(&mut [u8]); 2] = [|m| put32(&mut m[17..], 0), |m| put16(&mut m[17 + 0xa..], 0x63)];
        for patch in patches {
            let mut t = Takion::<NoCrypto>::new(TakionConfig::new(TAG_LOCAL, 12)).unwrap();
            let mut rec = Rec::default();
            t.connect(0, &mut rec);
            let mut ia = fake_init_ack(TAG_LOCAL);
            patch(&mut ia);
            t.handle_datagram(1, &mut ia, &mut rec);
            assert_eq!(rec.events, vec!["Disconnected(InvalidResponse)"]);
            assert_eq!(rec.tx.len(), 1);
        }
    }

    #[test]
    fn handshake_skips_duplicate_init_ack() {
        let mut t = Takion::<NoCrypto>::new(TakionConfig::new(TAG_LOCAL, 12)).unwrap();
        let mut rec = Rec::default();
        t.connect(0, &mut rec);
        t.handle_datagram(1, &mut fake_init_ack(TAG_LOCAL), &mut rec);
        t.handle_datagram(2, &mut fake_init_ack(TAG_LOCAL), &mut rec);
        assert!(matches!(t.state(), TakionState::CookieSent { tries: 1, .. }));
        t.handle_datagram(3, &mut encode_cookie_ack(TAG_LOCAL), &mut rec);
        assert_eq!(t.state(), TakionState::Connected);
    }

    fn remote_data(seq: u32, data_type: u8, payload: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 1 + 16 + 9 + payload.len()];
        let n = encode_data(&mut b, TAG_LOCAL, 0, 1, seq, 1, Some(data_type), payload).unwrap();
        b.truncate(n);
        b
    }

    #[test]
    fn data_reorder_and_ack() {
        let (mut t, mut rec) = connected();
        // Remote seq starts at tag_remote = 0x1337.
        t.handle_datagram(0, &mut remote_data(0x1338, 0, b"second"), &mut rec);
        assert!(rec.data.is_empty() && rec.tx.is_empty());
        t.handle_datagram(0, &mut remote_data(0x1337, 0, b"first"), &mut rec);
        assert_eq!(rec.data.len(), 2);
        assert_eq!(rec.data[0], (DataType::Protobuf, 1, b"first".to_vec()));
        assert_eq!(rec.data[1].2, b"second");
        // One DATA_ACK for the last pulled seq.
        assert_eq!(rec.tx.len(), 1);
        let ack = &rec.tx[0];
        assert_eq!(ack.len(), 0x1d);
        let msg = parse_message(ack).unwrap();
        assert_eq!((msg.tag, msg.chunk_type, msg.chunk_flags), (0x1337, CHUNK_TYPE_DATA_ACK, 0));
        assert_eq!(DataAck::parse(msg.payload).unwrap(), DataAck {
            cumulative_seq_num: 0x1338,
            a_rwnd: A_RWND,
            gap_ack_blocks: 0,
            dup_tsns: 0
        });
        // Duplicate is dropped, no ack.
        t.handle_datagram(0, &mut remote_data(0x1337, 0, b"dup"), &mut rec);
        assert_eq!(rec.data.len(), 2);
        assert_eq!(rec.tx.len(), 1);
        // Unknown data type: not delivered but acked.
        t.handle_datagram(0, &mut remote_data(0x1339, 5, b"x"), &mut rec);
        assert_eq!(rec.data.len(), 2);
        assert_eq!(rec.tx.len(), 2);
        // Wrong tag ignored.
        let mut bad = remote_data(0x133a, 0, b"y");
        put32(&mut bad[1..], 1);
        t.handle_datagram(0, &mut bad, &mut rec);
        assert_eq!(rec.tx.len(), 2);
    }

    #[test]
    fn send_data_layout_resend_and_ack() {
        let (mut t, mut rec) = connected();
        let seq = t.send_data(1_000, 1, 2, &[0x08, 0x19], &mut rec).unwrap();
        assert_eq!(seq, TAG_LOCAL);
        let d = rec.tx[0].clone();
        assert_eq!(d.len(), 1 + 0x10 + 9 + 2);
        let msg = parse_message(&d).unwrap();
        assert_eq!((msg.tag, msg.chunk_type, msg.chunk_flags), (0x1337, 0, 1));
        assert_eq!(be16(&d[0xf..]), 9 + 2 + 4);
        let c = DataChunk::parse(msg.payload).unwrap();
        assert_eq!((c.seq_num, c.channel, c.zero, c.data_type, c.data), (TAG_LOCAL, 2, 0, 0, &[0x08, 0x19][..]));

        let seq2 = t.send_data_cont(1_000, 0, 1, &[1, 2, 3], &mut rec).unwrap();
        assert_eq!(seq2, TAG_LOCAL + 1);
        assert_eq!(rec.tx[1].len(), 1 + 0x10 + 8 + 3);

        assert_eq!(t.poll_timeout(), Some(1_000 + RESEND_TIMEOUT_US + 1));
        t.handle_timeout(1_000 + RESEND_TIMEOUT_US + 1, &mut rec);
        assert_eq!(rec.tx.len(), 4);
        assert_eq!(rec.tx[2], d, "resend uses the exact stored bytes");

        let mut ack = encode_data_ack(TAG_LOCAL, 0, seq, A_RWND).to_vec();
        t.handle_datagram(0, &mut ack, &mut rec);
        assert_eq!(rec.acks, vec![seq]);
        assert_eq!(t.send_buffer().len(), 1);
        let mut ack = encode_data_ack(TAG_LOCAL, 0, seq2, A_RWND).to_vec();
        t.handle_datagram(0, &mut ack, &mut rec);
        assert_eq!(rec.acks, vec![seq, seq2]);
        assert!(t.send_buffer().is_empty());
        assert_eq!(t.poll_timeout(), None);
    }

    #[test]
    fn a_full_send_buffer_sends_untracked() {
        let (mut t, mut rec) = connected_with(TakionConfig { send_buffer_capacity: 1, ..TakionConfig::new(TAG_LOCAL, 12) });
        let first = t.send_data(0, 1, 1, b"a", &mut rec).unwrap();
        let second = t.send_data(0, 1, 1, b"b", &mut rec).unwrap();
        assert_eq!((second, rec.tx.len(), t.untracked()), (first + 1, 2, 1));
        assert!(t.send_buffer().contains(first) && !t.send_buffer().contains(second));
        // Only the tracked one is resent, and an ack covering both reports only it.
        t.handle_timeout(RESEND_TIMEOUT_US + 1, &mut rec);
        assert_eq!(rec.tx[2..], rec.tx[..1]);
        let mut ack = encode_data_ack(TAG_LOCAL, 0, second, A_RWND).to_vec();
        t.handle_datagram(0, &mut ack, &mut rec);
        assert_eq!(rec.acks, vec![first]);
    }

    #[test]
    fn fragmented_send_matches_big_split() {
        let (mut t, mut rec) = connected();
        let mtu = 1454; // fallback MTU -> 1404 after the 50-byte overhead
        // Fits: one piece, send_data with flags 1.
        t.send_data_fragmented(0, mtu, 1, &[7; 1404 - 26], &mut rec).unwrap();
        assert_eq!(rec.tx.len(), 1);
        let m = parse_message(&rec.tx[0]).unwrap();
        assert_eq!((m.chunk_flags, m.payload.len()), (1, 9 + 1378));
        rec.tx.clear();
        // 3000 bytes: 1378 (data, flags 0) + 1379 (cont, flags 0) + 243 (cont, flags 1).
        let msg: Vec<u8> = (0..3000).map(|i| i as u8).collect();
        let last = t.send_data_fragmented(0, mtu, 1, &msg, &mut rec).unwrap();
        let pieces: Vec<(u8, u32, Vec<u8>)> = rec
            .tx
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let m = parse_message(d).unwrap();
                let hdr = if i == 0 { 9 } else { 8 };
                (m.chunk_flags, be32(m.payload), m.payload[hdr..].to_vec())
            })
            .collect();
        assert_eq!(pieces.iter().map(|p| (p.0, p.2.len())).collect::<Vec<_>>(), vec![(0, 1378), (0, 1379), (1, 243)]);
        assert_eq!(pieces.iter().flat_map(|p| p.2.clone()).collect::<Vec<_>>(), msg);
        assert_eq!(last, pieces[2].1);
        assert_eq!(pieces[1].1, pieces[0].1 + 1);
        assert!(rec.tx.iter().all(|d| d.len() <= 1404));
    }

    /// Events borrow the datagram, so a reply is queued by the sink and sent after
    /// `handle_datagram` returns (e.g. a DATA message answered with another DATA message).
    #[test]
    fn reply_after_handle_datagram_returns() {
        let (mut t, mut rec) = connected();
        t.handle_datagram(0, &mut remote_data(0x1337, 0, b"ping"), &mut rec);
        let pending: Vec<Vec<u8>> = rec.data.drain(..).map(|d| d.2).collect();
        for p in pending {
            t.send_data(0, 1, 1, &p, &mut rec).unwrap();
        }
        assert_eq!(rec.tx.len(), 2, "DATA_ACK then the reply");
        assert_eq!(DataChunk::parse(parse_message(&rec.tx[1]).unwrap().payload).unwrap().data, b"ping");
    }

    /// Test crypto: MAC = XOR fold of the data and key_pos; keystream byte = low byte of position.
    #[derive(Clone, Copy)]
    struct XorCrypto(u8);
    impl PacketCrypto for XorCrypto {
        fn gmac(&mut self, key_pos: u64, data: &[u8]) -> [u8; 4] {
            let mut m = (key_pos as u32).to_be_bytes();
            for (i, b) in data.iter().enumerate() {
                m[i % 4] ^= b.wrapping_add(self.0);
            }
            m
        }
        fn decrypt(&mut self, key_pos: u64, buf: &mut [u8]) {
            for (i, b) in buf.iter_mut().enumerate() {
                *b ^= (key_pos + i as u64) as u8 ^ self.0;
            }
        }
    }

    fn video_packet(key_pos: u32, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0x02, 0x00, 0x2d, 0x00, 0x05, 0x00, 0xc0, 0x1c, 0x01, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        put32(&mut p[0xe..], key_pos);
        p.extend_from_slice(payload);
        p
    }

    #[test]
    fn mac_checked_and_av_decrypted() {
        let mut t: Takion<XorCrypto> = Takion::new(TakionConfig::new(TAG_LOCAL, 9)).unwrap();
        let mut r2 = Rec::default();
        t.connect(0, &mut r2);
        t.handle_datagram(1, &mut fake_init_ack(TAG_LOCAL), &mut r2);
        t.handle_datagram(2, &mut encode_cookie_ack(TAG_LOCAL), &mut r2);
        assert_eq!(t.state(), TakionState::Connected);

        // Video before crypt: postponed.
        let plain = b"hello world".to_vec();
        let mut remote = XorCrypto(7);
        let mut pkt = video_packet(0x100, &plain);
        remote.decrypt(0x100 + 16, &mut pkt[0x15..]);
        packet_mac(Some(&mut remote), &mut pkt, 0x100).unwrap();
        t.handle_datagram(3, &mut pkt.clone(), &mut r2);
        assert!(r2.av.is_empty());

        // Remote crypt arrives: postponed packet is MAC-checked, decrypted, delivered.
        t.set_crypt(XorCrypto(1), XorCrypto(7), &mut r2);
        assert_eq!(r2.av.len(), 1);
        assert_eq!(r2.av[0].1, plain);
        assert_eq!(r2.av[0].0.key_pos, 0x100);

        // Tampered packet is dropped.
        let mut bad = pkt.clone();
        bad[0x16] ^= 1;
        t.handle_datagram(4, &mut bad, &mut r2);
        assert_eq!(r2.av.len(), 1);

        // Outgoing congestion is MAC'ed with local crypt and key_pos advanced (15 + 15 % 16 = 30).
        t.send_congestion(&CongestionPacket { word_0: 0, received: 1, lost: 2 }, &mut r2);
        t.send_congestion(&CongestionPacket { word_0: 0, received: 1, lost: 2 }, &mut r2);
        let c1 = r2.tx[r2.tx.len() - 2].clone();
        let c2 = r2.tx[r2.tx.len() - 1].clone();
        assert_eq!(be32(&c1[0xb..]), 0);
        assert_eq!(be32(&c2[0xb..]), 30);
        let mut chk = c2.clone();
        let (new, old) = packet_mac(Some(&mut XorCrypto(1)), &mut chk, 30).unwrap();
        assert_eq!(new, old);
        assert_ne!(new, [0; 4]);
    }

    fn crypt_connected() -> (Takion<XorCrypto>, Rec) {
        let mut t: Takion<XorCrypto> = Takion::new(TakionConfig::new(TAG_LOCAL, 12)).unwrap();
        let mut rec = Rec::default();
        t.connect(0, &mut rec);
        t.handle_datagram(1, &mut fake_init_ack(TAG_LOCAL), &mut rec);
        t.handle_datagram(2, &mut encode_cookie_ack(TAG_LOCAL), &mut rec);
        t.set_crypt(XorCrypto(1), XorCrypto(7), &mut rec);
        rec.tx.clear();
        (t, rec)
    }

    #[test]
    fn feedback_headers_carry_the_entry_count() {
        let (mut t, mut rec) = crypt_connected();
        assert!(t.send_feedback_state(7, &[0x55; 0x1c], &mut rec));
        assert!(t.send_feedback_history(9, 3, &[0x66; 8], &mut rec));
        assert!(t.feedback_tx().send_history(10, 1, &[0x66; 3], &mut rec));
        let headers: Vec<(u8, u8)> = rec.tx.iter().map(|b| (b[0], b[3])).collect();
        assert_eq!(
            headers,
            [(PACKET_TYPE_FEEDBACK_STATE, 1), (PACKET_TYPE_FEEDBACK_HISTORY, 3), (PACKET_TYPE_FEEDBACK_HISTORY, 1)]
        );
    }

    #[test]
    fn feedback_tx_shares_the_local_key_position() {
        let state = [0x55u8; 0x1c];
        let history = [0x66u8; 5];
        // Reference: everything through the Takion.
        let (mut a, mut ra) = crypt_connected();
        a.send_congestion(&CongestionPacket { word_0: 0, received: 1, lost: 2 }, &mut ra);
        a.send_feedback_state(1, &state, &mut ra);
        a.send_data(3, 1, 2, b"hb", &mut ra).unwrap();
        a.send_feedback_history(2, 1, &history, &mut ra);
        a.send_congestion(&CongestionPacket { word_0: 0, received: 1, lost: 2 }, &mut ra);
        // The same sequence with the feedback going through a FeedbackTx.
        let (mut b, mut rb) = crypt_connected();
        let fb = b.feedback_tx();
        b.send_congestion(&CongestionPacket { word_0: 0, received: 1, lost: 2 }, &mut rb);
        assert!(fb.send_state(1, &state, &mut rb));
        b.send_data(3, 1, 2, b"hb", &mut rb).unwrap();
        assert!(fb.send_history(2, 1, &history, &mut rb));
        b.send_congestion(&CongestionPacket { word_0: 0, received: 1, lost: 2 }, &mut rb);
        assert_eq!(ra.tx, rb.tx, "same bytes, same key positions");
        // Positions: congestion 15 -> 30, state 28 + 16 = 44 -> 56, DATA 2 -> 4, history 21 -> 26.
        assert_eq!(be32(&rb.tx[0][0xb..]), 0);
        assert_eq!(be32(&rb.tx[1][4..]), 30);
        assert_eq!(be32(&rb.tx[2][9..]), 86);
        assert_eq!(be32(&rb.tx[3][4..]), 90);
        assert_eq!(be32(&rb.tx[4][0xb..]), 116);
    }

    #[test]
    fn feedback_tx_sends_nothing_before_crypto() {
        let (t, mut rec) = connected();
        let fb = t.feedback_tx();
        assert!(!fb.send_state(1, &[0; 0x1c], &mut rec));
        assert!(rec.tx.is_empty());
    }

    #[test]
    fn feedback_tx_positions_never_overlap_across_threads() {
        let (mut t, _) = crypt_connected();
        let fb = t.feedback_tx();
        let input = std::thread::spawn(move || {
            let mut r = Rec::default();
            for i in 0..2000u16 {
                assert!(fb.send_state(i, &[0x55; 0x1c], &mut r));
            }
            r.tx
        });
        let mut r = Rec::default();
        for _ in 0..2000 {
            t.send_congestion(&CongestionPacket { word_0: 0, received: 1, lost: 2 }, &mut r);
        }
        let mut spans: Vec<(u32, u32)> = input.join().unwrap().iter().map(|d| (be32(&d[4..]), 56)).collect();
        spans.extend(r.tx.iter().map(|d| (be32(&d[0xb..]), 30)));
        spans.sort_unstable();
        for w in spans.windows(2) {
            assert_eq!(w[0].0 + w[0].1, w[1].0, "key stream spans are contiguous and disjoint");
        }
        assert_eq!(spans.len(), 4000);
    }
}
