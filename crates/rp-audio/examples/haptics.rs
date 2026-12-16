//! DualSense haptics check, no console needed: `cargo run -p rp-audio --example haptics`.
//! Plug the pad in by USB first. Lists the output devices, then plays 160 Hz on the left
//! actuator for 1 s, on the right for 1 s, then three short pulses on both. The pad's speaker
//! must stay silent.

use cpal::traits::{DeviceTrait, HostTrait};
use rp_audio::{HapticsControl, HapticsOut};
use std::time::{Duration, Instant};

fn main() {
    for d in cpal::default_host().output_devices().expect("output devices") {
        let name = d.description().map(|x| x.name().to_string()).unwrap_or_default();
        let ch = d.supported_output_configs().map(|c| c.map(|r| r.channels()).max().unwrap_or(0)).unwrap_or(0);
        println!("output: {name:?}, up to {ch} channels, dualsense name: {}", rp_audio::haptics::is_dualsense(&name));
    }
    let mut out = HapticsOut::open(HapticsControl::default());
    let t0 = Instant::now();
    while !out.active() && t0.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(50));
    }
    if !out.active() {
        println!("no DualSense audio device with 4 channels: is the pad plugged in by USB?");
        std::process::exit(1);
    }
    println!("haptics device open; playing left, right, then pulses on both");
    let start = Instant::now();
    // 10 ms frames of 30 stereo samples at 3 kHz, as the PS5 sends them.
    for f in 0..300u64 {
        let (l, r) = match f {
            0..100 => (1.0, 0.0),
            100..200 => (0.0, 1.0),
            _ if (f - 200) % 33 < 10 => (1.0, 1.0),
            _ => (0.0, 0.0),
        };
        let mut pcm = [0u8; 120];
        for (i, s) in pcm.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = 0.6 * ((f * 30 + i as u64) as f32 / 3_000.0 * 160.0 * std::f32::consts::TAU).sin();
            s[..2].copy_from_slice(&((v * l * 32_767.0) as i16).to_le_bytes());
            s[2..].copy_from_slice(&((v * r * 32_767.0) as i16).to_le_bytes());
        }
        if !out.push(&pcm) {
            println!("device went away at frame {f}");
            std::process::exit(1);
        }
        let due = start + Duration::from_millis(10 * (f + 1));
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    std::thread::sleep(Duration::from_millis(100));
    println!("done");
}
