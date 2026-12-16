//! DualSense haptics: the console's haptics stream played on the pad's own actuators.
//!
//! Over USB a DualSense is also a 4-channel USB audio output: channels 1/2 are its speaker and
//! headphone jack, channels 3/4 drive the left and right voice-coil actuators. The PS5 sends
//! haptics as s16le stereo PCM at 3 kHz in 10 ms frames; this module upsamples it to the
//! device's rate and plays it on channels 3/4, with silence on the rest. The device is found by
//! name, opened with 4 channels at 48 kHz, stereo is copied to channels 3/4, and at most 60 ms
//! is queued.
//!
//! Over Bluetooth the pad is not an audio device and macOS has no public way to send it a
//! waveform, so [`HapticsOut::push`] returns false and the caller falls back to rumble.
//!
//! Threads:
//! - The session's receive thread calls [`HapticsOut::push`]: a copy into a wait-free ring.
//! - A watcher thread owns the device stream. While haptics are on and no stream is open it
//!   looks for the device every [`POLL`], so a pad plugged in mid-session is picked up. With a
//!   stream open, or haptics off, it sleeps until the stream's error callback (pad pulled out)
//!   or the on/off switch wakes it.
//! - The device callback upsamples by linear interpolation. The stream is band-limited to
//!   1.5 kHz and the actuators respond to a few hundred Hz; the images linear interpolation
//!   leaves near 3 kHz are 40 dB or more down for content below 300 Hz.
//!
//! Latency: playback starts once [`PREFILL`] frames (20 ms) are queued and restarts the same way
//! after running dry. More than [`MAX_QUEUED`] (60 ms, e.g. after a network stall) is cut back
//! to the prefill, oldest first.

use crate::AtomicF32;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crate::output::{request_device_buffer, with_sample_format};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Sample rate of the console's haptics stream.
pub const HAPTICS_RATE: u32 = 3_000;
/// Stream frames (stereo samples) queued before playback starts: 20 ms.
pub const PREFILL: usize = 60;
/// Most stream frames kept queued: 60 ms.
pub const MAX_QUEUED: usize = 180;
/// The first actuator channel (0-based); the second follows it.
pub const ACTUATOR_CHANNEL: usize = 2;
/// Channels a device needs to count as a DualSense.
const DEVICE_CHANNELS: u16 = 4;
const RING_FRAMES: usize = 600;
const DEVICE_RATE: u32 = 48_000;
/// How often to look for the device while none is open.
const POLL: Duration = Duration::from_secs(2);

/// One stereo sample: left actuator, right actuator.
pub type Frame = [i16; 2];

/// The stereo samples of one haptics frame (s16le, interleaved). `None` for an empty buffer or
/// one that isn't whole stereo samples.
pub fn frames(pcm: &[u8]) -> Option<impl Iterator<Item = Frame> + '_> {
    if pcm.is_empty() || !pcm.len().is_multiple_of(4) {
        return None;
    }
    Some(pcm.as_chunks::<4>().0.iter().map(|s| [i16::from_le_bytes([s[0], s[1]]), i16::from_le_bytes([s[2], s[3]])]))
}

/// Whether an audio output with this name is a DualSense. macOS names it "DualSense Wireless
/// Controller" ("DualSense Edge Wireless Controller" for the Edge); some systems drop the
/// first word. A DualShock 4 also matches the short name but has 2 channels, so it is turned
/// down by the channel count.
pub fn is_dualsense(name: &str) -> bool {
    name.contains("DualSense") || name.contains("Wireless Controller")
}

/// Upsamples the haptics stream to the device rate and writes it to the actuator channels.
/// Lives in the device callback: no allocation, no locks.
pub struct Renderer {
    /// Stream frames per device frame.
    step: f64,
    /// Position between `prev` and `next`, 0..1.
    pos: f64,
    prev: [f32; 2],
    next: [f32; 2],
    playing: bool,
    /// Strength applied to each stream sample as it is pulled, 0..=1.
    gain: f32,
}

impl Renderer {
    pub fn new(device_rate: u32) -> Self {
        Renderer { step: f64::from(HAPTICS_RATE) / f64::from(device_rate), pos: 0.0, prev: [0.0; 2], next: [0.0; 2], playing: false, gain: 1.0 }
    }

