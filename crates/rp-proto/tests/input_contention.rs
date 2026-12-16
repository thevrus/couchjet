//! Controller sends vs. the video receive path, without a console. The receive side runs the
//! real Takion AV path with GkCrypt (MAC check, in-place decrypt) into a FrameAssembler (FEC)
//! and copies each finished frame, as the engine's `rp-session` thread does. The input side
//! sends FEEDBACK_STATE packets the way `rp-input` does, through a `FeedbackTx`.
//!
//! - `input_send_does_not_wait_for_av_work`: deterministic. The receive thread is parked inside
//!   an AV event; a controller send must still complete.
//! - `keyframe_input_wait` (ignored, a benchmark): send wait while keyframes stream in.
//!   `cargo test -p rp-proto --release --test input_contention -- --ignored --nocapture`

use rp_proto::av::PacketStats;
use rp_proto::av::AvVersion;
use rp_proto::fec;
use rp_proto::frame::{FrameAssembler, FrameAssemblerConfig, FrameEvent};
use rp_proto::gkcrypt::GkCrypt;
use rp_proto::takion::{
    InitPayload, Takion, TakionConfig, TakionEvent, TakionSink, encode_cookie_ack, encode_init_ack,
};
use rp_proto::packet::packet_mac;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const TAG: u32 = 0x1234_5679;
const UNIT: usize = 1200;
const HS_KEY: [u8; 16] = [7; 16];
const SECRET: [u8; 32] = [9; 32];
/// Console side encrypts with our remote key.
const REMOTE_INDEX: u8 = 3;
const LOCAL_INDEX: u8 = 2;

fn connected(sink: &mut impl TakionSink) -> Takion<GkCrypt> {
    let mut t = Takion::new(TakionConfig::new(TAG, AvVersion::V9)).unwrap();
    t.connect(0, sink);
    let init = InitPayload { tag: 0x1337, a_rwnd: 0x19000, outbound_streams: 0x64, inbound_streams: 0x64, initial_seq_num: 0x1337 };
    t.handle_datagram(0, &mut encode_init_ack(TAG, &init, &[0; 32]), sink);
    t.handle_datagram(0, &mut encode_cookie_ack(TAG), sink);
    t.set_crypt(GkCrypt::new(LOCAL_INDEX, &HS_KEY, &SECRET), GkCrypt::new(REMOTE_INDEX, &HS_KEY, &SECRET), sink);
    t
}

/// One keyframe of `k` source + `fec_n` parity units (v9 video layout), encrypted and MAC'd as
/// the console sends it. `key_pos` advances across calls.
fn keyframe(frame_index: u16, packet_index: &mut u16, key_pos: &mut u64, k: usize, fec_n: usize) -> Vec<Vec<u8>> {
    let mut console = GkCrypt::new(REMOTE_INDEX, &HS_KEY, &SECRET);
    let n = k + fec_n;
    let mut buf = vec![0u8; n * UNIT];
    for i in 0..k {
        for (j, b) in buf[i * UNIT + 2..(i + 1) * UNIT].iter_mut().enumerate() {
            *b = (j as u8) ^ (i as u8) ^ frame_index as u8;
        }
    }
    fec::encode(&mut buf, UNIT, UNIT, k, fec_n).unwrap();
    (0..n)
        .map(|i| {
            let mut d = vec![0u8; 0x15];
            d[0] = 0x02;
            d[1..3].copy_from_slice(&packet_index.to_be_bytes());
            *packet_index = packet_index.wrapping_add(1);
            d[3..5].copy_from_slice(&frame_index.to_be_bytes());
            let dw = ((i as u32) << 21) | (((n - 1) as u32) << 10) | fec_n as u32;
            d[5..9].copy_from_slice(&dw.to_be_bytes());
            d[9] = 3;
            d[0xe..0x12].copy_from_slice(&(*key_pos as u32).to_be_bytes());
            d.extend_from_slice(&buf[i * UNIT..(i + 1) * UNIT]);
            console.decrypt(*key_pos + 16, &mut d[0x15..]);
            packet_mac(Some(&mut console), &mut d, *key_pos).unwrap();
            *key_pos += (16 + UNIT) as u64;
            d
        })
        .collect()
}

/// The engine's `Rx`: assemble, then copy the whole frame out (the decode queue copy).
struct Rx {
    asm: FrameAssembler,
    stats: PacketStats,
    frame_copy: Vec<u8>,
    frames: u64,
    av: u64,
    /// Parks the thread inside the first AV event until the other side says go.
    park: Option<(Sender<()>, Receiver<()>)>,
}

impl Rx {
    fn new() -> Self {
        let cfg = FrameAssemblerConfig { deadline_us: u64::MAX / 4, ..Default::default() };
        Self { asm: FrameAssembler::new(cfg), stats: PacketStats::new(), frame_copy: Vec::with_capacity(1 << 20), frames: 0, av: 0, park: None }
    }
}

impl TakionSink for Rx {
    fn transmit(&mut self, _: &[u8]) {}
    fn event(&mut self, e: TakionEvent<'_>) {
        let TakionEvent::Av { header, data } = e else { return };
        self.av += 1;
        if let Some((entered, go)) = self.park.take() {
            entered.send(()).unwrap();
            let _ = go.recv_timeout(Duration::from_secs(5));
        }
        let (copy, frames) = (&mut self.frame_copy, &mut self.frames);
        self.asm.push(0, &header, data, &mut self.stats, &mut |ev| {
            if let FrameEvent::Frame(f) = ev {
                copy.clear();
                copy.extend_from_slice(f.data);
                *frames += 1;
            }
        });
    }
}

