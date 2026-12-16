//! The synthetic recordings CI replays: a seeded stream of video with FEC, audio and haptics,
//! put through a seeded loss, reorder and delay pattern, and recorded as a live stream would
//! record it. The H.264 case ([`Case::h264`]) is random bytes behind slice start codes. The
//! H.265 case ([`Case::h265`]) carries the access units of rp-proto's
//! `testdata/phase0_cut.h265` (a capture cut after each slice header, already in the repo), so
//! the loss concealment (RefGate) has real parameter sets and slice headers to read; its loss
//! pattern drops whole frames too.
//!
//! The "live" side is a [`MediaRx`] run on a live stream's schedule: a Tick at every wake (the
//! assembly deadline, or 5 ms, as with the mic open) and each AV packet when it arrives, with
//! the asks it raised and the decoder's `needs_idr` edges recorded as Stream's tap records
//! them, and a `Poll` for each Tick whose poll fired. The replay polls only there, as the
//! live Ticks did; the comparison stays real because the replay rebuilds every frame, ask
//! and count from the records alone.

use crate::CountIo;
use rp_core::stream::io::LinkFacts;
use rp_core::stream::media_rx::{MediaKnobs, MediaRx};
use rp_core::stream::recording::{Media, Record, Writer, RING_BYTES};
use rp_proto::av::AvHeader;
use rp_proto::packet::AUDIO_CODEC;
use rp_proto::fec;
use rp_proto::stream::{Codec, StreamInfo, VideoProfile, AUDIO_HEADER_SIZE};
use std::io;
use std::path::Path;

pub const DEFAULT_SEED: u64 = 0x5eed_c0de;
const FPS: u64 = 60;
const SECONDS: u64 = 6;
const FRAME_US: u64 = 1_000_000 / FPS;
const DEADLINE_US: u64 = 2 * FRAME_US;
/// Bytes per video unit on the wire, padding header included.
const UNIT: usize = 1000;
const AUDIO_US: u64 = 10_000;
const AUDIO_BYTES: usize = 120;
/// The live side's Tick when nothing else is due (the stream's 5 ms with the mic open).
const TICK_US: u64 = 5_000;
const CONNECT_US: u64 = 50_000;

/// splitmix64: a seeded generator with no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// True with probability `per_mille` / 1000.
    fn chance(&mut self, per_mille: u64) -> bool {
        self.next() % 1000 < per_mille
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// What a synthetic stream carries.
pub struct Case {
    pub media: Media,
    /// The profile header (codec parameter sets).
    header: Vec<u8>,
    /// H.265: the access units, played once in order. H.264: none (random frames).
    aus: Vec<Vec<u8>>,
}

impl Case {
    /// H.264, random frames, no concealment (H.264 always waits for an IDR).
    pub fn h264() -> Self {
        let knobs = MediaKnobs { deadline_us: Some(DEADLINE_US), ..MediaKnobs::default() };
        let media = Media { codec: Codec::H264, fps: FPS as u32, knobs };
        Self { media, header: vec![0, 0, 0, 1, 0x67, 0x64, 0, 0x28, 0, 0, 0, 1, 0x68, 0xee], aus: vec![] }
    }

    /// H.265 from the cut capture, with the concealment's two settings.
    pub fn h265(drop_frame_every: Option<u32>, idr_wait_on_loss: bool) -> io::Result<Self> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rp-proto/testdata/phase0_cut.h265");
        let data = std::fs::read(p)?;
        let (mut header, mut aus) = (vec![], vec![]);
        for nal in rp_proto::hevc::nal_units(&data) {
            let unit = [&[0u8, 0, 0, 1][..], nal].concat();
            // Parameter sets (VPS, SPS, PPS and up) form the profile header; slices are AUs.
            if (nal[0] >> 1) & 0x3f >= 32 { header.extend(unit) } else { aus.push(unit) }
        }
        let knobs = MediaKnobs { deadline_us: Some(DEADLINE_US), drop_frame_every, idr_wait_on_loss };
        let media = Media { codec: Codec::H265, fps: FPS as u32, knobs };
        Ok(Self { media, header, aus })
    }
}

