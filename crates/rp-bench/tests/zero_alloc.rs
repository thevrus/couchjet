//! Section 8.5 through rp-core's public surface: after warm-up, `MediaRx::av`, `poll` and
//! draining the asks allocate nothing, on the synthetic recording's packets (FEC recovery,
//! corrupt reports, IDR asks, audio, haptics and rumble). Its own test binary, for the
//! counting allocator.

use rp_bench::CountIo;
use rp_core::stream::media_rx::MediaRx;
use rp_core::stream::recording::{Reader, Record};
use rp_proto::av::AvHeader;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::PathBuf;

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

fn counted(f: impl FnOnce()) -> u64 {
    COUNT.with(|c| c.set(0));
    ON.with(|o| o.set(true));
    f();
    ON.with(|o| o.set(false));
    COUNT.with(|c| c.get())
}

/// What a replay feeds MediaRx, read up front: reading the file allocates.
enum Step {
    Connected(u64),
    Av(u64, AvHeader, Vec<u8>),
    NeedsIdr(bool),
}

#[test]
fn av_and_poll_allocate_nothing_after_warm_up() {
    let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("alloc-{}.rprec", std::process::id()));
    rp_bench::synth::generate(&p, rp_bench::synth::DEFAULT_SEED).unwrap();
    let mut r = Reader::open(&p).unwrap();
    let (mut media, mut info, mut steps) = (None, None, vec![]);
    while let Some((t, rec)) = r.next_record().unwrap() {
        match rec {
            Record::Start(m) => media = Some(m),
            Record::Info(i) => info = Some(i.clone()),
            Record::Connected => steps.push(Step::Connected(t)),
            Record::Av { header, data } => steps.push(Step::Av(t, header, data.to_vec())),
            Record::NeedsIdr(v) => steps.push(Step::NeedsIdr(v)),
            Record::Ask(_) | Record::End(_) => {}
        }
    }
    let _ = std::fs::remove_file(&p);
    let m = media.unwrap();
    let mut rx = MediaRx::new(m.config());
    let mut io = CountIo::default();
    rx.configure(&info.unwrap(), &mut io);
    let mut needs_idr = false;
    let mut run = |rx: &mut MediaRx, io: &mut CountIo, steps: &[Step]| {
        for s in steps {
            match s {
                Step::Connected(t) => rx.connected(*t),
                Step::NeedsIdr(v) => needs_idr = *v,
                Step::Av(t, h, d) => {
                    while let Some(d) = rx.next_deadline().filter(|d| d <= t) {
                        rx.poll(d, needs_idr, io);
                    }
                    rx.poll(*t, needs_idr, io);
                    rx.av(*t, h, d, io);
                }
            }
            for a in rx.asks() {
                std::hint::black_box(a);
            }
        }
    };
    let (warm, hot) = steps.split_at(steps.len() / 4);
    run(&mut rx, &mut io, warm);
    assert_eq!(counted(|| drop(std::hint::black_box(vec![1u8]))), 1, "the counter sees allocations");
    let before = io.clone();
    let n = counted(|| run(&mut rx, &mut io, hot));
    assert_eq!(n, 0, "allocations after warm-up");
    assert!(io.frames > before.frames && io.rumbles > before.rumbles && io.audio > before.audio, "the hot part exercised the paths: {io:?}");
}