struct Null;
impl TakionSink for Null {
    fn transmit(&mut self, _: &[u8]) {}
    fn event(&mut self, _: TakionEvent<'_>) {}
}

/// A FEEDBACK_STATE-sized payload (V12 state is 0x1c bytes).
const STATE: [u8; 0x1c] = [0x55; 0x1c];

#[test]
fn input_send_does_not_wait_for_av_work() {
    let mut rx = Rx::new();
    let tk = Arc::new(Mutex::new(connected(&mut rx)));
    let fb = tk.lock().unwrap().feedback_tx();
    let (entered_tx, entered) = channel();
    let (go, go_rx) = channel();
    rx.park = Some((entered_tx, go_rx));
    let (mut pidx, mut kp) = (0u16, 0x100u64);
    let mut d = keyframe(1, &mut pidx, &mut kp, 2, 0).remove(0);

    let rx_tk = tk.clone();
    let receiver = thread::spawn(move || {
        // As `rp-session`: the lock is held for the whole datagram.
        rx_tk.lock().unwrap().handle_datagram(1, &mut d, &mut rx);
        rx.av
    });
    entered.recv_timeout(Duration::from_secs(5)).expect("receive thread reached the AV event");

    let (sent_tx, sent) = channel();
    let input = thread::spawn(move || {
        // As `rp-input`.
        let ok = fb.send_state(1, &STATE, &mut Null);
        sent_tx.send(ok).unwrap();
    });
    let r = sent.recv_timeout(Duration::from_millis(500));
    go.send(()).unwrap();
    assert_eq!(receiver.join().unwrap(), 1);
    input.join().unwrap();
    assert_eq!(r, Ok(true), "a controller send waited for the receive thread's AV work");
}

fn pct(v: &mut [u64], p: f64) -> u64 {
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p) as usize]
}

#[test]
#[ignore = "benchmark: run with --release -- --ignored --nocapture"]
fn keyframe_input_wait() {
    const KEYFRAMES: u16 = 60;
    const K: usize = 230; // ~270 KB; k + fec stays within the 8-bit FEC field
    const FEC_N: usize = 25;
    const FRAME: Duration = Duration::from_micros(16_667);
    let mut rx = Rx::new();
    let tk = Arc::new(Mutex::new(connected(&mut rx)));
    let fb = tk.lock().unwrap().feedback_tx();
    let (mut pidx, mut kp) = (0u16, 0x100u64);
    let mut frames: Vec<Vec<Vec<u8>>> = (1..=KEYFRAMES).map(|f| keyframe(f, &mut pidx, &mut kp, K, FEC_N)).collect();
    // Two FEC-recovered units per frame, as on a lossy link.
    for f in &mut frames {
        f.remove(3);
        f.remove(7);
    }

    let start = Arc::new(Barrier::new(2));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (rx_tk, s1, d1) = (tk.clone(), start.clone(), done.clone());
    let receiver = thread::spawn(move || {
        let mut holds = Vec::new();
        s1.wait();
        let mut bursts = Vec::new();
        let t0 = Instant::now();
        for (i, f) in frames.iter_mut().enumerate() {
            // One keyframe per 60 fps frame slot, its datagrams back to back (a socket backlog:
            // `recv` returns at once, so the lock is free only between two datagrams).
            if let Some(idle) = (t0 + FRAME * i as u32).checked_duration_since(Instant::now()) {
                thread::sleep(idle);
            }
            let b = Instant::now();
            for d in f.iter_mut() {
                let mut g = rx_tk.lock().unwrap();
                let h = Instant::now();
                g.handle_datagram(1, d, &mut rx);
                holds.push(h.elapsed().as_nanos() as u64);
            }
            bursts.push(b.elapsed().as_nanos() as u64);
        }
        d1.store(true, std::sync::atomic::Ordering::Relaxed);
        (holds, bursts, rx.frames)
    });

    let mut waits = Vec::new();
    start.wait();
    let mut seq = 0u16;
    while !done.load(std::sync::atomic::Ordering::Relaxed) {
        let t = Instant::now();
        let ok = fb.send_state(seq, &STATE, &mut Null);
        waits.push(t.elapsed().as_nanos() as u64);
        assert!(ok);
        seq = seq.wrapping_add(1);
        thread::sleep(Duration::from_micros(250));
    }
    let (mut holds, mut bursts, decoded) = receiver.join().unwrap();
    assert_eq!(decoded, KEYFRAMES as u64);
    let n = waits.len();
    let over_50us = waits.iter().filter(|&&w| w > 50_000).count();
    println!(
        "receive: {} datagrams, keyframe burst p50 {} ns; hold per datagram p50 {} ns, p99 {} ns, max {} ns",
        holds.len(),
        pct(&mut bursts, 0.5),
        pct(&mut holds, 0.5),
        pct(&mut holds, 0.99),
        pct(&mut holds, 1.0)
    );
    println!(
        "input send wait: n {n}, p50 {} ns, p99 {} ns, max {} ns, >50 us: {over_50us}",
        pct(&mut waits, 0.5),
        pct(&mut waits, 0.99),
        pct(&mut waits, 1.0)
    );
}