/// One AV packet and when it arrives.
struct Packet {
    t: u64,
    header: AvHeader,
    data: Vec<u8>,
}

fn info(case: &Case) -> StreamInfo {
    StreamInfo { video_profiles: vec![VideoProfile { width: 1920, height: 1080, header: case.header.clone() }], audio_header: [2; AUDIO_HEADER_SIZE] }
}

/// A random H.264 access unit of `k` units: an IDR or a P slice start code, then noise.
fn h264_payload(rng: &mut Rng, idr: bool, k: usize) -> Vec<u8> {
    let per = UNIT - 2;
    let len = (k - 1) * per + 1 + rng.below(per as u64) as usize;
    let mut payload: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
    payload[..5].copy_from_slice(&[0, 0, 0, 1, if idr { 0x65 } else { 0x41 }]);
    payload
}

/// The wire units of one frame: `payload` in source units (BE16 padding + bytes, the last one
/// shortened by its padding) and `m` parity units from `fec::encode`.
fn frame_units(frame_index: u16, payload: &[u8], m: usize) -> Vec<(AvHeader, Vec<u8>)> {
    let per = UNIT - 2;
    let len = payload.len();
    let k = len.div_ceil(per).max(1);
    let n = k + m;
    let mut buf = vec![0u8; n * UNIT];
    let mut wire = vec![UNIT; n];
    for i in 0..k {
        let chunk = &payload[i * per..((i + 1) * per).min(len)];
        let pad = per - chunk.len();
        buf[i * UNIT..i * UNIT + 2].copy_from_slice(&(pad as u16).to_be_bytes());
        buf[i * UNIT + 2..i * UNIT + 2 + chunk.len()].copy_from_slice(chunk);
        wire[i] = UNIT - pad;
    }
    if m > 0 {
        fec::encode(&mut buf, UNIT, UNIT, k, m).expect("fec parameters in range");
    }
    (0..n)
        .map(|i| {
            let h = AvHeader {
                is_video: true,
                frame_index,
                unit_index: i as u16,
                units_in_frame_total: n as u16,
                units_in_frame_fec: m as u16,
                ..Default::default()
            };
            (h, buf[i * UNIT..i * UNIT + wire[i]].to_vec())
        })
        .collect()
}

/// An audio or haptics packet: one unit, no FEC.
fn audio(frame_index: u16, haptics: bool, amp: i16) -> (AvHeader, Vec<u8>) {
    let h = AvHeader {
        frame_index,
        units_in_frame_total: 1,
        units_in_frame_fec: ((AUDIO_BYTES as u16) << 8) | 1,
        codec: AUDIO_CODEC,
        is_haptics: haptics,
        ..Default::default()
    };
    (h, (0..AUDIO_BYTES / 2).flat_map(|_| amp.to_le_bytes()).collect())
}

