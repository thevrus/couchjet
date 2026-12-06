//! Game audio playback: the console's Opus stream to the speakers, with as little delay as stays
//! glitch-free.
//!
//! Threads:
//! - The session's receive thread calls [`AudioSink::push`] for each Opus frame. `push` copies the
//!   packet into a fixed-slot wait-free SPSC ring (`rtrb`): no allocation, no decode, no lock.
//! - The output device's callback (cpal) drains the ring into a packet-level jitter buffer
//!   ([`playout::Playout`]), decodes inline, conceals gaps with Opus PLC, corrects for clock
//!   drift ([`drift`]), applies gain, and writes the device buffer.
//!
//! Latency: adaptive prefill of 2–4 frames (20–40 ms at 10 ms frames), starting at 2. Every
//! underrun raises it by one frame; 10 s without one lowers it by one. Queued audio follows the
//! target down: when the least audio left after any callback over 2 s is a whole frame more
//! than a fresh prefill would leave, one frame is crossfaded into the next (`trimmed`). So a
//! network stall or a lowered target leaves under one frame of extra delay. A burst more than
//! the target plus 2 frames is still cut at once, oldest first (`overflow_dropped`).
//! Within a frame, the same low point steers playback speed (below).
//!
//! Clock drift: the console's and the DAC's clocks differ by tens of ppm. Playback runs up to
//! ±500 ppm fast or slow (slow PI control, 20 s time constant) to hold the queue's low point
//! where a fresh prefill leaves it, through a 32-tap windowed-sinc interpolator that adds a
//! fixed 0.33 ms. An underrun or resync drops its proportional push. After an underrun or a
//! relaxed target it only refills, never drains, until the target has held for 10 s: that
//! surplus absorbs the next stall.
//! In simulation (5 ms callbacks), at 50 ppm either way for an hour with no loss: no underruns,
//! no trims, delay within about 1 ms of the no-drift figure. With 2 ms jitter and 1–5 % loss
//! the step swings to both ±500 ppm limits and delay is 2–5 ms higher than with drift control
//! off; under a stall every ~2 s, underruns match running without it.
//!
//! Known limits:
//! - Drift beyond ±500 ppm still ends in trims (fast console) or underruns (slow).
//! - An underrun cuts to silence mid-buffer instead of fading (a possible click).
//! - The zero-allocation tests see Rust allocations only. libopus's decoder works on the stack
//!   in its default build, but C `malloc` isn't intercepted by the tests.
//! - If the output device disappears, the stream's errors are counted (`device_errors`) but
//!   the stream isn't rebuilt until the next `configure`.

mod aaudio;
mod drift;
pub mod haptics;
mod output;
mod playout;

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};

#[cfg(target_os = "android")]
pub use aaudio::AAudioSink;
pub use haptics::HapticsOut;
pub use output::CpalSink;

/// Size of the audio header in bytes.
pub const AUDIO_HEADER_SIZE: usize = 14;
/// Largest Opus packet for one frame (RFC 6716 §3.4: 1275 bytes) plus slack.
pub const MAX_PACKET: usize = 1276;
/// Opus decodes at these rates only.
const OPUS_RATES: [u32; 5] = [8_000, 12_000, 16_000, 24_000, 48_000];
/// Longest Opus frame: 120 ms at 48 kHz.
const MAX_FRAME_SIZE: u32 = 5760;

/// The stream's audio format, from the STREAMINFO audio header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    pub channels: u8,
    pub bits: u8,
    pub rate: u32,
    /// Samples per channel per Opus frame.
    pub frame_size: u32,
}

impl AudioFormat {
    /// Parses the 14-byte header in wire order:
    /// channels u8, bits u8, rate BE u32, frame_size BE u32, unknown BE u32.
    pub fn parse(header: &[u8]) -> Result<Self, AudioError> {
        let h: &[u8; AUDIO_HEADER_SIZE] = header.try_into().map_err(|_| AudioError::BadHeader)?;
        let be = |i: usize| u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
        let f = AudioFormat { channels: h[0], bits: h[1], rate: be(2), frame_size: be(6) };
        if !(1..=2).contains(&f.channels) {
            return Err(AudioError::Unsupported("channels"));
        }
        if !OPUS_RATES.contains(&f.rate) {
            return Err(AudioError::Unsupported("sample rate"));
        }
        if f.frame_size == 0 || f.frame_size * 48_000 / f.rate > MAX_FRAME_SIZE {
            return Err(AudioError::Unsupported("frame size"));
        }
        Ok(f)
    }

