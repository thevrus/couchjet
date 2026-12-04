//! The device side: picks an output config, owns the cpal stream, and maps the stream's
//! channels and rate onto the device's.
//!
//! Prefers a config that runs at the stream's rate (48 kHz), so no resampling happens; if the
//! device can't, a linear resampler runs in the callback. A device buffer of 240 frames (5 ms)
//! is requested where the device allows it.

use crate::playout::{Packet, Playout, RING_SLOTS};
use crate::{AudioControl, AudioError, AudioFormat, AudioSink, AudioStats, MAX_PACKET, Shared};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, FromSample, Sample, SampleFormat, SizedSample, StreamConfig, SupportedBufferSize};
use rtrb::{Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// Device buffer to ask for, in frames (5 ms at 48 kHz).
const DEVICE_BUFFER_FRAMES: u32 = 240;

/// Calls `build::<T>(args)` for the sample type `T` of `format`; `other => expr` handles a
/// format cpal has no type for.
macro_rules! with_sample_format {
    ($format:expr, $build:ident($($arg:expr),*), $other:pat => $fallback:expr) => {
        match $format {
            SampleFormat::F32 => $build::<f32>($($arg),*),
            SampleFormat::F64 => $build::<f64>($($arg),*),
            SampleFormat::I8 => $build::<i8>($($arg),*),
            SampleFormat::I16 => $build::<i16>($($arg),*),
            SampleFormat::I24 => $build::<cpal::I24>($($arg),*),
            SampleFormat::I32 => $build::<i32>($($arg),*),
            SampleFormat::I64 => $build::<i64>($($arg),*),
            SampleFormat::U8 => $build::<u8>($($arg),*),
            SampleFormat::U16 => $build::<u16>($($arg),*),
            SampleFormat::U32 => $build::<u32>($($arg),*),
            SampleFormat::U64 => $build::<u64>($($arg),*),
            $other => $fallback,
        }
    };
}
pub(crate) use with_sample_format;

/// Asks for a [`DEVICE_BUFFER_FRAMES`] device buffer where the device's range allows it.
pub(crate) fn request_device_buffer(config: &mut StreamConfig, sc: &cpal::SupportedStreamConfig) {
    if let SupportedBufferSize::Range { min, max } = *sc.buffer_size()
        && min <= max
    {
        config.buffer_size = BufferSize::Fixed(DEVICE_BUFFER_FRAMES.clamp(min, max));
    }
}
/// The callback renders in chunks of at most this many device frames.
const CHUNK_FRAMES: usize = 1024;

/// Plays to the system's default output device.
pub struct CpalSink {
    device: cpal::Device,
    shared: Arc<Shared>,
    tx: Option<Producer<Packet>>,
    stream: Option<cpal::Stream>,
}

// cpal 0.18 streams are Send on every platform (UPGRADING.md: "Streams are Send+Sync
// everywhere"); a regression must break the build, not the session thread.
const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<CpalSink>();
};

impl CpalSink {
    /// Fails only when the system has no default output device.
    pub fn new() -> Result<Self, AudioError> {
        Self::with_shared(Arc::new(Shared::new()))
    }

    /// Reports into `shared`, so control handles taken from another sink keep working.
    pub(crate) fn with_shared(shared: Arc<Shared>) -> Result<Self, AudioError> {
        let device = cpal::default_host().default_output_device().ok_or(AudioError::NoDevice)?;
        Ok(CpalSink { device, shared, tx: None, stream: None })
    }
}

impl AudioSink for CpalSink {
    fn configure(&mut self, header: &[u8]) -> Result<AudioFormat, AudioError> {
        let f = AudioFormat::parse(header)?;
        self.stream = None;
        self.tx = None;
        let (tx, rx) = RingBuffer::new(RING_SLOTS);
        let playout = Playout::new(rx, &f, self.shared.clone())?;
        let (config, format) = choose_config(&self.device, f.rate)?;
        if config.channels == 0 {
            return Err(AudioError::Device("output has 0 channels".into()));
        }
        let (d, sh) = (&self.device, &self.shared);
        let stream = with_sample_format!(format, build(d, config, playout, f.rate, sh),
            other => return Err(AudioError::Device(format!("sample format {other}"))))?;
        stream.play().map_err(|e| AudioError::Device(e.to_string()))?;
        self.stream = Some(stream);
        self.tx = Some(tx);
        Ok(f)
    }