/// Every packet of the session in arrival order.
fn packets(seed: u64, case: &Case) -> Vec<Packet> {
    let mut rng = Rng(seed);
    let mut out = vec![];
    let start = CONNECT_US + 1_000;
    let mut packet_index = 0u16;
    let frames = if case.aus.is_empty() { SECONDS * FPS } else { (case.aus.len() as u64).min(SECONDS * FPS) };
    for f in 0..frames {
        let t0 = start + f * FRAME_US;
        let (payload, idr, m) = match case.aus.get(f as usize) {
            None => {
                let idr = f % 30 == 0;
                let k = if idr { 12 } else { 2 + rng.below(6) as usize };
                let m = if idr { 3 } else if rng.chance(700) { 1 + rng.below(2) as usize } else { 0 };
                (h264_payload(&mut rng, idr, k), idr, m)
            }
            Some(au) => {
                // Now and then a whole frame never arrives: what the concealment is for.
                if f > 0 && rng.chance(30) {
                    continue;
                }
                (au.clone(), f == 0, rng.below(2) as usize)
            }
        };
        let mut units = frame_units(f as u16, &payload, m);
        // A burst now and then: more units lost than FEC can repair.
        let burst = !idr && rng.chance(25);
        let mut i = 0;
        while i < units.len() {
            if i + 1 < units.len() && rng.chance(50) {
                units.swap(i, i + 1);
            }
            i += 1;
        }
        for (i, (mut h, d)) in units.into_iter().enumerate() {
            if rng.chance(15) || (burst && (1..4).contains(&i)) {
                continue;
            }
            h.packet_index = packet_index;
            packet_index = packet_index.wrapping_add(1);
            // Spread over most of the frame interval, a little jitter, and now and then a unit
            // late past the assembly deadline.
            let late = if rng.chance(5) { DEADLINE_US + 5_000 } else { 0 };
            let t = t0 + i as u64 * 900 + rng.below(400) + late;
            out.push(Packet { t, header: h, data: d });
        }
    }
    for a in 0..SECONDS * 1_000_000 / AUDIO_US {
        let t = start + a * AUDIO_US + rng.below(300);
        if !rng.chance(10) {
            let (header, data) = audio(a as u16, false, 0);
            out.push(Packet { t, header, data });
        }
        // Haptics strong enough to rumble from 1.0 to 1.5 s, and from 4.0 to 4.2 s.
        let ms = a * AUDIO_US / 1000;
        if (1000..1500).contains(&ms) || (4000..4200).contains(&ms) {
            let (header, data) = audio(a as u16, true, 9000);
            out.push(Packet { t: t + 2_000, header, data });
        }
    }
    out.sort_by_key(|p| p.t);
    out
}

/// What the decoder side says at `t`: it asks for an IDR now and then, as a sink does after
/// a dropped frame.
fn needs_idr(t: u64) -> bool {
    let ms = t / 1000;
    (2000..2100).contains(&ms) || (3500..3700).contains(&ms) || (5000..5050).contains(&ms)
}

/// Writes the H.264 synthetic recording for `seed` to `path`.
pub fn generate(path: &Path, seed: u64) -> io::Result<()> {
    generate_case(path, seed, &Case::h264())
}

/// Writes the synthetic recording of `case` for `seed` to `path`.
pub fn generate_case(path: &Path, seed: u64, case: &Case) -> io::Result<()> {
    let mut w = Writer::create(path, RING_BYTES, 0)?;
    let media = case.media;
    let mut live = MediaRx::new(media.config());
    let mut io = CountIo::default();
    let info = info(case);
    w.push(0, &Record::Start(media));
    w.push(20_000, &Record::Info(&info));
    live.configure(&info, &mut io);
    w.push(CONNECT_US, &Record::Connected);
    live.connected(CONNECT_US);
    let asks = |live: &mut MediaRx, w: &mut Writer, t: u64| {
        for a in live.asks() {
            w.push(t, &Record::Ask(a));
        }
    };
    asks(&mut live, &mut w, CONNECT_US);
    let mut needed = false;
    let mut next_tick = CONNECT_US + TICK_US;
    let mut last = CONNECT_US;
    let mut tick = |live: &mut MediaRx, w: &mut Writer, io: &mut CountIo, t: u64| {
        let n = needs_idr(t);
        if n != needed {
            needed = n;
            w.push(t, &Record::NeedsIdr(n));
        }
        if live.poll(t, n, io) {
            w.push(t, &Record::Poll);
        }
        asks(live, w, t);
    };
    for p in packets(seed, case) {
        // Every wake before this packet: the deadline when one is earlier, else the 5 ms tick.
        loop {
            let wake = live.next_deadline().map_or(next_tick, |d| d.min(next_tick));
            if wake > p.t {
                break;
            }
            tick(&mut live, &mut w, &mut io, wake);
            if wake == next_tick {
                next_tick += TICK_US;
            }
        }
        w.push(p.t, &Record::Av { header: p.header, data: &p.data });
        live.av(p.t, &p.header, &p.data, &mut io);
        asks(&mut live, &mut w, p.t);
        last = p.t;
    }
    let s = live.sample(last, true, LinkFacts::default());
    let totals = w.finish(last, s.net.frames, s.net.corrupt)?;
    if totals.recorder_dropped > 0 {
        return Err(io::Error::other(format!("the recorder dropped {} records", totals.recorder_dropped)));
    }
    Ok(())
}