    pub fn frame_ms(&self) -> f32 {
        self.frame_size as f32 * 1000.0 / self.rate as f32
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioError {
    BadHeader,
    Unsupported(&'static str),
    NoDevice,
    Opus(String),
    Device(String),
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioError::BadHeader => write!(f, "audio header is not {AUDIO_HEADER_SIZE} bytes"),
            AudioError::Unsupported(what) => write!(f, "unsupported audio {what}"),
            AudioError::NoDevice => write!(f, "no audio output device"),
            AudioError::Opus(e) => write!(f, "opus: {e}"),
            AudioError::Device(e) => write!(f, "audio device: {e}"),
        }
    }
}

impl std::error::Error for AudioError {}

/// Counters since the sink was created. Totals only grow; `buffered_ms`, `target_ms` and
/// `device_ms` are current values.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioStats {
    /// Frames handed to `push`.
    pub frames_in: u64,
    /// Frames decoded from real packets.
    pub frames_decoded: u64,
    /// Frames sent to the device (decoded + concealed).
    pub frames_played: u64,
    /// Missing frames concealed with Opus PLC.
    pub plc_frames: u64,
    /// Frames that arrived after their playout time.
    pub late_dropped: u64,
    /// Frames dropped oldest-first because too much was queued.
    pub overflow_dropped: u64,
    /// Frames removed with a crossfade to cut standing delay (one per trim).
    pub trimmed: u64,
    /// Frames dropped at `push`: ring full (the device stopped pulling) or packet too large.
    pub push_dropped: u64,
    pub decode_errors: u64,
    /// Times the buffer ran dry while playing; each restarts prefill.
    pub underruns: u64,
    /// Errors reported by the device stream (xruns, device lost).
    pub device_errors: u64,
    /// Audio queued ahead of the speaker, excluding the device's own buffer (that is `device_ms`).
    pub buffered_ms: f32,
    /// Current adaptive prefill target.
    pub target_ms: f32,
    /// What the output device adds after the callback, as the OS reports it: its buffer, plus its
    /// own output latency (Bluetooth included where the OS knows it). 0 until the first callback.
    /// On Android: AAudio's presentation time of the next frame written, minus now.
    pub device_ms: f32,
    /// Android only (else 0): audio written to the AAudio stream that the OS mixer hasn't taken
    /// yet. The app's share of `device_ms`; the rest is the platform's (mixer, encoder, HDMI).
    pub device_queued_ms: f32,
    /// Android only (else 0): the AAudio buffer size the stream is filled to.
    pub device_buffer_ms: f32,
    /// Android only: underruns the OS reports for the stream (`AAudioStream_getXRunCount`).
    pub device_xruns: u64,
    /// Android only: whether AAudio granted the low-latency (FAST) path. `None` elsewhere.
    pub device_fast: Option<bool>,
}

impl fmt::Display for AudioStats {
    /// One log line, e.g.
    /// `audio in=1200 pdrop=0 dec=1200 play=1203 plc=3 late=0 over=0 trim=0 under=1 buf=21ms target=30ms out=7ms`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "audio in={} pdrop={} dec={} play={} plc={} late={} over={} trim={} under={} buf={:.0}ms target={:.0}ms out={:.0}ms",
            self.frames_in,
            self.push_dropped,
            self.frames_decoded,
            self.frames_played,
            self.plc_frames,
            self.late_dropped,
            self.overflow_dropped,
            self.trimmed,
            self.underruns,
            self.buffered_ms,
            self.target_ms,
            self.device_ms
        )?;
        // Android (AAudio sink) only: `q` is the app's share of `out`, `os` the platform's.
        if let Some(fast) = self.device_fast {
            write!(
                f,
                " q={:.0}ms os={:.0}ms dbuf={:.0}ms fast={} xrun={}",
                self.device_queued_ms,
                (self.device_ms - self.device_queued_ms).max(0.0),
                self.device_buffer_ms,
                if fast { "yes" } else { "no" },
                self.device_xruns
            )?;
        }
        if self.decode_errors + self.device_errors > 0 {
            write!(f, " err={} dev_err={}", self.decode_errors, self.device_errors)?;
        }
        Ok(())
    }
}