    pub fn set_gain(&mut self, gain: f32) {
        self.gain = gain;
    }

    /// Fills `data` (interleaved device frames of `channels` channels) from the ring.
    pub fn fill<T: Sample + FromSample<f32>>(&mut self, rx: &mut Consumer<Frame>, channels: usize, data: &mut [T]) {
        let queued = rx.slots();
        if queued > MAX_QUEUED {
            for _ in PREFILL..queued {
                let _ = rx.pop();
            }
        }
        if !self.playing && rx.slots() >= PREFILL {
            self.playing = true;
        }
        for out in data.chunks_exact_mut(channels) {
            let t = self.pos as f32;
            let l = self.prev[0] + (self.next[0] - self.prev[0]) * t;
            let r = self.prev[1] + (self.next[1] - self.prev[1]) * t;
            write_frame(l, r, out);
            self.pos += self.step;
            while self.pos >= 1.0 {
                self.pos -= 1.0;
                self.prev = self.next;
                self.next = self.pull(rx);
            }
        }
    }

    /// The next stream frame, or silence while waiting for the prefill.
    fn pull(&mut self, rx: &mut Consumer<Frame>) -> [f32; 2] {
        if !self.playing {
            return [0.0; 2];
        }
        match rx.pop() {
            Ok([l, r]) => [scaled(l, self.gain), scaled(r, self.gain)],
            Err(_) => {
                self.playing = false;
                [0.0; 2]
            }
        }
    }
}

/// One stream sample as -1.0..1.0 times `gain`.
fn scaled(s: i16, gain: f32) -> f32 {
    f32::from(s) / 32_768.0 * gain
}

/// One device frame: the actuators on channels 3/4, silence on the speaker channels and any
/// others. A device with fewer than 4 channels gets silence.
fn write_frame<T: Sample + FromSample<f32>>(l: f32, r: f32, out: &mut [T]) {
    for (i, x) in out.iter_mut().enumerate() {
        let v = match i {
            ACTUATOR_CHANNEL => l,
            i if i == ACTUATOR_CHANNEL + 1 => r,
            _ => 0.0,
        };
        *x = T::from_sample(v);
    }
}

/// The haptics switch and strength, settable from any thread. Cloning shares them.
#[derive(Debug, Clone)]
pub struct HapticsControl(Arc<Switch>);

#[derive(Debug)]
struct Switch {
    on: AtomicBool,
    /// 0.0..=1.0; applied by the device callback.
    gain: AtomicF32,
    /// The watcher thread, parked while there is nothing to poll for.
    watcher: Mutex<Option<thread::Thread>>,
}

impl Default for HapticsControl {
    fn default() -> Self {
        HapticsControl(Arc::new(Switch {
            on: AtomicBool::new(true),
            gain: AtomicF32::new(1.0),
            watcher: Mutex::new(None),
        }))
    }
}

impl HapticsControl {
    /// DualSense haptics on the pad's actuators ([`HapticsOut`]); on by default. Off sends
    /// the haptics stream back to the rumble fallback.
    pub fn set_enabled(&self, on: bool) {
        self.0.on.store(on, Relaxed);
        self.wake();
    }
    pub fn enabled(&self) -> bool {
        self.0.on.load(Relaxed)
    }
    /// Strength of the haptics on the pad's actuators, clamped to 0.0..=1.0 (NaN is full
    /// strength); 1.0 by default. Takes effect within one device buffer.
    pub fn set_gain(&self, gain: f32) {
        self.0.gain.set(if gain.is_nan() { 1.0 } else { gain.clamp(0.0, 1.0) });
    }
    pub fn gain(&self) -> f32 {
        self.0.gain.get()
    }

    /// Wakes the watcher to look at the switch and the stream again.
    fn wake(&self) {
        if let Ok(w) = self.0.watcher.lock()
            && let Some(t) = w.as_ref()
        {
            t.unpark();
        }
    }
}