    fn push(&mut self, frame_index: u16, opus: &[u8]) {
        push_packet(self.tx.as_mut(), &self.shared, frame_index, opus);
    }

    fn control(&self) -> AudioControl {
        AudioControl(self.shared.clone())
    }

    fn stats(&self) -> AudioStats {
        self.shared.snapshot()
    }
}

/// [`AudioSink::push`] for the device sinks: copies the packet into the ring, or counts it as
/// dropped (not configured, empty or oversized, ring full).
pub(crate) fn push_packet(tx: Option<&mut Producer<Packet>>, shared: &Shared, frame_index: u16, opus: &[u8]) {
    let Some(tx) = tx else {
        shared.push_dropped.fetch_add(1, Relaxed);
        return;
    };
    if opus.is_empty() || opus.len() > MAX_PACKET {
        shared.push_dropped.fetch_add(1, Relaxed);
        return;
    }
    let mut p = Packet { index: frame_index, len: opus.len() as u16, data: [0; MAX_PACKET] };
    p.data[..opus.len()].copy_from_slice(opus);
    let c = if tx.push(p).is_ok() { &shared.frames_in } else { &shared.push_dropped };
    c.fetch_add(1, Relaxed);
}

/// Best output config: runs at `rate`, then f32, then exactly 2 channels. Falls back to the
/// device default (resampled in the callback).
fn choose_config(device: &cpal::Device, rate: u32) -> Result<(StreamConfig, SampleFormat), AudioError> {
    let dev = |e: cpal::Error| AudioError::Device(e.to_string());
    let supported = device
        .supported_output_configs()
        .map_err(dev)?
        .filter(|r| r.contains_rate(rate))
        .max_by_key(|r| ((r.sample_format() == SampleFormat::F32) as u8, (r.channels() == 2) as u8, r.channels() >= 2))
        .map(|r| r.with_sample_rate(rate));
    let sc = match supported {
        Some(sc) => sc,
        None => device.default_output_config().map_err(dev)?,
    };
    let mut config = sc.config();
    request_device_buffer(&mut config, &sc);
    Ok((config, sc.sample_format()))
}

fn build<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut playout: Playout,
    src_rate: u32,
    shared: &Arc<Shared>,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample + FromSample<f32>,
{
    let mut mixer = Mixer::new(playout.channels, config.channels as usize, src_rate, config.sample_rate);
    let errs = shared.clone();
    let delay = shared.clone();
    device
        .build_output_stream(
            config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                // `playback` is the callback time plus the device's buffer and reported output
                // latency (CoreAudio, AVAudioSession and AAudio alike).
                let ts = info.timestamp();
                let ms = ts.playback.duration_since(ts.callback).as_secs_f32() * 1000.0;
                delay.device_ms.store(ms.to_bits(), Relaxed);
                mixer.fill(&mut playout, data)
            },
            move |_e: cpal::Error| {
                errs.device_errors.fetch_add(1, Relaxed);
            },
            None,
        )
        .map_err(|e| AudioError::Device(e.to_string()))
}

/// Stream frames to device frames: channel mapping, and linear resampling when the rates differ.
pub(crate) struct Mixer {
    sc: usize,
    dc: usize,
    /// Source frames per device frame.
    ratio: f64,
    same_rate: bool,
    /// Position of the next device frame, in source frames from `carry[0]`.
    frac: f64,
    /// The last 1–2 source frames from the previous chunk (resampling only).
    carry: [f32; 4],
    carry_len: usize,
    src: Box<[f32]>,
}

