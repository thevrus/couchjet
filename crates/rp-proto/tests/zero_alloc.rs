//! Hot-path allocation check: a counting global allocator (this test binary only) records
//! allocations made on the current thread while counting is switched on. After warm-up, the
//! video receive path (Takion AV parse + MAC/decrypt seam -> FrameAssembler with out-of-order
//! units, FEC recovery, deadline abandonment) and audio pass-through must allocate nothing.

use rp_proto::av::{AvHeader, PacketStats};
use rp_proto::av::AvVersion;
use rp_proto::fec;
use rp_proto::frame::{AudioReceiver, FrameAssembler, FrameAssemblerConfig, FrameEvent};
use rp_proto::packet::NoCrypto;
use rp_proto::takion::{
    Takion, TakionConfig, TakionEvent, TakionSink, encode_cookie_ack, encode_init_ack, InitPayload,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counting;

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if ON.with(|o| o.get()) {
            COUNT.with(|c| c.set(c.get() + 1));
        }
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        if ON.with(|o| o.get()) {
            COUNT.with(|c| c.set(c.get() + 1));
        }
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn counted<R>(f: impl FnOnce() -> R) -> (R, u64) {
    COUNT.with(|c| c.set(0));
    ON.with(|o| o.set(true));
    let r = f();
    ON.with(|o| o.set(false));
    (r, COUNT.with(|c| c.get()))
}

const UNIT: usize = 1200;

/// Video datagrams (v9 layout, no nalu flag) for one frame with `fec_n` parity units.
fn frame_datagrams(frame_index: u16, packet_index: &mut u16, k: usize, fec_n: usize) -> Vec<Vec<u8>> {
    let n = k + fec_n;
    let mut buf = vec![0u8; n * UNIT];
    for i in 0..k {
        // padding 0, then bytes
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
            d.extend_from_slice(&buf[i * UNIT..(i + 1) * UNIT]);
            d
        })
        .collect()
}

struct Pipeline {
    asm: FrameAssembler,
    stats: PacketStats,
    frames: u64,
    corrupt: u64,
    now: u64,
}

impl TakionSink for Pipeline {
    fn transmit(&mut self, _d: &[u8]) {}
    fn event(&mut self, e: TakionEvent<'_>) {
        if let TakionEvent::Av { header, data } = e {
            let (frames, corrupt) = (&mut self.frames, &mut self.corrupt);
            self.asm.push(self.now, &header, data, &mut self.stats, &mut |ev| match ev {
                FrameEvent::Frame(f) => {
                    assert!(!f.data.is_empty());
                    *frames += 1
                }
                FrameEvent::CorruptFrame { .. } => *corrupt += 1,
                FrameEvent::RequestIdr => {}
            });
        }
    }
}

#[test]
fn video_and_audio_hot_path_does_not_allocate() {
    let tag = 0x1234_5678;
    let mut t: Takion<NoCrypto> = Takion::new(TakionConfig { enable_crypt: false, ..TakionConfig::new(tag, AvVersion::V9) }).unwrap();
    let mut p = Pipeline {
        asm: FrameAssembler::new(FrameAssemblerConfig::default()),
        stats: PacketStats::new(),
        frames: 0,
        corrupt: 0,
        now: 0,
    };
    let cap = p.asm.buffer_capacity();
    t.connect(0, &mut p);
    let init = InitPayload { tag: 0x1337, a_rwnd: 0x19000, outbound_streams: 0x64, inbound_streams: 0x64, initial_seq_num: 0x1337 };
    t.handle_datagram(0, &mut encode_init_ack(tag, &init, &[0; 32]), &mut p);
    t.handle_datagram(0, &mut encode_cookie_ack(tag), &mut p);

    // Pre-build all datagrams (allocation happens here, outside the counted region).
    let mut pidx = 0u16;
    let mut frames: Vec<Vec<Vec<u8>>> = Vec::new();
    for f in 1..=200u16 {
        let k = 4 + (f as usize % 60);
        let mut d = frame_datagrams(f, &mut pidx, k, 3);
        match f % 4 {
            0 => d.reverse(),                    // out of order
            1 => {
                d.remove(1); // FEC recovery of a lost source unit
                d.remove(0);
            }
            2 => d.truncate(k / 2), // abandoned at deadline
            _ => {}
        }
        frames.push(d);
    }
    let audio_hdr = AvHeader {
        units_in_frame_total: 3,
        units_in_frame_fec: (40 << 8) | (2 << 4) | 1,
        codec: 5,
        ..Default::default()
    };
    let audio_data = vec![0u8; 120];
    let mut audio = AudioReceiver::new();

    let run = |t: &mut Takion<NoCrypto>, p: &mut Pipeline, audio: &mut AudioReceiver, frames: &mut [Vec<Vec<u8>>], base: u16| {
        for (i, f) in frames.iter_mut().enumerate() {
            p.now += 16_000;
            for d in f.iter_mut() {
                t.handle_datagram(p.now, d, p);
            }
            let (asm, now) = (&mut p.asm, p.now);
            asm.poll(now + 9_000, &mut |_| {});
            let mut h = audio_hdr;
            h.frame_index = base.wrapping_add(i as u16 * 2);
            audio.push(&h, &audio_data, &mut p.stats, &mut |_| {}).unwrap();
        }
    };

    // Warm-up with the first 20 frames, then count over the remaining 180.
    let (warm, rest) = frames.split_at_mut(20);
    run(&mut t, &mut p, &mut audio, warm, 0);
    let ((), allocs) = counted(|| run(&mut t, &mut p, &mut audio, rest, 100));
    assert_eq!(allocs, 0, "allocations on the hot path after warm-up");
    assert_eq!(p.asm.buffer_capacity(), cap, "frame buffer never grows");
    assert!(p.frames >= 140, "frames emitted: {}", p.frames);
    assert!(p.asm.stats.frames_recovered >= 40);
    assert!(p.asm.stats.frames_failed >= 40, "failed: {}", p.asm.stats.frames_failed);
}