/// Mute and volume, settable from any thread.
#[derive(Debug, Clone)]
pub struct AudioControl(Arc<Shared>);

impl AudioControl {
    pub fn set_muted(&self, muted: bool) {
        self.0.muted.store(muted, Relaxed);
    }
    /// Linear gain, clamped to 0.0..=1.0.
    pub fn set_volume(&self, gain: f32) {
        let g = if gain.is_nan() { 0.0 } else { gain.clamp(0.0, 1.0) };
        self.0.gain_bits.store(g.to_bits(), Relaxed);
    }
    pub fn muted(&self) -> bool {
        self.0.muted.load(Relaxed)
    }
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.0.gain_bits.load(Relaxed))
    }
    /// DualSense haptics on the pad's actuators ([`HapticsOut`]); on by default. Off sends
    /// the haptics stream back to the rumble fallback.
    pub fn set_haptics_enabled(&self, on: bool) {
        self.0.haptics_on.store(on, Relaxed);
        self.0.wake_haptics();
    }
    pub fn haptics_enabled(&self) -> bool {
        self.0.haptics_on.load(Relaxed)
    }
    /// Strength of the haptics on the pad's actuators, clamped to 0.0..=1.0 (NaN is full
    /// strength); 1.0 by default. Takes effect within one device buffer.
    pub fn set_haptics_gain(&self, gain: f32) {
        let g = if gain.is_nan() { 1.0 } else { gain.clamp(0.0, 1.0) };
        self.0.haptics_gain_bits.store(g.to_bits(), Relaxed);
    }
    pub fn haptics_gain(&self) -> f32 {
        f32::from_bits(self.0.haptics_gain_bits.load(Relaxed))
    }
}

/// Where game audio goes. Owned by the session's receive thread.
pub trait AudioSink: Send {
    /// (Re)configures for a stream from its 14-byte STREAMINFO audio header. Rebuilds the
    /// decoder and the device stream; may be called again on a restream.
    fn configure(&mut self, header: &[u8]) -> Result<AudioFormat, AudioError>;
    /// One Opus frame as `AudioReceiver` delivers it (audio, not haptics). Never blocks,
    /// allocates or decodes. Dropped (and counted) before `configure`.
    fn push(&mut self, frame_index: u16, opus: &[u8]);
    /// Mute and volume handle for any thread.
    fn control(&self) -> AudioControl;
    fn stats(&self) -> AudioStats;
}

/// The device sink if there is an output device, otherwise a [`NullAudioSink`].
/// On Android the sink is [`AAudioSink`] (low latency, USAGE_GAME, burst-sized buffer); it
/// hands over to cpal only if its stream fails to open.
pub fn open_default() -> Box<dyn AudioSink> {
    #[cfg(target_os = "android")]
    {
        Box::new(AAudioSink::new())
    }
    #[cfg(not(target_os = "android"))]
    match CpalSink::new() {
        Ok(s) => Box::new(s),
        Err(_) => Box::new(NullAudioSink::new()),
    }
}

/// Plays nothing: validates the header and counts frames. For headless runs and no-device machines.
#[derive(Debug)]
pub struct NullAudioSink {
    shared: Arc<Shared>,
    configured: bool,
}

impl NullAudioSink {
    pub fn new() -> Self {
        Self { shared: Arc::new(Shared::new()), configured: false }
    }
}