/// What the receive thread, the watcher and the device callback share.
struct State {
    control: HapticsControl,
    /// The device stream is running.
    active: AtomicBool,
    /// The device stream reported an error (pad unplugged); frames go back to the caller at
    /// once and the watcher rebuilds the stream.
    failed: AtomicBool,
    stop: AtomicBool,
    /// Only the current stream's callback takes this, with `try_lock`.
    rx: Mutex<Consumer<Frame>>,
}

/// The receive thread's end. Dropping it closes the device.
pub struct HapticsOut {
    tx: Producer<Frame>,
    state: Arc<State>,
    watcher: Option<JoinHandle<()>>,
}

impl HapticsOut {
    /// Looks for a DualSense audio device now and for as long as this lives. `control` carries
    /// the on/off switch and the strength.
    pub fn open(control: HapticsControl) -> Self {
        let mut out = Self::off_with(control);
        let st = out.state.clone();
        out.watcher = thread::Builder::new().name("rp-haptics".into()).spawn(move || watch(&st)).ok();
        out
    }

    /// Never plays: [`HapticsOut::push`] always returns false. For headless runs and tests.
    pub fn off() -> Self {
        Self::off_with(HapticsControl::default())
    }

    fn off_with(control: HapticsControl) -> Self {
        let (tx, rx) = RingBuffer::new(RING_FRAMES);
        let state = Arc::new(State {
            control,
            active: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            rx: Mutex::new(rx),
        });
        HapticsOut { tx, state, watcher: None }
    }

    /// Whether frames pushed now reach the pad's actuators.
    pub fn active(&self) -> bool {
        let st = &self.state;
        st.active.load(Relaxed) && !st.failed.load(Relaxed) && st.control.enabled()
    }

    /// One haptics frame as `AudioReceiver` delivers it. Returns true when the actuators take
    /// it; on false the caller should fall back to rumble. Never blocks or allocates.
    pub fn push(&mut self, pcm: &[u8]) -> bool {
        if !self.active() {
            return false;
        }
        let Some(frames) = frames(pcm) else { return false };
        for f in frames {
            // Full only when the device stopped pulling: dropping is right.
            let _ = self.tx.push(f);
        }
        true
    }
}

impl Drop for HapticsOut {
    fn drop(&mut self) {
        self.state.stop.store(true, Relaxed);
        // Not joined: closing the device can wait on Core Audio, and this runs on the receive
        // thread. The watcher sees `stop` and closes the device on its own.
        if let Some(w) = self.watcher.take() {
            w.thread().unpark();
        }
    }
}

/// Opens the device when it appears and haptics are on, closes it when it fails or they go off.
fn watch(st: &Arc<State>) {
    watch_with(st, |st| find_device().and_then(|d| open_stream(&d, st).ok()));
}

/// [`watch`] with the device opening swapped out, so the scheduling can be tested without a pad.
fn watch_with<S>(st: &Arc<State>, mut open: impl FnMut(&Arc<State>) -> Option<S>) {
    // Registered before the first look at the switch, so a wake-up cannot be missed.
    if let Ok(mut w) = st.control.0.watcher.lock() {
        *w = Some(thread::current());
    }
    let mut stream: Option<S> = None;
    while !st.stop.load(Relaxed) {
        let on = st.control.enabled();
        if stream.is_some() && (!on || st.failed.load(Relaxed)) {
            st.active.store(false, Relaxed);
            stream = None;
        }
        if stream.is_none() && on {
            st.failed.store(false, Relaxed);
            // No callback is running: drop frames left from before the pad went away.
            if let Ok(mut rx) = st.rx.lock() {
                while rx.pop().is_ok() {}
            }
            if let Some(s) = open(st) {
                stream = Some(s);
                st.active.store(true, Relaxed);
            }
        }
        if stream.is_some() || !on {
            thread::park();
        } else {
            thread::park_timeout(POLL);
        }
    }
    st.active.store(false, Relaxed);
}

/// The first output named like a DualSense that has the actuator channels.
fn find_device() -> Option<cpal::Device> {
    cpal::default_host().output_devices().ok()?.find(|d| {
        d.description().is_ok_and(|x| is_dualsense(x.name()))
            && d.supported_output_configs().is_ok_and(|mut c| c.any(|r| r.channels() >= DEVICE_CHANNELS))
    })
}

