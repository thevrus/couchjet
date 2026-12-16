//! Video frame assembly with FEC recovery and a stall deadline, plus audio unit pass-through.
//!
//! Spec: `docs/protocol/takion.md` sections 3 and 4. Latency choices:
//! - No reorder queue: units are placed by `unit_index` as packets arrive, in any order.
//! - A frame is emitted the moment its k source units are present, or as soon as source + FEC
//!   units reach k (then recovered by FEC). There is no "last unit index arrived" flush
//!   trigger: with out-of-order arrival it does not mean the frame is complete.
//! - An incomplete frame older than a deadline (default 8 ms from its first unit) is abandoned
//!   at once with `CorruptFrame` + `RequestIdr`, instead of waiting for the next frame. The same
//!   events fire on frame-index gaps and on FEC failure. Corrupt ranges are reported once each
//!   (never twice, as in once on FEC failure and again on the next frame's gap).
//! - After a loss, non-IDR frames are skipped until an IDR arrives, unless
//!   [`FrameAssemblerConfig::conceal_loss`] is set: then the loss is only reported
//!   (`CorruptFrame`), no IDR is requested, and later frames are emitted as usual for the caller
//!   to judge (rp-core's reference gate for H.265).
//! - Buffers are allocated once in [`FrameAssembler::new`]; no per-packet allocation, no
//!   whole-buffer memset (only the short tail of a unit is zeroed, which FEC needs).
//!
//! Sans-IO: callers pass `now_us` (monotonic microseconds) and an event callback.

use crate::av::{AvHeader, PacketStats};
use crate::packet::AUDIO_CODEC;
use crate::fec::FecDecoder;
use crate::packet::{seq16_gt, seq16_lt};

/// Most source + FEC units one frame can hold.
pub const UNIT_SLOTS_MAX: usize = 512;
/// Interval between IDR retries, in microseconds.
pub const IDR_RETRY_INTERVAL_US: u64 = 1_000_000;
pub const DEFAULT_DEADLINE_US: u64 = 8_000;
pub const DEFAULT_MAX_UNIT_SIZE: usize = 1500;

/// The stream codec (`H265Hdr` is treated as H.265 for IDR detection).
pub use crate::stream::Codec;

#[derive(Debug, Clone, Copy)]
pub struct FrameAssemblerConfig {
    /// Max source + FEC units per frame.
    pub max_units: usize,
    /// Max bytes per unit (payload + padding).
    pub max_unit_size: usize,
    /// Abandon an incomplete frame this long after its first unit arrived.
    pub deadline_us: u64,
    pub idr_retry_interval_us: u64,
    /// `None` disables IDR detection.
    pub codec: Option<Codec>,
    /// Loss is reported (`CorruptFrame`) but never requests an IDR or holds back later frames:
    /// the caller decides which frames are still decodable. Default false: wait for an IDR.
    pub conceal_loss: bool,
}

impl Default for FrameAssemblerConfig {
    fn default() -> Self {
        Self {
            max_units: UNIT_SLOTS_MAX,
            max_unit_size: DEFAULT_MAX_UNIT_SIZE,
            deadline_us: DEFAULT_DEADLINE_US,
            idr_retry_interval_us: IDR_RETRY_INTERVAL_US,
            codec: None,
            conceal_loss: false,
        }
    }
}

/// A complete access unit: the NAL byte stream of all source units, padding headers removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame<'a> {
    pub data: &'a [u8],
    pub frame_index: u16,
    pub adaptive_stream_index: u8,
    /// `Some(true)` for an IDR access unit, `Some(false)` for another slice type, `None` when
    /// the codec is unknown or no slice NAL was found.
    pub is_idr: Option<bool>,
    pub recovered_by_fec: bool,
    /// Arrival time of the frame's first unit.
    pub first_unit_us: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameEvent<'a> {
    Frame(Frame<'a>),
    /// Send a corrupt-frame report for `from..=to` (stream DATA message, takion.md 4.1).
    CorruptFrame { from: u16, to: u16 },
    /// Send an IDR request (takion.md 4.2).
    RequestIdr,
}

#[derive(Debug, Clone, Copy)]
struct Cur {
    frame_index: u16,
    adaptive_stream_index: u8,
    source_expected: usize,
    fec_expected: usize,
    unit_size: usize,
    stride: usize,
    source_received: usize,
    fec_received: usize,
    first_us: u64,
    /// Emitted, abandoned or failed; later units are only counted.
    done: bool,
}

/// Counters for diagnostics and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub frames_emitted: u64,
    pub frames_recovered: u64,
    pub frames_failed: u64,
    pub frames_skipped_waiting_idr: u64,
    pub units_rejected: u64,
}

pub struct FrameAssembler {
    cfg: FrameAssemblerConfig,
    buf: Vec<u8>,
    unit_len: Vec<u16>,
    erasures: Vec<usize>,
    fec: FecDecoder,
    cur: Option<Cur>,
    prev_complete: u16,
    reported_through: Option<u16>,
    waiting_for_idr: bool,
    last_idr_request_us: u64,
    pub stats: FrameStats,
}

impl FrameAssembler {
    pub fn new(cfg: FrameAssemblerConfig) -> Self {
        let max_units = cfg.max_units.max(1);
        let max_stride = cfg.max_unit_size.div_ceil(16) * 16;
        Self {
            cfg,
            buf: vec![0; max_units * max_stride],
            unit_len: vec![0; max_units],
            erasures: Vec::with_capacity(max_units),
            fec: FecDecoder::new(max_units),
            cur: None,
            prev_complete: 0,
            reported_through: None,
            waiting_for_idr: false,
            last_idr_request_us: 0,
            stats: FrameStats::default(),
        }
    }