impl Default for NullAudioSink {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioSink for NullAudioSink {
    fn configure(&mut self, header: &[u8]) -> Result<AudioFormat, AudioError> {
        let f = AudioFormat::parse(header)?;
        self.configured = true;
        Ok(f)
    }
    fn push(&mut self, _frame_index: u16, _opus: &[u8]) {
        let c = if self.configured { &self.shared.frames_in } else { &self.shared.push_dropped };
        c.fetch_add(1, Relaxed);
    }
    fn control(&self) -> AudioControl {
        AudioControl(self.shared.clone())
    }
    fn stats(&self) -> AudioStats {
        self.shared.snapshot()
    }
}

/// State shared by the sink, its control handles and the audio callback.
#[derive(Debug)]
pub(crate) struct Shared {
    pub muted: AtomicBool,
    pub gain_bits: AtomicU32,
    pub haptics_on: AtomicBool,
    /// Haptics strength as f32 bits, 0.0..=1.0; applied by the haptics device callback.
    pub haptics_gain_bits: AtomicU32,
    /// The haptics watcher thread, parked while there is nothing to poll for.
    pub haptics_watcher: std::sync::Mutex<Option<std::thread::Thread>>,
    pub frames_in: AtomicU64,
    pub frames_decoded: AtomicU64,
    pub frames_played: AtomicU64,
    pub plc_frames: AtomicU64,
    pub late_dropped: AtomicU64,
    pub overflow_dropped: AtomicU64,
    pub trimmed: AtomicU64,
    pub push_dropped: AtomicU64,
    pub decode_errors: AtomicU64,
    pub underruns: AtomicU64,
    pub device_errors: AtomicU64,
    /// f32 bits.
    pub buffered_ms: AtomicU32,
    /// f32 bits.
    pub target_ms: AtomicU32,
    /// f32 bits.
    pub device_ms: AtomicU32,
    /// f32 bits.
    pub device_queued_ms: AtomicU32,
    /// f32 bits.
    pub device_buffer_ms: AtomicU32,
    pub device_xruns: AtomicU64,
    /// 0 unknown (not the AAudio sink), 1 FAST denied, 2 FAST granted.
    pub device_fast: AtomicU8,
}

impl Shared {
    pub fn new() -> Self {
        Shared {
            muted: AtomicBool::new(false),
            gain_bits: AtomicU32::new(1.0f32.to_bits()),
            haptics_on: AtomicBool::new(true),
            haptics_gain_bits: AtomicU32::new(1.0f32.to_bits()),
            haptics_watcher: std::sync::Mutex::new(None),
            frames_in: AtomicU64::new(0),
            frames_decoded: AtomicU64::new(0),
            frames_played: AtomicU64::new(0),
            plc_frames: AtomicU64::new(0),
            late_dropped: AtomicU64::new(0),
            overflow_dropped: AtomicU64::new(0),
            trimmed: AtomicU64::new(0),
            push_dropped: AtomicU64::new(0),
            decode_errors: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            device_errors: AtomicU64::new(0),
            buffered_ms: AtomicU32::new(0),
            target_ms: AtomicU32::new(0),
            device_ms: AtomicU32::new(0),
            device_queued_ms: AtomicU32::new(0),
            device_buffer_ms: AtomicU32::new(0),
            device_xruns: AtomicU64::new(0),
            device_fast: AtomicU8::new(0),
        }
    }

    /// Wakes the haptics watcher to look at the switch and the stream again.
    pub fn wake_haptics(&self) {
        if let Ok(w) = self.haptics_watcher.lock()
            && let Some(t) = w.as_ref()
        {
            t.unpark();
        }
    }

    /// Gain to apply now: 0 when muted.
    pub fn gain(&self) -> f32 {
        if self.muted.load(Relaxed) { 0.0 } else { f32::from_bits(self.gain_bits.load(Relaxed)) }
    }

    pub fn snapshot(&self) -> AudioStats {
        AudioStats {
            frames_in: self.frames_in.load(Relaxed),
            frames_decoded: self.frames_decoded.load(Relaxed),
            frames_played: self.frames_played.load(Relaxed),
            plc_frames: self.plc_frames.load(Relaxed),
            late_dropped: self.late_dropped.load(Relaxed),
            overflow_dropped: self.overflow_dropped.load(Relaxed),
            trimmed: self.trimmed.load(Relaxed),
            push_dropped: self.push_dropped.load(Relaxed),
            decode_errors: self.decode_errors.load(Relaxed),
            underruns: self.underruns.load(Relaxed),
            device_errors: self.device_errors.load(Relaxed),
            buffered_ms: f32::from_bits(self.buffered_ms.load(Relaxed)),
            target_ms: f32::from_bits(self.target_ms.load(Relaxed)),
            device_ms: f32::from_bits(self.device_ms.load(Relaxed)),
            device_queued_ms: f32::from_bits(self.device_queued_ms.load(Relaxed)),
            device_buffer_ms: f32::from_bits(self.device_buffer_ms.load(Relaxed)),
            device_xruns: self.device_xruns.load(Relaxed),
            device_fast: match self.device_fast.load(Relaxed) {
                0 => None,
                v => Some(v == 2),
            },
        }
    }
}

/// Counting allocator for the zero-allocation tests (this crate's unit-test binary only).
#[cfg(test)]
pub(crate) mod alloc_count {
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