/// 4 channels or more; then 48 kHz, f32, exactly 4 channels.
fn open_stream(device: &cpal::Device, st: &Arc<State>) -> Result<cpal::Stream, cpal::Error> {
    let range = device
        .supported_output_configs()?
        .filter(|r| r.channels() >= DEVICE_CHANNELS)
        .max_by_key(|r| (r.contains_rate(DEVICE_RATE), r.sample_format() == SampleFormat::F32, r.channels() == DEVICE_CHANNELS))
        .ok_or(cpal::Error::from(cpal::ErrorKind::UnsupportedConfig))?;
    let sc = if range.contains_rate(DEVICE_RATE) { range.with_sample_rate(DEVICE_RATE) } else { range.with_max_sample_rate() };
    let mut config = sc.config();
    request_device_buffer(&mut config, &sc);
    let stream = with_sample_format!(
        sc.sample_format(),
        build(device, config, st),
        _ => Err(cpal::Error::from(cpal::ErrorKind::UnsupportedConfig))
    )?;
    stream.play()?;
    Ok(stream)
}

fn build<T>(device: &cpal::Device, config: StreamConfig, st: &Arc<State>) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels);
    let mut renderer = Renderer::new(config.sample_rate);
    let (data_st, err_st) = (st.clone(), st.clone());
    device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| match data_st.rx.try_lock() {
            Ok(mut rx) => {
                renderer.set_gain(data_st.control.gain());
                renderer.fill(&mut rx, channels, data);
            }
            Err(_) => data.fill(T::from_sample(0.0)),
        },
        // An xrun is a glitch on a stream that still works; anything else means reopen.
        move |e: cpal::Error| {
            if e.kind() != cpal::ErrorKind::Xrun {
                err_st.failed.store(true, Relaxed);
                err_st.control.wake();
            }
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring() -> (Producer<Frame>, Consumer<Frame>) {
        RingBuffer::new(RING_FRAMES)
    }

    /// Device frames at 48 kHz for `stream_frames` of the stream.
    fn render(r: &mut Renderer, rx: &mut Consumer<Frame>, stream_frames: usize, channels: usize) -> Vec<f32> {
        let mut out = vec![9.0f32; stream_frames * 16 * channels];
        r.fill(rx, channels, &mut out);
        out
    }

    #[test]
    fn parses_s16le_stereo() {
        let pcm = [0x34, 0x12, 0xff, 0xff, 0x00, 0x80, 0xff, 0x7f];
        let f: Vec<Frame> = frames(&pcm).unwrap().collect();
        assert_eq!(f, [[0x1234, -1], [i16::MIN, i16::MAX]]);
        // A PS5 frame: 120 bytes, 30 stereo samples (10 ms at 3 kHz).
        assert_eq!(frames(&[0; 120]).unwrap().count(), 30);
        assert!(frames(&[]).is_none());
        assert!(frames(&[0; 118]).is_none());
    }

    #[test]
    fn gain_scales_samples() {
        assert_eq!(scaled(16_384, 1.0), 0.5);
        assert_eq!(scaled(16_384, 0.4), 0.5 * 0.4);
        assert_eq!(scaled(i16::MIN, 0.7), -0.7);
        assert_eq!(scaled(i16::MAX, 0.0), 0.0);
        let (mut tx, mut rx) = ring();
        for _ in 0..PREFILL + 8 {
            tx.push([16_384, -16_384]).unwrap();
        }
        let mut r = Renderer::new(48_000);
        r.set_gain(0.5);
        let out = render(&mut r, &mut rx, 8, 4);
        let peak = out.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak > 0.2 && peak <= 0.25 + 1e-6, "{peak}");
    }

    #[test]
    fn names() {
        assert!(is_dualsense("DualSense Wireless Controller"));
        assert!(is_dualsense("DualSense Edge Wireless Controller"));
        assert!(is_dualsense("Wireless Controller"));
        assert!(!is_dualsense("MacBook Pro Speakers"));
    }

    #[test]
    fn actuators_are_channels_3_and_4() {
        let mut out = [9.0f32; 6];
        write_frame(0.25, -0.5, &mut out);
        assert_eq!(out, [0.0, 0.0, 0.25, -0.5, 0.0, 0.0]);
        let mut st = [9i16; 2];
        write_frame(0.25, -0.5, &mut st);
        assert_eq!(st, [0, 0], "a stereo device never gets haptics as sound");
        let mut q = [0i16; 4];
        write_frame(0.5, -0.5, &mut q);
        assert_eq!((q[0], q[1]), (0, 0));
        assert!(q[2] > 16_000 && q[3] < -16_000, "{q:?}");
    }

    #[test]
    fn waits_for_prefill_then_plays() {
        let (mut tx, mut rx) = ring();
        let mut r = Renderer::new(48_000);
        for _ in 0..PREFILL - 1 {
            tx.push([16_384, -16_384]).unwrap();
        }
        let out = render(&mut r, &mut rx, 10, 4);
        assert!(out.iter().all(|&v| v == 0.0), "silent below the prefill");
        assert_eq!(rx.slots(), PREFILL - 1, "nothing consumed while waiting");
        tx.push([16_384, -16_384]).unwrap();
        let out = render(&mut r, &mut rx, 10, 4);
        // 16 device frames per stream frame: 10 stream frames used.
        assert_eq!(rx.slots(), PREFILL - 10);
        // Past the 2-frame ramp from silence the level is steady.
        for f in out.chunks(4).skip(32) {
            assert_eq!(f, [0.0, 0.0, 0.5, -0.5]);
        }
    }

    #[test]
    fn upsamples_by_linear_interpolation() {
        let (mut tx, mut rx) = ring();
        let mut r = Renderer::new(48_000);
        // A ramp of 1024 per stream frame on the left, its mirror on the right.
        for i in 0..PREFILL as i16 {
            tx.push([i * 256, -i * 256]).unwrap();
        }
        let out = render(&mut r, &mut rx, 40, 4);
        let left: Vec<f32> = out.chunks(4).map(|f| f[2]).collect();
        let step = 256.0 / 32_768.0 / 16.0;
        // Skip the lead-in from silence; then every device sample rises by 1/16 of a stream step.
        for w in left[48..].windows(2) {
            assert!((w[1] - w[0] - step).abs() < 1e-6, "{} -> {}", w[0], w[1]);
        }
        assert!(out.chunks(4).all(|f| f[0] == 0.0 && f[1] == 0.0 && f[3] == -f[2]));
    }

    #[test]
    fn resamples_to_other_device_rates_without_drift() {
        let (mut tx, mut rx) = ring();
        let mut r = Renderer::new(44_100);
        for _ in 0..PREFILL {
            tx.push([8_192, 8_192]).unwrap();
        }
        let mut used = 0;
        // 1 s of device time in odd callbacks, fed in real time: 3000 stream frames consumed.
        let mut out = vec![0.0f32; 441 * 4];
        for _ in 0..100 {
            for _ in 0..30 {
                tx.push([8_192, 8_192]).unwrap();
            }
            let before = rx.slots();
            r.fill(&mut rx, 4, &mut out);
            used += before - rx.slots();
        }
        assert!((2_999..=3_001).contains(&used), "used {used}");
        assert!(out.chunks(4).all(|f| (f[2] - 0.25).abs() < 1e-6 && f[3] == f[2]));
    }

    #[test]
    fn runs_dry_to_silence_and_restarts_on_prefill() {
        let (mut tx, mut rx) = ring();
        let mut r = Renderer::new(48_000);
        for _ in 0..PREFILL {
            tx.push([16_384, 16_384]).unwrap();
        }
        let out = render(&mut r, &mut rx, PREFILL + 10, 4);
        assert_eq!(rx.slots(), 0);
        assert!(out.chunks(4).rev().take(64).all(|f| f[2] == 0.0), "silent once dry");
        // One frame is not enough to restart.
        for _ in 0..30 {
            tx.push([16_384, 16_384]).unwrap();
        }
        let out = render(&mut r, &mut rx, 5, 4);
        assert!(out.iter().all(|&v| v == 0.0));
        assert_eq!(rx.slots(), 30);
        for _ in 0..30 {
            tx.push([16_384, 16_384]).unwrap();
        }
        let out = render(&mut r, &mut rx, 5, 4);
        assert!(out.chunks(4).any(|f| f[2] == 0.5));
    }

    #[test]
    fn a_backlog_is_cut_to_the_prefill() {
        let (mut tx, mut rx) = ring();
        let mut r = Renderer::new(48_000);
        // 300 ms arrive at once after a stall; the newest frames carry a marker.
        for i in 0..MAX_QUEUED + 120 {
            tx.push(if i < MAX_QUEUED + 120 - PREFILL { [0, 0] } else { [16_384, 16_384] }).unwrap();
        }
        let out = render(&mut r, &mut rx, 4, 4);
        assert_eq!(rx.slots(), PREFILL - 4, "only the newest prefill is kept");
        assert!(out.chunks(4).skip(32).all(|f| f[2] == 0.5), "playback continues from the newest frames");
        // At the limit nothing is dropped.
        let (mut tx, mut rx) = ring();
        let mut r = Renderer::new(48_000);
        for _ in 0..MAX_QUEUED {
            tx.push([1, 1]).unwrap();
        }
        render(&mut r, &mut rx, 1, 4);
        assert_eq!(rx.slots(), MAX_QUEUED - 1);
    }

    #[test]
    fn device_callback_does_not_allocate() {
        let (mut tx, mut rx) = ring();
        let mut r = Renderer::new(44_100);
        let mut out = vec![0i16; 512 * 4];
        let mut allocs = 0;
        for _ in 0..30 {
            for _ in 0..35 {
                let _ = tx.push([1_000, -1_000]);
            }
            allocs += crate::alloc_count::counted(|| r.fill(&mut rx, 4, &mut out));
        }
        assert_eq!(allocs, 0);
    }

    /// Polls `cond` for up to 2 s.
    fn eventually(cond: impl Fn() -> bool) -> bool {
        for _ in 0..200 {
            if cond() {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        cond()
    }

    #[test]
    fn the_watcher_keeps_the_device_closed_while_haptics_are_off() {
        let out = HapticsOut::off_with(HapticsControl::default());
        let (st, control) = (out.state.clone(), out.state.control.clone());
        control.set_enabled(false);
        let opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = opens.clone();
        let st2 = st.clone();
        let watcher = thread::spawn(move || {
            watch_with(&st2, |_| {
                n.fetch_add(1, Relaxed);
                Some(())
            })
        });
        thread::sleep(Duration::from_millis(100));
        assert_eq!(opens.load(Relaxed), 0, "disabled: no stream opened");
        assert!(!st.active.load(Relaxed));
        control.set_enabled(true);
        assert!(eventually(|| st.active.load(Relaxed)), "enabling reopens promptly");
        assert_eq!(opens.load(Relaxed), 1);
        control.set_enabled(false);
        assert!(eventually(|| !st.active.load(Relaxed)), "disabling closes the stream");
        st.stop.store(true, Relaxed);
        control.wake();
        watcher.join().unwrap();
        assert_eq!(opens.load(Relaxed), 1);
    }

    #[test]
    fn off_never_takes_frames() {
        let mut h = HapticsOut::off();
        assert!(!h.active());
        assert!(!h.push(&[0; 120]), "the caller falls back to rumble");
    }

    #[test]
    fn takes_frames_only_while_the_device_runs_and_haptics_are_on() {
        let mut h = HapticsOut::off();
        let control = h.state.control.clone();
        h.state.active.store(true, Relaxed);
        assert!(h.push(&[0; 120]));
        assert_eq!(h.state.rx.lock().unwrap().slots(), 30);
        assert!(!h.push(&[0; 118]), "a malformed frame is left to the caller");
        control.set_enabled(false);
        assert!(!h.push(&[0; 120]), "switched off: nothing reaches the pad");
        assert_eq!(h.state.rx.lock().unwrap().slots(), 30);
        control.set_enabled(true);
        h.state.failed.store(true, Relaxed);
        assert!(!h.push(&[0; 120]), "pad unplugged: back to rumble before the watcher notices");
        h.state.failed.store(false, Relaxed);
        h.state.active.store(false, Relaxed);
        assert!(!h.push(&[0; 120]), "device closed");
    }
}