    pub fn waiting_for_idr(&self) -> bool {
        self.waiting_for_idr
    }

    /// Bytes reserved for frame data; never grows after construction.
    pub fn buffer_capacity(&self) -> usize {
        self.buf.capacity()
    }

    /// When [`FrameAssembler::poll`] must run next to enforce the deadline.
    pub fn next_deadline(&self) -> Option<u64> {
        self.cur.filter(|c| !c.done).map(|c| c.first_us.saturating_add(self.cfg.deadline_us))
    }

    /// Abandons the current frame if its deadline passed.
    pub fn poll(&mut self, now_us: u64, sink: &mut impl FnMut(FrameEvent<'_>)) {
        if let Some(d) = self.next_deadline()
            && now_us >= d
        {
            self.fail(now_us, sink);
        }
    }

    /// Feeds one decrypted video unit (`data` = AV payload).
    pub fn push(
        &mut self,
        now_us: u64,
        h: &AvHeader,
        data: &[u8],
        stats: &mut PacketStats,
        sink: &mut impl FnMut(FrameEvent<'_>),
    ) {
        let fi = h.frame_index;
        if let Some(c) = self.cur
            && seq16_lt(fi, c.frame_index)
        {
            return; // old frame
        }
        let new_frame = match self.cur {
            None => true,
            Some(c) => seq16_gt(fi, c.frame_index),
        };
        if new_frame {
            let first = self.cur.is_none();
            if let Some(c) = self.cur {
                let received = (c.source_received + c.fec_received) as u64;
                let expected = (c.source_expected + c.fec_expected) as u64;
                stats.push_generation(received, expected.saturating_sub(received));
                if !c.done {
                    // Not enough units arrived before the next frame started.
                    self.fail(now_us, sink);
                }
            }
            // Gap: frames between the last complete/reported one and this one never arrived.
            let start = self.report_start();
            if seq16_gt(fi, start) && !(fi == 1 && first) {
                let to = fi.wrapping_sub(1);
                sink(FrameEvent::CorruptFrame { from: start, to });
                self.reported_through = Some(to);
                self.request_idr(now_us, sink);
            }
            if !self.alloc(now_us, h, data) {
                self.stats.units_rejected += 1;
                self.fail(now_us, sink);
                return;
            }
        }
        if !self.put(h, data) {
            self.stats.units_rejected += 1;
            return;
        }
        if let Some(c) = self.cur
            && !c.done
            && c.source_received + c.fec_received >= c.source_expected
        {
            self.flush(now_us, sink);
        }
    }

    /// First frame index not yet completed or reported corrupt.
    fn report_start(&self) -> u16 {
        let next = self.prev_complete.wrapping_add(1);
        match self.reported_through {
            Some(r) if !seq16_lt(r, next) => r.wrapping_add(1),
            _ => next,
        }
    }

    /// Starts a frame. On failure the frame is marked current but invalid.
    fn alloc(&mut self, now_us: u64, h: &AvHeader, data: &[u8]) -> bool {
        let mut c = Cur {
            frame_index: h.frame_index,
            adaptive_stream_index: h.adaptive_stream_index,
            source_expected: 0,
            fec_expected: 0,
            unit_size: 0,
            stride: 0,
            source_received: 0,
            fec_received: 0,
            first_us: now_us,
            done: false,
        };
        let total = h.units_in_frame_total as usize;
        let fec = h.units_in_frame_fec as usize;
        let ok = (|| {
            if total <= fec {
                // No source unit: nothing to assemble.
                return false;
            }
            c.source_expected = total - fec;
            c.fec_expected = fec.max(1);
            c.unit_size = data.len();
            if (h.unit_index as usize) < c.source_expected {
                if data.len() < 2 {
                    return false;
                }
                c.unit_size += u16::from_be_bytes([data[0], data[1]]) as usize;
            }
            c.stride = c.unit_size.div_ceil(16) * 16;
            let slots = c.source_expected + c.fec_expected;
            c.unit_size != 0 && c.unit_size <= self.cfg.max_unit_size && slots <= self.unit_len.len()
        })();
        if !ok {
            // Marks the frame invalid: `put` takes no unit of it, so no index can pass a bound
            // checked above (`slots` against `unit_len`, `unit_size` against the buffer). Nor
            // does its header's unit count reach the loss statistics.
            c.unit_size = 0;
            (c.source_expected, c.fec_expected) = (0, 0);
        }
        self.cur = Some(c);
        if ok {
            let slots = c.source_expected + c.fec_expected;
            self.unit_len[..slots].fill(0);
        }
        ok
    }

    /// Stores one unit of the current frame.
    fn put(&mut self, h: &AvHeader, data: &[u8]) -> bool {
        let Some(c) = self.cur.as_mut() else { return false };
        let slots = c.source_expected + c.fec_expected;
        let ui = h.unit_index as usize;
        if c.unit_size == 0
            || ui >= h.units_in_frame_total as usize
            || ui >= slots
            || data.is_empty()
            || data.len() > c.unit_size
            || self.unit_len[ui] != 0
        {
            return false;
        }
        self.unit_len[ui] = data.len() as u16;
        if !c.done {
            let off = ui * c.stride;
            self.buf[off..off + data.len()].copy_from_slice(data);
            // FEC math covers the full unit; a short (last) source unit is zero-padded.
            self.buf[off + data.len()..off + c.unit_size].fill(0);
        }
        if ui < c.source_expected {
            c.source_received += 1;
        } else {
            c.fec_received += 1;
        }
        true
    }

    /// Recovers missing units with FEC and delivers the frame. Called once k units are present.
    fn flush(&mut self, now_us: u64, sink: &mut impl FnMut(FrameEvent<'_>)) {
        let Some(mut c) = self.cur else { return };
        c.done = true;
        self.cur = Some(c);
        let k = c.source_expected;
        let mut recovered = false;
        if c.source_received < k {
            self.erasures.clear();
            let n = k + c.fec_expected;
            self.erasures.extend((0..n).filter(|&i| self.unit_len[i] == 0));
            let res = self.fec.decode(&mut self.buf, c.unit_size, c.stride, k, c.fec_expected, &self.erasures);
            if res.is_err() {
                return self.fail(now_us, sink);
            }
            recovered = true;
            // Restore unit sizes from the padding words.
            for i in 0..k {
                let off = i * c.stride;
                let padding = u16::from_be_bytes([self.buf[off], self.buf[off + 1]]) as usize;
                if padding < c.unit_size {
                    self.unit_len[i] = (c.unit_size - padding) as u16;
                }
            }
        }
        // Compact source units without their 2-byte padding header.
        let mut cur = 0;
        for i in 0..k {
            let len = self.unit_len[i] as usize;
            if len < 2 {
                continue;
            }
            let src = i * c.stride + 2;
            self.buf.copy_within(src..src + len - 2, cur);
            cur += len - 2;
        }
        let data = &self.buf[..cur];
        let is_idr = detect_idr(self.cfg.codec, data);
        if self.waiting_for_idr {
            match is_idr {
                Some(true) => self.waiting_for_idr = false,
                Some(false) => {
                    // Decoding a P frame with lost references only shows garbage.
                    self.stats.frames_skipped_waiting_idr += 1;
                    self.retry_idr(now_us, sink);
                    return;
                }
                None => {}
            }
        }
        self.stats.frames_emitted += 1;
        if recovered {
            self.stats.frames_recovered += 1;
        }
        self.prev_complete = c.frame_index;
        sink(FrameEvent::Frame(Frame {
            data: &self.buf[..cur],
            frame_index: c.frame_index,
            adaptive_stream_index: c.adaptive_stream_index,
            is_idr,
            recovered_by_fec: recovered,
            first_unit_us: c.first_us,
        }));
    }

    /// The current frame cannot be completed: report the corrupt range and request an IDR.
    fn fail(&mut self, now_us: u64, sink: &mut impl FnMut(FrameEvent<'_>)) {
        let Some(mut c) = self.cur else { return };
        c.done = true;
        self.cur = Some(c);
        self.stats.frames_failed += 1;
        let from = self.report_start();
        if !seq16_gt(from, c.frame_index) {
            sink(FrameEvent::CorruptFrame { from, to: c.frame_index });
            self.reported_through = Some(c.frame_index);
        }
        self.request_idr(now_us, sink);
    }

    /// Every loss path (a frame-index gap, a failed or abandoned frame) comes here after its
    /// `CorruptFrame`; with `conceal_loss` it stops there.
    fn request_idr(&mut self, now_us: u64, sink: &mut impl FnMut(FrameEvent<'_>)) {
        if self.cfg.conceal_loss {
            return;
        }
        if !self.waiting_for_idr {
            self.waiting_for_idr = true;
            self.last_idr_request_us = now_us;
            sink(FrameEvent::RequestIdr);
        } else {
            self.retry_idr(now_us, sink);
        }
    }

    fn retry_idr(&mut self, now_us: u64, sink: &mut impl FnMut(FrameEvent<'_>)) {
        if self.waiting_for_idr && now_us.saturating_sub(self.last_idr_request_us) >= self.cfg.idr_retry_interval_us {
            self.last_idr_request_us = now_us;
            sink(FrameEvent::RequestIdr);
        }
    }
}

/// Finds the first slice NAL in an Annex-B stream and reports whether it is IDR.
/// H.264: type 5 = IDR, 1..=4 = other slices. H.265: 19/20 = IDR, other VCL types (0..=21) not.
/// `None` (codec unknown) disables detection.
pub fn detect_idr(codec: Option<Codec>, data: &[u8]) -> Option<bool> {
    let h265 = codec?.is_h265();
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let b = data[i + 3];
            if h265 {
                match (b >> 1) & 0x3f {
                    19 | 20 => return Some(true),
                    0..=21 => return Some(false),
                    _ => {}
                }
            } else {
                match b & 0x1f {
                    5 => return Some(true),
                    1..=4 => return Some(false),
                    _ => {}
                }
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Audio

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFrame<'a> {
    pub frame_index: u16,
    pub is_haptics: bool,
    /// Came from a redundant (FEC) unit, i.e. the original copy was lost.
    pub from_redundancy: bool,
    pub data: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioError {
    UnknownCodec,
    Empty,
    UnitCountMismatch,
    SizeMismatch,
}

/// Splits audio AV packets into frames and drops duplicates.
///
/// A packet carries `source` frames starting at `frame_index` plus `fec` redundant copies of the
/// frames before it (`frame_index - fec + j`). Each frame index is delivered at most once; a
/// redundant copy that fills a gap is delivered late. A 64-frame window tracks what was seen.
/// Haptics frames are delivered only in increasing order. Use one instance per
/// stream (audio, haptics). No jitter buffer or prefill here.
#[derive(Debug, Clone, Default)]
pub struct AudioReceiver {
    startup: bool,
    newest: Option<u16>,
    seen: u64,
}

impl AudioReceiver {
    pub fn new() -> Self {
        Self { startup: true, newest: None, seen: 0 }
    }

    pub fn push(
        &mut self,
        h: &AvHeader,
        data: &[u8],
        stats: &mut PacketStats,
        sink: &mut impl FnMut(AudioFrame<'_>),
    ) -> Result<(), AudioError> {
        if h.codec != AUDIO_CODEC {
            return Err(AudioError::UnknownCodec);
        }
        let source = h.audio_source_units() as usize;
        let fec = h.audio_fec_units() as usize;
        let unit = h.audio_unit_size() as usize;
        if data.is_empty() {
            return Err(AudioError::Empty);
        }
        if source + fec != h.units_in_frame_total as usize {
            return Err(AudioError::UnitCountMismatch);
        }
        if data.len() != unit * h.units_in_frame_total as usize {
            return Err(AudioError::SizeMismatch);
        }
        if h.frame_index > 0x8000 {
            self.startup = false;
        }
        for i in 0..source + fec {
            let (fi, red) = if i < source {
                (h.frame_index.wrapping_add(i as u16), false)
            } else {
                let fec_index = i - source;
                if self.startup && (h.frame_index as usize + fec_index) < fec + 1 {
                    continue;
                }
                (h.frame_index.wrapping_sub(fec as u16).wrapping_add(fec_index as u16), true)
            };
            if self.accept(fi, h.is_haptics) {
                sink(AudioFrame {
                    frame_index: fi,
                    is_haptics: h.is_haptics,
                    from_redundancy: red,
                    data: &data[unit * i..unit * (i + 1)],
                });
            }
        }
        stats.push_seq(h.frame_index);
        Ok(())
    }

    fn accept(&mut self, fi: u16, in_order_only: bool) -> bool {
        let Some(newest) = self.newest else {
            self.newest = Some(fi);
            self.seen = 1;
            return true;
        };
        if seq16_gt(fi, newest) {
            let shift = fi.wrapping_sub(newest) as u32;
            self.seen = if shift >= 64 { 0 } else { self.seen << shift };
            self.seen |= 1;
            self.newest = Some(fi);
            return true;
        }
        if in_order_only {
            return false;
        }
        let d = newest.wrapping_sub(fi) as u32;
        if d >= 64 || self.seen & (1 << d) != 0 {
            return false;
        }
        self.seen |= 1 << d;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::av::{self, AvVersion};
    use crate::fec;
    use crate::packet::KeyState;

    #[derive(Debug, PartialEq, Eq)]
    enum Ev {
        Frame { idx: u16, data: Vec<u8>, idr: Option<bool>, fec: bool },
        Corrupt(u16, u16),
        Idr,
    }

    fn rec(out: &mut Vec<Ev>) -> impl FnMut(FrameEvent<'_>) + '_ {
        |e| {
            out.push(match e {
                FrameEvent::Frame(f) => {
                    Ev::Frame { idx: f.frame_index, data: f.data.to_vec(), idr: f.is_idr, fec: f.recovered_by_fec }
                }
                FrameEvent::CorruptFrame { from, to } => Ev::Corrupt(from, to),
                FrameEvent::RequestIdr => Ev::Idr,
            })
        }
    }

    /// Builds the units of one frame: each source unit = BE16 padding + payload chunk, padded to
    /// `unit` bytes for FEC; the wire form of the last unit is shortened by its padding.
    fn make_frame(frame_index: u16, payload: &[u8], unit: usize, fec_n: usize) -> Vec<(AvHeader, Vec<u8>)> {
        let per = unit - 2;
        let k = payload.len().div_ceil(per).max(1);
        let n = k + fec_n;
        let mut buf = vec![0u8; n * unit];
        let mut wire_len = vec![unit; n];
        for i in 0..k {
            let chunk = &payload[i * per..((i + 1) * per).min(payload.len())];
            let pad = per - chunk.len();
            buf[i * unit..i * unit + 2].copy_from_slice(&(pad as u16).to_be_bytes());
            buf[i * unit + 2..i * unit + 2 + chunk.len()].copy_from_slice(chunk);
            wire_len[i] = unit - pad;
        }
        if fec_n > 0 {
            fec::encode(&mut buf, unit, unit, k, fec_n).unwrap();
        }
        (0..n)
            .map(|i| {
                let h = AvHeader {
                    is_video: true,
                    frame_index,
                    unit_index: i as u16,
                    units_in_frame_total: n as u16,
                    units_in_frame_fec: fec_n as u16,
                    ..Default::default()
                };
                (h, buf[i * unit..i * unit + wire_len[i]].to_vec())
            })
            .collect()
    }

    fn payload(seed: u8, len: usize) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    fn asm() -> FrameAssembler {
        FrameAssembler::new(FrameAssemblerConfig { max_units: 64, max_unit_size: 128, ..Default::default() })
    }

    #[test]
    fn in_order_complete_frame_emitted_on_last_source_unit() {
        let mut a = asm();
        let mut st = PacketStats::new();
        let mut out = vec![];
        let p = payload(1, 300);
        let units = make_frame(1, &p, 100, 2);
        let k = units.len() - 2;
        for (i, (h, d)) in units.iter().enumerate() {
            a.push(0, h, d, &mut st, &mut rec(&mut out));
            assert_eq!(out.len(), usize::from(i + 1 >= k), "emitted exactly when k-th unit arrived");
        }
        assert_eq!(out, vec![Ev::Frame { idx: 1, data: p, idr: None, fec: false }]);
        assert!(!a.waiting_for_idr());
    }

    #[test]
    fn out_of_order_units() {
        let mut a = asm();
        let mut st = PacketStats::new();
        let mut out = vec![];
        let p = payload(2, 500);
        let units = make_frame(1, &p, 64, 0);
        let order: Vec<usize> = (0..units.len()).rev().collect();
        for &i in &order {
            a.push(0, &units[i].0, &units[i].1, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out, vec![Ev::Frame { idx: 1, data: p, idr: None, fec: false }]);
    }

    #[test]
    fn fec_recovery_as_soon_as_k_units() {
        let mut a = asm();
        let mut st = PacketStats::new();
        let mut out = vec![];
        let p = payload(3, 700);
        let units = make_frame(1, &p, 100, 3);
        let n = units.len();
        let k = n - 3;
        // Lose source units 0, 2 and the last one; deliver parity first, then the rest.
        let lost = [0, 2, k - 1];
        let mut order: Vec<usize> = (k..n).collect();
        order.extend((0..k).filter(|i| !lost.contains(i)));
        for (pos, &i) in order.iter().enumerate() {
            a.push(10, &units[i].0, &units[i].1, &mut st, &mut rec(&mut out));
            if pos + 1 < k {
                assert!(out.is_empty());
            }
        }
        assert_eq!(out, vec![Ev::Frame { idx: 1, data: p, idr: None, fec: true }]);
        assert_eq!(a.stats.frames_recovered, 1);
        // Late arrival of a lost unit after the flush is ignored.
        a.push(11, &units[0].0, &units[0].1, &mut st, &mut rec(&mut out));
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn deadline_abandons_incomplete_frame() {
        let mut a = asm();
        let mut st = PacketStats::new();
        let mut out = vec![];
        let f1 = make_frame(1, &payload(4, 200), 100, 1);
        for (h, d) in &f1 {
            a.push(0, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out.len(), 1);
        out.clear();
        let f2 = make_frame(2, &payload(5, 400), 100, 1);
        // Only 2 of k=5 source units arrive.
        a.push(1_000, &f2[0].0, &f2[0].1, &mut st, &mut rec(&mut out));
        a.push(2_000, &f2[1].0, &f2[1].1, &mut st, &mut rec(&mut out));
        assert_eq!(a.next_deadline(), Some(1_000 + DEFAULT_DEADLINE_US));
        a.poll(1_000 + DEFAULT_DEADLINE_US - 1, &mut rec(&mut out));
        assert!(out.is_empty());
        a.poll(1_000 + DEFAULT_DEADLINE_US, &mut rec(&mut out));
        assert_eq!(out, vec![Ev::Corrupt(2, 2), Ev::Idr]);
        assert!(a.waiting_for_idr());
        assert_eq!(a.next_deadline(), None);
        // Remaining units of the abandoned frame change nothing.
        for (h, d) in &f2[2..] {
            a.push(10_000, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out.len(), 2);
        // Next frame: no duplicate report of frame 2.
        let f3 = make_frame(3, &payload(6, 50), 100, 1);
        a.push(20_000, &f3[0].0, &f3[0].1, &mut st, &mut rec(&mut out));
        assert_eq!(out.len(), 3, "frame 3 (unknown codec) still delivered");
        assert!(matches!(out[2], Ev::Frame { idx: 3, .. }));
    }

    #[test]
    fn next_frame_fails_incomplete_previous_and_reports_gap() {
        let mut a = asm();
        let mut st = PacketStats::new();
        let mut out = vec![];
        for (h, d) in &make_frame(1, &payload(7, 50), 100, 1) {
            a.push(0, h, d, &mut st, &mut rec(&mut out));
        }
        let f2 = make_frame(2, &payload(8, 300), 100, 1);
        a.push(100, &f2[0].0, &f2[0].1, &mut st, &mut rec(&mut out));
        // Frame 3 is entirely lost; frame 4 starts.
        let f4 = make_frame(4, &payload(9, 50), 100, 1);
        a.push(200, &f4[0].0, &f4[0].1, &mut st, &mut rec(&mut out));
        assert_eq!(out[1..], [Ev::Corrupt(2, 2), Ev::Idr, Ev::Corrupt(3, 3), Ev::Frame {
            idx: 4,
            data: payload(9, 50),
            idr: None,
            fec: false
        }]);
        // Stats: frame 1 (2 units recv / 2 exp), frame 2 (1 of 5).
        assert_eq!(st.get(false), (3, 4));
    }

    #[test]
    fn frame_index_gap_and_first_frame_rules() {
        let mut a = asm();
        let mut st = PacketStats::new();
        let mut out = vec![];
        // Joining at frame 1 is not a gap.
        for (h, d) in &make_frame(1, &payload(1, 10), 100, 1) {
            a.push(0, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out.len(), 1);
        // Frames 2..=5 missing.
        for (h, d) in &make_frame(6, &payload(2, 10), 100, 1) {
            a.push(0, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out[1..3], [Ev::Corrupt(2, 5), Ev::Idr]);
        assert!(matches!(out[3], Ev::Frame { idx: 6, .. }));
        // Old frame packets are ignored.
        for (h, d) in &make_frame(5, &payload(2, 10), 100, 1) {
            a.push(0, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out.len(), 4);

        // Joining mid-stream at frame 10 reports 1..=9.
        let mut b = asm();
        let mut out = vec![];
        for (h, d) in &make_frame(10, &payload(1, 10), 100, 1) {
            b.push(0, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out[..2], [Ev::Corrupt(1, 9), Ev::Idr]);
    }

    #[test]
    fn frame_index_wraparound() {
        let mut a = asm();
        let mut st = PacketStats::new();
        let mut out = vec![];
        let mut idx = 0xfffdu16;
        // 0xfffd is serially before 1, so joining there is not a gap.
        for _ in 0..6 {
            for (h, d) in &make_frame(idx, &payload(idx as u8, 150), 100, 1) {
                a.push(0, h, d, &mut st, &mut rec(&mut out));
            }
            idx = idx.wrapping_add(1);
        }
        let frames: Vec<u16> =
            out.iter().filter_map(|e| if let Ev::Frame { idx, .. } = e { Some(*idx) } else { None }).collect();
        assert_eq!(frames, vec![0xfffd, 0xfffe, 0xffff, 0, 1, 2]);
        assert!(!out.iter().any(|e| matches!(e, Ev::Corrupt(..) | Ev::Idr)));
        // A gap across the wrap.
        out.clear();
        for (h, d) in &make_frame(5, &payload(1, 10), 100, 1) {
            a.push(0, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out[0], Ev::Corrupt(3, 4));
    }

    #[test]
    fn fec_failure_with_too_few_units_on_deadline() {
        let mut a = asm();
        let mut st = PacketStats::new();
        let mut out = vec![];
        let f = make_frame(1, &payload(1, 300), 100, 1);
        // k=4, m=1: lose two source units -> never flushable.
        for &i in &[0usize, 3, 4] {
            a.push(0, &f[i].0, &f[i].1, &mut st, &mut rec(&mut out));
        }
        assert!(out.is_empty());
        a.poll(DEFAULT_DEADLINE_US, &mut rec(&mut out));
        assert_eq!(out, vec![Ev::Corrupt(1, 1), Ev::Idr]);
        assert_eq!(a.stats.frames_failed, 1);
    }

    #[test]
    fn waiting_for_idr_skips_p_frames_and_retries() {
        let cfg = FrameAssemblerConfig { max_units: 16, max_unit_size: 128, codec: Some(Codec::H264), ..Default::default() };
        let mut a = FrameAssembler::new(cfg);
        let mut st = PacketStats::new();
        let mut out = vec![];
        let idr = [0, 0, 0, 1, 0x65, 0x88, 0x80];
        let p = [0, 0, 0, 1, 0x41, 0x9a, 0x00];
        for (h, d) in &make_frame(1, &idr, 100, 1) {
            a.push(0, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out, vec![Ev::Frame { idx: 1, data: idr.to_vec(), idr: Some(true), fec: false }]);
        out.clear();
        // Frame 2 lost entirely, frame 3 is a P frame: gap -> IDR request; P frame skipped.
        for (h, d) in &make_frame(3, &p, 100, 1) {
            a.push(1_000, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out, vec![Ev::Corrupt(2, 2), Ev::Idr]);
        assert!(a.waiting_for_idr());
        assert_eq!(a.stats.frames_skipped_waiting_idr, 1);
        // Another P frame more than 1 s later: retry the IDR request, still skipped.
        out.clear();
        for (h, d) in &make_frame(4, &p, 100, 1) {
            a.push(1_001_000, h, d, &mut st, &mut rec(&mut out));
        }
        // Frame 3 was skipped, so it is reported as not completed.
        assert_eq!(out, vec![Ev::Corrupt(3, 3), Ev::Idr]);
        // IDR arrives: emitted, wait cleared.
        out.clear();
        for (h, d) in &make_frame(5, &idr, 100, 1) {
            a.push(1_002_000, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out[0], Ev::Corrupt(4, 4));
        assert_eq!(out[1], Ev::Frame { idx: 5, data: idr.to_vec(), idr: Some(true), fec: false });
        assert!(!a.waiting_for_idr());
    }

    fn conceal_asm() -> FrameAssembler {
        let cfg = FrameAssemblerConfig { max_units: 16, max_unit_size: 128, codec: Some(Codec::H265), conceal_loss: true, ..Default::default() };
        FrameAssembler::new(cfg)
    }

    /// H.265 access units: an IDR slice (type 19) and a TRAIL_R slice (type 1).
    const IDR_265: [u8; 7] = [0, 0, 0, 1, 0x26, 0x01, 0xaf];
    const P_265: [u8; 7] = [0, 0, 0, 1, 0x02, 0x01, 0xd0];

    fn frames(out: &[Ev]) -> Vec<u16> {
        out.iter().filter_map(|e| if let Ev::Frame { idx, .. } = e { Some(*idx) } else { None }).collect()
    }

    #[test]
    fn conceal_loss_reports_a_gap_without_an_idr_request_and_emits_the_next_p_frame() {
        let mut a = conceal_asm();
        let mut st = PacketStats::new();
        let mut out = vec![];
        for (h, d) in &make_frame(1, &IDR_265, 100, 1) {
            a.push(0, h, d, &mut st, &mut rec(&mut out));
        }
        // Frames 2 and 3 never arrive; 4 is a P frame.
        for (h, d) in &make_frame(4, &P_265, 100, 1) {
            a.push(1_000, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out[1..], [Ev::Corrupt(2, 3), Ev::Frame { idx: 4, data: P_265.to_vec(), idr: Some(false), fec: false }]);
        assert!(!a.waiting_for_idr());
        assert_eq!(a.stats.frames_skipped_waiting_idr, 0);
        // Long after: still no IDR request, frames keep flowing.
        for (h, d) in &make_frame(5, &P_265, 100, 1) {
            a.push(5_000_000, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(frames(&out), [1, 4, 5]);
        assert!(!out.contains(&Ev::Idr));
    }

    #[test]
    fn conceal_loss_reports_stalled_failed_and_rejected_frames_once_without_an_idr_request() {
        let mut a = conceal_asm();
        let mut st = PacketStats::new();
        let mut out = vec![];
        for (h, d) in &make_frame(1, &IDR_265, 100, 1) {
            a.push(0, h, d, &mut st, &mut rec(&mut out));
        }
        // Frame 2 stalls: abandoned at its deadline.
        let f2 = make_frame(2, &payload(5, 400), 100, 1);
        a.push(1_000, &f2[0].0, &f2[0].1, &mut st, &mut rec(&mut out));
        a.poll(1_000 + DEFAULT_DEADLINE_US, &mut rec(&mut out));
        // Frame 3 is incomplete when frame 4 starts: failed by the next frame.
        let f3 = make_frame(3, &payload(6, 400), 100, 1);
        a.push(20_000, &f3[0].0, &f3[0].1, &mut st, &mut rec(&mut out));
        for (h, d) in &make_frame(4, &P_265, 100, 1) {
            a.push(30_000, h, d, &mut st, &mut rec(&mut out));
        }
        // Frame 5's unit size is above max_unit_size: rejected and failed.
        let big = make_frame(5, &payload(1, 1000), 300, 1);
        a.push(40_000, &big[0].0, &big[0].1, &mut st, &mut rec(&mut out));
        for (h, d) in &make_frame(6, &P_265, 100, 1) {
            a.push(50_000, h, d, &mut st, &mut rec(&mut out));
        }
        assert_eq!(out[1..], [
            Ev::Corrupt(2, 2),
            Ev::Corrupt(3, 3),
            Ev::Frame { idx: 4, data: P_265.to_vec(), idr: Some(false), fec: false },
            Ev::Corrupt(5, 5),
            Ev::Frame { idx: 6, data: P_265.to_vec(), idr: Some(false), fec: false },
        ]);
        assert_eq!(a.stats.frames_failed, 3);
        assert!(!a.waiting_for_idr());
    }

    /// The default keeps today's behaviour on the same script: IDR request, P frames held back.
    #[test]
    fn without_conceal_loss_an_h265_gap_still_requests_an_idr_and_skips_p_frames() {
        let cfg = FrameAssemblerConfig { max_units: 16, max_unit_size: 128, codec: Some(Codec::H265), ..Default::default() };
        let mut a = FrameAssembler::new(cfg);
        let mut st = PacketStats::new();
        let mut out = vec![];
        for (fi, au, t) in [(1, &IDR_265, 0), (4, &P_265, 1_000), (5, &P_265, 2_000), (6, &IDR_265, 3_000)] {
            for (h, d) in &make_frame(fi, au, 100, 1) {
                a.push(t, h, d, &mut st, &mut rec(&mut out));
            }
        }
        assert_eq!(out[1..3], [Ev::Corrupt(2, 3), Ev::Idr]);
        assert_eq!(frames(&out), [1, 6]);
        assert_eq!(a.stats.frames_skipped_waiting_idr, 2);
    }

    #[test]
    fn rejects_bad_units() {
        let mut a = asm();
        let mut st = PacketStats::new();
        let mut out = vec![];
        let f = make_frame(1, &payload(1, 300), 100, 1);
        a.push(0, &f[0].0, &f[0].1, &mut st, &mut rec(&mut out));
        // duplicate
        a.push(0, &f[0].0, &f[0].1, &mut st, &mut rec(&mut out));
        // oversized
        a.push(0, &f[1].0, &[0u8; 101], &mut st, &mut rec(&mut out));
        // index out of range
        let mut h = f[1].0;
        h.unit_index = 40;
        a.push(0, &h, &f[1].1, &mut st, &mut rec(&mut out));
        assert_eq!(a.stats.units_rejected, 3);
        // A unit size above max_unit_size fails the frame.
        let mut b = asm();
        let big = make_frame(1, &payload(1, 1000), 300, 1);
        b.push(0, &big[0].0, &big[0].1, &mut st, &mut rec(&mut out));
        assert_eq!(out[out.len() - 2..], [Ev::Corrupt(1, 1), Ev::Idr]);
        // A frame of more units than there are slots fails, and its later units are rejected
        // rather than indexing past the slots.
        let mut c = asm();
        let mut h = f[0].0;
        h.units_in_frame_total = 600;
        h.units_in_frame_fec = 1;
        c.push(0, &h, &f[0].1, &mut st, &mut rec(&mut out));
        h.unit_index = 520;
        c.push(0, &h, &f[1].1, &mut st, &mut rec(&mut out));
        assert_eq!(c.stats.units_rejected, 2);
        // A deadline past the end of time is never reached, not an overflow.
        let mut d = FrameAssembler::new(FrameAssemblerConfig { max_units: 64, max_unit_size: 128, deadline_us: u64::MAX, ..Default::default() });
        d.push(u64::MAX - 10, &f[0].0, &f[0].1, &mut st, &mut rec(&mut out));
        assert_eq!(d.next_deadline(), Some(u64::MAX));
        d.poll(u64::MAX - 1, &mut rec(&mut out));
        assert_eq!(d.stats.frames_failed, 0);
        // A frame with no source unit fails rather than emitting an empty frame.
        let mut e = asm();
        let mut h = f[0].0;
        h.units_in_frame_fec = h.units_in_frame_total;
        out.clear();
        e.push(0, &h, &f[0].1, &mut st, &mut rec(&mut out));
        assert_eq!(out, [Ev::Corrupt(1, 1), Ev::Idr]);
    }

    /// Real captured frames (plaintext NALs): frame 1
    /// (k=1, m=1) and frame 2 (k=17, m=1). Every single lost source unit is recovered by FEC
    /// from the console's own parity unit, with units delivered in reverse order.
    #[test]
    fn real_capture_fec_recovery() {
        let pkts = av::tests::real_video();
        let mut ks = KeyState::new();
        let units: Vec<(AvHeader, Vec<u8>)> = pkts
            .iter()
            .map(|(p, nalu)| (av::parse(AvVersion::V9, p, &mut ks).unwrap(), nalu.clone()))
            .collect();
        let frame = |fi: u16| -> Vec<(AvHeader, Vec<u8>)> {
            units.iter().filter(|(h, _)| h.frame_index == fi).cloned().collect()
        };
        // Codec unknown so a fresh assembler joining at frame 2 does not skip the P frame.
        let cfg = FrameAssemblerConfig::default();
        for fi in [1u16, 2] {
            let f = frame(fi);
            let k = f.len() - 1;
            // Reference: all source units in order.
            let mut a = FrameAssembler::new(cfg);
            let mut st = PacketStats::new();
            let mut out = vec![];
            for (h, d) in &f {
                a.push(0, h, d, &mut st, &mut rec(&mut out));
            }
            let reference = match &out.last().unwrap() {
                Ev::Frame { data, fec: false, .. } => {
                    assert_eq!(detect_idr(Some(Codec::H264), data), Some(fi == 1), "frame 1 is IDR, frame 2 a P slice");
                    data.clone()
                }
                e => panic!("{e:?}"),
            };
            for lost in 0..k {
                let mut a = FrameAssembler::new(cfg);
                let mut out = vec![];
                for (h, d) in f.iter().rev() {
                    if h.unit_index as usize != lost {
                        a.push(0, h, d, &mut st, &mut rec(&mut out));
                    }
                }
                let frames: Vec<&Ev> = out.iter().filter(|e| matches!(e, Ev::Frame { .. })).collect();
                assert_eq!(frames.len(), 1, "frame {fi} lost {lost}: {out:?}");
                match frames[0] {
                    Ev::Frame { data, fec, .. } => {
                        assert!(*fec);
                        assert_eq!(data, &reference, "frame {fi} lost unit {lost}");
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    // ---- audio ----

    fn audio(frame_index: u16, source: u16, fec_n: u16, unit: u16, haptics: bool) -> (AvHeader, Vec<u8>) {
        let total = source + fec_n;
        let h = AvHeader {
            frame_index,
            units_in_frame_total: total,
            units_in_frame_fec: (unit << 8) | (fec_n << 4) | source,
            codec: AUDIO_CODEC,
            is_haptics: haptics,
            ..Default::default()
        };
        let mut d = vec![];
        for i in 0..total {
            let fi = if i < source { frame_index.wrapping_add(i) } else { frame_index.wrapping_sub(fec_n).wrapping_add(i - source) };
            d.extend(std::iter::repeat_n(fi as u8, unit as usize));
        }
        (h, d)
    }

    fn run_audio(r: &mut AudioReceiver, pk: &(AvHeader, Vec<u8>), out: &mut Vec<(u16, bool)>) {
        let mut st = PacketStats::new();
        r.push(&pk.0, &pk.1, &mut st, &mut |f| {
            assert!(f.data.iter().all(|&b| b == f.frame_index as u8));
            out.push((f.frame_index, f.from_redundancy))
        })
        .unwrap();
    }

    #[test]
    fn audio_dedupes_redundant_copies_and_recovers_gaps() {
        let mut r = AudioReceiver::new();
        let mut out = vec![];
        // Startup: packet at frame 0 with 2 redundant units would map below 0 and is skipped.
        run_audio(&mut r, &audio(0, 1, 2, 4, false), &mut out);
        assert_eq!(out, vec![(0, false)]);
        run_audio(&mut r, &audio(1, 1, 2, 4, false), &mut out);
        assert_eq!(out, vec![(0, false), (1, false)]);
        // Packet for frame 2 lost; frame 3 carries copies of 1 and 2.
        run_audio(&mut r, &audio(3, 1, 2, 4, false), &mut out);
        assert_eq!(out[2..], [(3, false), (2, true)]);
        // Duplicate packet: nothing new.
        run_audio(&mut r, &audio(3, 1, 2, 4, false), &mut out);
        assert_eq!(out.len(), 4);
    }

    #[test]
    fn audio_validation_and_haptics_order() {
        let mut r = AudioReceiver::new();
        let mut st = PacketStats::new();
        let (mut h, d) = audio(5, 1, 1, 4, false);
        h.codec = 3;
        assert_eq!(r.push(&h, &d, &mut st, &mut |_| {}), Err(AudioError::UnknownCodec));
        let (h, d) = audio(5, 1, 1, 4, false);
        assert_eq!(r.push(&h, &d[1..], &mut st, &mut |_| {}), Err(AudioError::SizeMismatch));
        let (mut h, d) = audio(5, 1, 1, 4, false);
        h.units_in_frame_total = 3;
        assert_eq!(r.push(&h, &d, &mut st, &mut |_| {}), Err(AudioError::UnitCountMismatch));

        let mut hr = AudioReceiver::new();
        let mut out = vec![];
        run_audio(&mut hr, &audio(10, 1, 1, 2, true), &mut out);
        run_audio(&mut hr, &audio(12, 1, 1, 2, true), &mut out);
        // Haptics: the redundant copy of 11 arrives after 12 and is not delivered.
        assert_eq!(out, vec![(10, false), (12, false)]);
    }

    #[test]
    fn idr_detection() {
        assert_eq!(detect_idr(Some(Codec::H264), &[0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x65]), Some(true));
        assert_eq!(detect_idr(Some(Codec::H264), &[0, 0, 1, 0x41, 0]), Some(false));
        assert_eq!(detect_idr(Some(Codec::H265), &[0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x26, 1]), Some(true));
        assert_eq!(detect_idr(Some(Codec::H265), &[0, 0, 1, 0x02, 1]), Some(false));
        assert_eq!(detect_idr(Some(Codec::H265Hdr), &[0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x26, 1]), Some(true));
        assert_eq!(detect_idr(Some(Codec::H265Hdr), &[0, 0, 1, 0x02, 1]), Some(false));
        assert_eq!(detect_idr(None, &[0, 0, 1, 0x65, 0]), None);
        assert_eq!(detect_idr(Some(Codec::H264), &[1, 2, 3]), None);
    }
}