    /// Allocations made on this thread while `f` runs.
    pub fn counted(f: impl FnOnce()) -> u64 {
        COUNT.with(|c| c.set(0));
        ON.with(|o| o.set(true));
        f();
        ON.with(|o| o.set(false));
        COUNT.with(|c| c.get())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PS5 game audio: stereo, 16-bit, 48 kHz, 480-sample (10 ms) frames.
    pub(crate) const PS5_HEADER: [u8; 14] = [2, 16, 0, 0, 0xbb, 0x80, 0, 0, 0x01, 0xe0, 0, 0, 0, 0];

    #[test]
    fn parses_header_layout() {
        let f = AudioFormat::parse(&PS5_HEADER).unwrap();
        assert_eq!(f, AudioFormat { channels: 2, bits: 16, rate: 48_000, frame_size: 480 });
        assert_eq!(f.frame_ms(), 10.0);
    }

    #[test]
    fn rejects_bad_headers() {
        assert_eq!(AudioFormat::parse(&PS5_HEADER[..13]), Err(AudioError::BadHeader));
        let mut h = PS5_HEADER;
        h[0] = 6;
        assert_eq!(AudioFormat::parse(&h), Err(AudioError::Unsupported("channels")));
        let mut h = PS5_HEADER;
        h[4] = 0xac;
        h[5] = 0x44; // 44100
        assert_eq!(AudioFormat::parse(&h), Err(AudioError::Unsupported("sample rate")));
        let mut h = PS5_HEADER;
        h[8] = 0x40; // 0x4001e0 samples
        assert_eq!(AudioFormat::parse(&h), Err(AudioError::Unsupported("frame size")));
    }

    #[test]
    fn control_clamps_and_mutes() {
        let s = NullAudioSink::new();
        let c = s.control();
        c.set_volume(1.7);
        assert_eq!(c.volume(), 1.0);
        c.set_volume(f32::NAN);
        assert_eq!(c.volume(), 0.0);
        c.set_volume(0.5);
        assert_eq!(s.shared.gain(), 0.5);
        c.set_muted(true);
        assert_eq!(s.shared.gain(), 0.0);
    }

    #[test]
    fn haptics_gain_defaults_to_full_and_clamps() {
        let c = NullAudioSink::new().control();
        assert_eq!(c.haptics_gain(), 1.0);
        c.set_haptics_gain(0.4);
        assert_eq!(c.haptics_gain(), 0.4);
        c.set_haptics_gain(-3.0);
        assert_eq!(c.haptics_gain(), 0.0);
        c.set_haptics_gain(2.5);
        assert_eq!(c.haptics_gain(), 1.0);
        c.set_haptics_gain(0.4);
        c.set_haptics_gain(f32::NAN);
        assert_eq!(c.haptics_gain(), 1.0);
    }

    #[test]
    fn null_sink_counts() {
        let mut s = NullAudioSink::new();
        s.push(0, &[1]);
        s.configure(&PS5_HEADER).unwrap();
        s.push(1, &[1]);
        let st = s.stats();
        assert_eq!((st.frames_in, st.push_dropped), (1, 1));
        assert!(st.to_string().starts_with("audio in=1 pdrop=1 dec=0 play=0"));
    }

    #[test]
    fn stats_line_splits_app_and_platform_latency_on_aaudio_only() {
        let s = AudioStats { device_ms: 347.0, ..Default::default() };
        assert!(s.to_string().ends_with("out=347ms"), "desktop/Apple line unchanged: {s}");
        let s = AudioStats {
            device_ms: 300.0,
            device_queued_ms: 40.0,
            device_buffer_ms: 40.0,
            device_xruns: 2,
            device_fast: Some(false),
            ..Default::default()
        };
        assert!(s.to_string().ends_with("out=300ms q=40ms os=260ms dbuf=40ms fast=no xrun=2"), "{s}");
    }

    #[test]
    fn sinks_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<CpalSink>();
        assert_send::<NullAudioSink>();
        assert_send::<AudioControl>();
    }
}
