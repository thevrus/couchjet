//! Device smoke test: `cargo run -p rp-audio --example smoke [-- --audible]`.
//! Feeds 2 s of a 440 Hz Opus tone at real-time pace into the default output device (muted
//! unless `--audible`) and prints the sink's stats once a second.

use std::time::{Duration, Instant};

const PS5_HEADER: [u8; 14] = [2, 16, 0, 0, 0xbb, 0x80, 0, 0, 0x01, 0xe0, 0, 0, 0, 0];

fn main() {
    let audible = std::env::args().any(|a| a == "--audible");
    let mut sink = rp_audio::open_default();
    let fmt = sink.configure(&PS5_HEADER).expect("configure");
    println!("format {fmt:?}");
    sink.control().set_volume(if audible { 0.3 } else { 0.0 });

    let mut enc = opus::Encoder::new(48_000, opus::Channels::Stereo, opus::Application::LowDelay).unwrap();
    let mut buf = [0u8; 1276];
    let start = Instant::now();
    let mut last_log = start;
    for f in 0..200u32 {
        let pcm: Vec<f32> = (0..480)
            .flat_map(|i| {
                let v = 0.5 * ((f * 480 + i) as f32 / 48_000.0 * 440.0 * std::f32::consts::TAU).sin();
                [v, v]
            })
            .collect();
        let n = enc.encode_float(&pcm, &mut buf).unwrap();
        sink.push(f as u16, &buf[..n]);
        let due = start + Duration::from_millis(10 * (f as u64 + 1));
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        if last_log.elapsed() >= Duration::from_secs(1) {
            println!("{}", sink.stats());
            last_log = Instant::now();
        }
    }
    std::thread::sleep(Duration::from_millis(100));
    println!("{}", sink.stats());
}