impl Mixer {
    pub fn new(sc: usize, dc: usize, src_rate: u32, dst_rate: u32) -> Self {
        let ratio = src_rate as f64 / dst_rate as f64;
        let max_src = (CHUNK_FRAMES as f64 * ratio).ceil() as usize + 4;
        Mixer {
            sc,
            dc,
            ratio,
            same_rate: src_rate == dst_rate,
            frac: 0.0,
            carry: [0.0; 4],
            carry_len: 1,
            src: vec![0.0; max_src * sc].into_boxed_slice(),
        }
    }

    pub fn fill<T: Sample + FromSample<f32>>(&mut self, play: &mut Playout, data: &mut [T]) {
        let (sc, dc) = (self.sc, self.dc);
        // One begin per device callback: no packets arrive between its chunks.
        let frames = data.len() / dc;
        let total = if self.same_rate { frames } else { (frames as f64 * self.ratio).ceil() as usize + 2 };
        play.begin(total * sc);
        for chunk in data.chunks_mut(CHUNK_FRAMES * dc) {
            let n = chunk.len() / dc;
            if n == 0 {
                continue;
            }
            if self.same_rate {
                play.render_chunk(&mut self.src[..n * sc]);
                for (i, out) in chunk.chunks_exact_mut(dc).enumerate() {
                    write_frame(&self.src[i * sc..(i + 1) * sc], out);
                }
                continue;
            }
            // Source buffer B = carry frames, then new frames. Device frame i sits at
            // p_i = frac + i * ratio in B and interpolates B[floor(p_i)] and B[floor(p_i) + 1].
            let p_last = self.frac + (n - 1) as f64 * self.ratio;
            let p_end = self.frac + n as f64 * self.ratio;
            let total = (p_last.floor() as usize + 2).max(p_end.floor() as usize + 1);
            let c = self.carry_len;
            self.src[..c * sc].copy_from_slice(&self.carry[..c * sc]);
            play.render_chunk(&mut self.src[c * sc..total * sc]);
            let mut frame = [0.0f32; 2];
            for (i, out) in chunk.chunks_exact_mut(dc).enumerate() {
                let p = self.frac + i as f64 * self.ratio;
                let i0 = p.floor() as usize;
                let t = (p - i0 as f64) as f32;
                for (ch, v) in frame[..sc].iter_mut().enumerate() {
                    let a = self.src[i0 * sc + ch];
                    let b = self.src[(i0 + 1) * sc + ch];
                    *v = a + (b - a) * t;
                }
                write_frame(&frame[..sc], out);
            }
            let base = p_end.floor() as usize;
            self.carry_len = total - base;
            self.carry[..self.carry_len * sc].copy_from_slice(&self.src[base * sc..total * sc]);
            self.frac = p_end - base as f64;
        }
    }
}

/// One stream frame (1 or 2 channels) to one device frame (any channel count).
fn write_frame<T: Sample + FromSample<f32>>(src: &[f32], out: &mut [T]) {
    let (l, r) = if src.len() == 2 { (src[0], src[1]) } else { (src[0], src[0]) };
    match out {
        [m] => *m = T::from_sample((l + r) * 0.5),
        [a, b, rest @ ..] => {
            *a = T::from_sample(l);
            *b = T::from_sample(r);
            rest.iter_mut().for_each(|x| *x = T::from_sample(0.0));
        }
        [] => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playout::tests::{FRAME, packet, tone};
    use crate::tests::PS5_HEADER;

    fn setup() -> (Producer<Packet>, Playout, Arc<Shared>) {
        let (tx, rx) = RingBuffer::new(RING_SLOTS);
        let shared = Arc::new(Shared::new());
        let f = AudioFormat::parse(&PS5_HEADER).unwrap();
        (tx, Playout::new(rx, &f, shared.clone()).unwrap(), shared)
    }

    #[test]
    fn maps_channels() {
        let mut out = [0.0f32; 6];
        write_frame(&[0.2, 0.4], &mut out);
        assert_eq!(out, [0.2, 0.4, 0.0, 0.0, 0.0, 0.0]);
        let mut mono = [0.0f32; 1];
        write_frame(&[0.2, 0.4], &mut mono);
        assert!((mono[0] - 0.3).abs() < 1e-6);
        let mut st = [0i16; 2];
        write_frame(&[0.5], &mut st);
        assert_eq!(st[0], st[1]);
        assert!(st[0] > 16_000);
    }

    /// Pushes packets the way the network delivers them: up to `stream_samples` of stream time
    /// plus two frames ahead.
    fn feed(tx: &mut Producer<Packet>, pk: &[Vec<u8>], sent: &mut usize, stream_samples: f64) {
        let upto = ((stream_samples / FRAME as f64).ceil() as usize + 2).min(pk.len());
        while *sent < upto {
            tx.push(packet(*sent as u16, &pk[*sent])).unwrap();
            *sent += 1;
        }
    }

    #[test]
    fn same_rate_passes_through_in_odd_chunks() {
        let (mut tx, mut play, sh) = setup();
        let pk = tone(40);
        let mut m = Mixer::new(2, 2, 48_000, 48_000);
        // Odd callback sizes, including longer than one chunk and longer than the target.
        let (mut sent, mut played) = (0, 0usize);
        for frames in [97usize, 1500, 333, 2000, 512, 512, 1024] {
            feed(&mut tx, &pk, &mut sent, (played + frames) as f64);
            let mut out = vec![0.0f32; frames * 2];
            m.fill(&mut play, &mut out);
            played += frames;
        }
        let s = sh.snapshot();
        assert_eq!((s.underruns, s.overflow_dropped, s.plc_frames), (0, 0, 0));
        assert_eq!(s.frames_played as usize, played.div_ceil(FRAME));
    }

    /// 48 kHz stream to a 44.1 kHz device: consumption matches the rate ratio, and a tone
    /// stays continuous across callback boundaries.
    #[test]
    fn resamples_without_drift_or_seams() {
        let (mut tx, mut play, sh) = setup();
        let pk = tone(110);
        let mut m = Mixer::new(2, 2, 48_000, 44_100);
        let mut all = Vec::new();
        let mut sent = 0;
        for k in 1..=100 {
            feed(&mut tx, &pk, &mut sent, k as f64 * 441.0 * 48_000.0 / 44_100.0);
            let mut out = vec![0.0f32; 441 * 2];
            m.fill(&mut play, &mut out);
            all.extend_from_slice(&out);
        }
        let s = sh.snapshot();
        assert_eq!((s.underruns, s.overflow_dropped), (0, 0));
        // 1 s of device audio consumes 1 s of stream: 100 frames, +1 for the frame in progress.
        let played = s.frames_played as i64;
        assert!((100..=101).contains(&played), "played {played}");
        // A 440 Hz tone at 44.1 kHz moves at most ~0.04 per sample (amplitude 0.5); a seam would jump.
        let left: Vec<f32> = all.iter().step_by(2).copied().collect();
        let max_step = left.windows(2).skip(4410).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(max_step < 0.06, "max step {max_step}");
    }

    /// Packets arrive in real time (packet k is complete at (k + 1) * 480 samples) while the
    /// device pulls long callbacks. Prefill and trim must see the whole callback, not one chunk.
    #[test]
    fn long_device_callbacks_with_real_time_arrival() {
        for callback in [240usize, 512, 1024, 2048, 4096] {
            let (mut tx, mut play, sh) = setup();
            let pk = tone(400);
            let mut m = Mixer::new(2, 2, 48_000, 48_000);
            let mut out = vec![0.0f32; callback * 2];
            let mut sent = 0;
            let mut warm = None;
            let calls = 150_000 / callback;
            for k in 0..calls {
                if k == calls / 4 {
                    warm = Some(sh.snapshot());
                }
                let now = k * callback;
                while sent < pk.len() && (sent + 1) * FRAME <= now {
                    tx.push(packet(sent as u16, &pk[sent])).unwrap();
                    sent += 1;
                }
                m.fill(&mut play, &mut out);
            }
            let s = sh.snapshot();
            let w = warm.unwrap();
            assert!(s.underruns <= 1, "callback {callback}: {s}");
            // A startup burst may be trimmed once; steady state drops and underruns nothing.
            assert_eq!(s.overflow_dropped, w.overflow_dropped, "callback {callback}: {s}");
            assert_eq!(s.underruns, w.underruns, "callback {callback}: {s}");
            assert!(s.buffered_ms <= 2.0 * callback as f32 / 48.0 + 40.0, "callback {callback}: {s}");
            assert!(s.frames_played as usize + 12 >= sent, "callback {callback} fell behind: {s}");
        }
    }

    /// A device that pulls uneven amounts (an Android phone on AAudio's power-saving path asked
    /// for 1 to 3075 frames per callback): a small callback must not trim away the queue the
    /// next large one needs.
    #[test]
    fn uneven_device_callbacks_with_real_time_arrival() {
        const SIZES: [usize; 10] = [6, 3075, 289, 1500, 1, 2235, 512, 3075, 6, 1301];
        let (mut tx, mut play, sh) = setup();
        let pk = tone(1000);
        let mut m = Mixer::new(2, 2, 48_000, 48_000);
        let (mut sent, mut now) = (0, 0usize);
        let mut warm = None;
        for (k, &frames) in SIZES.iter().cycle().take(400).enumerate() {
            if k == 100 {
                warm = Some(sh.snapshot());
            }
            while sent < pk.len() && (sent + 1) * FRAME <= now {
                tx.push(packet(sent as u16, &pk[sent])).unwrap();
                sent += 1;
            }
            let mut out = vec![0.0f32; frames * 2];
            m.fill(&mut play, &mut out);
            now += frames;
        }
        let (s, w) = (sh.snapshot(), warm.unwrap());
        assert_eq!(s.underruns, w.underruns, "{s}");
        assert_eq!(s.overflow_dropped, w.overflow_dropped, "{s}");
        // Enough to cover the largest callback (64 ms), not much more.
        assert!(s.buffered_ms <= 64.0 + 40.0 + 20.0, "{s}");
    }

    #[test]
    fn mono_stream_to_stereo_device() {
        let (tx, rx) = RingBuffer::new(RING_SLOTS);
        let mut tx = tx;
        let shared = Arc::new(Shared::new());
        let mut h = PS5_HEADER;
        h[0] = 1;
        let f = AudioFormat::parse(&h).unwrap();
        let mut play = Playout::new(rx, &f, shared.clone()).unwrap();
        let mut enc = opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::LowDelay).unwrap();
        let mut buf = [0u8; MAX_PACKET];
        for k in 0..4u16 {
            let pcm: Vec<f32> = (0..FRAME).map(|i| 0.5 * ((k as usize * FRAME + i) as f32 * 0.0576).sin()).collect();
            let n = enc.encode_float(&pcm, &mut buf).unwrap();
            tx.push(packet(k, &buf[..n])).unwrap();
        }
        let mut m = Mixer::new(1, 2, 48_000, 48_000);
        let mut out = vec![0.0f32; FRAME * 2 * 2];
        m.fill(&mut play, &mut out);
        assert!(out.chunks(2).all(|f| f[0] == f[1]), "mono is duplicated to both channels");
        assert!(out.iter().any(|&x| x.abs() > 0.05));
        assert_eq!(shared.snapshot().frames_played, 2);
    }

    #[test]
    fn device_callback_does_not_allocate() {
        let (mut tx, mut play, sh) = setup();
        let pk = tone(40);
        let mut m = Mixer::new(2, 2, 48_000, 44_100);
        let mut out = vec![0i16; 512 * 2];
        let mut sent = 0;
        let mut allocs = 0;
        for k in 1..=30 {
            feed(&mut tx, &pk, &mut sent, k as f64 * 512.0 * 48_000.0 / 44_100.0);
            allocs += crate::alloc_count::counted(|| m.fill(&mut play, &mut out));
        }
        assert!(sh.snapshot().frames_played > 25);
        assert_eq!(allocs, 0);
    }
}
