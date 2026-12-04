//! Android output straight on AAudio (through the `ndk` crate), used instead of cpal there.
//!
//! cpal's AAudio backend asks for `PERFORMANCE_MODE_LOW_LATENCY` but sets no usage, and never
//! lowers the stream's buffer size below its capacity unless the app picks a fixed callback size
//! (which only raises the capacity floor). On a normal (non-FAST) AudioTrack, AudioFlinger makes
//! the capacity about three mixer periods, and the client keeps it full: on an NVIDIA SHIELD
//! (Android 11, 1536-frame mixer behind the Dolby MS12 stage) that was 4614 frames, so about
//! 64–96 ms queued in the app's own track before the OS mixer took it.
//!
//! This sink opens a callback stream with LOW_LATENCY, USAGE_GAME, float stereo at the stream's
//! rate (no resampling in the app), then sets the buffer size to two bursts and raises it by one
//! burst on each underrun the OS reports, as the AAudio guide's tuning loop does
//! (developer.android.com/ndk/guides/audio/aaudio/aaudio#tuning-buffers).
//!
//! Latency report: from `AAudioStream_getTimestamp` (CLOCK_MONOTONIC), the next frame written is
//! presented at `ts.time + (frames_written - ts.position) / rate`; `device_ms` is that minus
//! now. `device_queued_ms` is `frames_written - frames_read` (written but not yet taken by the
//! OS mixer): the part this app's buffer size controls. The rest is the platform's.

/// Pure arithmetic for buffer sizing and latency, testable off-device.
#[cfg(any(target_os = "android", test))]
pub(crate) mod math {
    /// AAudio's documented fallback when a stream reports no burst size.
    pub const FALLBACK_BURST: i32 = 256;

    /// A usable burst size: the reported one, or [`FALLBACK_BURST`] when it is not positive.
    pub fn burst_or_fallback(burst: i32) -> i32 {
        if burst > 0 { burst } else { FALLBACK_BURST }
    }

    /// Starting buffer size: two bursts, never more than the capacity and never less than one
    /// burst (AAudio clamps below one burst anyway).
    pub fn initial_buffer_frames(burst: i32, capacity: i32) -> i32 {
        let b = burst_or_fallback(burst);
        let want = b.saturating_mul(2);
        if capacity > 0 { want.min(capacity).max(b.min(capacity)) } else { want }
    }

    /// One burst more after an underrun, capped at the capacity.
    pub fn grown_buffer_frames(current: i32, burst: i32, capacity: i32) -> i32 {
        let next = current.max(0).saturating_add(burst_or_fallback(burst));
        if capacity > 0 { next.min(capacity) } else { next }
    }

    /// Milliseconds until the next frame written is presented, from an AAudio timestamp
    /// (`ts_frame` was presented at `ts_nanos`) and the current time on the same clock.
    pub fn presentation_latency_ms(frames_written: i64, ts_frame: i64, ts_nanos: i64, now_nanos: i64, rate: u32) -> f32 {
        if rate == 0 {
            return 0.0;
        }
        let ahead_ms = (frames_written - ts_frame) as f64 * 1000.0 / rate as f64;
        let since_ms = (ts_nanos - now_nanos) as f64 / 1e6;
        (ahead_ms + since_ms).max(0.0) as f32
    }

    /// Milliseconds of audio written but not yet read by the OS.
    pub fn queued_ms(frames_written: i64, frames_read: i64, rate: u32) -> f32 {
        if rate == 0 {
            return 0.0;
        }
        ((frames_written - frames_read).max(0) as f64 * 1000.0 / rate as f64) as f32
    }

    pub fn frames_to_ms(frames: i32, rate: u32) -> f32 {
        if rate == 0 { 0.0 } else { frames.max(0) as f32 * 1000.0 / rate as f32 }
    }
}

#[cfg(target_os = "android")]
pub use sink::AAudioSink;

#[cfg(target_os = "android")]
mod sink {
    use super::math;
    use crate::CpalSink;
    use crate::output::{Mixer, push_packet};
    use crate::playout::{Packet, Playout, RING_SLOTS};
    use crate::{AudioControl, AudioError, AudioFormat, AudioSink, AudioStats, Shared};
    use ndk::audio::{
        AudioCallbackResult, AudioContentType, AudioDirection, AudioFormat as NdkFormat, AudioPerformanceMode,
        AudioSharingMode, AudioStream, AudioStreamBuilder, AudioStreamState, AudioUsage, Clockid,
    };
    use rtrb::{Producer, RingBuffer};
    use std::sync::Arc;
    use std::sync::atomic::Ordering::Relaxed;

    /// Device channels: the console sends stereo (or mono, duplicated by the mixer).
    const DEVICE_CHANNELS: i32 = 2;
    /// Latency and underruns are read at most this often (`getTimestamp`, `getFramesRead` and
    /// `getXRunCount` take the AudioTrack's lock on the legacy path).
    const MEASURE_EVERY_MS: u32 = 50;

    /// The open AAudio stream. Only the owning sink touches it after open: the callback gets its
    /// own handle from AAudio. AAudio streams may be moved between threads; closing from the
    /// owner while a callback runs is allowed (AAudio guide, "Thread safety").
    struct OwnedStream(std::mem::ManuallyDrop<AudioStream>);
    // SAFETY: see above; the pointer stays valid until `Drop` closes it, and only the owner calls
    // non-callback functions on it.
    unsafe impl Send for OwnedStream {}

    /// How long `Drop` waits for the stream to reach Stopped before giving up on closing it.
    const STOP_WAIT: std::time::Duration = std::time::Duration::from_millis(200);

    impl Drop for OwnedStream {
        /// Stops the stream and waits until AAudio says it has stopped, so no callback can still
        /// be running on the Playout and Mixer the stream's closure owns when it is closed (seen
        /// racing on API 30). Never panics: ndk 0.9 unwraps AAudioStream_close's result in its
        /// own Drop, and a release build aborts on panic. Close only fails when called from the
        /// callback thread, which this never is; a stream that didn't reach Stopped in time is
        /// not closed at all but leaked, callback state included, which is safe and small.
        fn drop(&mut self) {
            let stream = &self.0;
            let mut state = if stream.request_stop().is_ok() { stream.state() } else { AudioStreamState::Unknown };
            let deadline = std::time::Instant::now() + STOP_WAIT;
            while matches!(state, AudioStreamState::Starting | AudioStreamState::Started | AudioStreamState::Stopping) {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                match stream.wait_for_state_change(state, left.as_nanos() as i64) {
                    Ok(next) => state = next,
                    Err(_) => break,
                }
            }
            let closable = matches!(state, AudioStreamState::Stopped | AudioStreamState::Disconnected | AudioStreamState::Open);
            // SAFETY: taken once, here, and `self.0` is never used again.
            let owned = unsafe { std::mem::ManuallyDrop::take(&mut self.0) };
            if closable {
                drop(owned);
            } else {
                std::mem::forget(owned);
            }
        }
    }

    /// Plays to Android's default output through AAudio. If the stream can't be opened as asked,
    /// plays through cpal instead (same counters and control handle).
    pub struct AAudioSink {
        shared: Arc<Shared>,
        tx: Option<Producer<Packet>>,
        stream: Option<OwnedStream>,
        fallback: Option<CpalSink>,
    }

    const _: () = {
        const fn assert_send<T: Send>() {}
        assert_send::<AAudioSink>();
    };

    impl AAudioSink {
        pub fn new() -> Self {
            AAudioSink { shared: Arc::new(Shared::new()), tx: None, stream: None, fallback: None }
        }
    }

    impl Default for AAudioSink {
        fn default() -> Self {
            Self::new()
        }
    }

    impl AudioSink for AAudioSink {
        fn configure(&mut self, header: &[u8]) -> Result<AudioFormat, AudioError> {
            let f = AudioFormat::parse(header)?;
            self.stream = None;
            self.tx = None;
            self.fallback = None;
            self.shared.device_fast.store(0, Relaxed);
            let (tx, rx) = RingBuffer::new(RING_SLOTS);
            let playout = Playout::new(rx, &f, self.shared.clone())?;
            match open(playout, f.rate, &self.shared) {
                Ok(stream) => {
                    self.stream = Some(stream);
                    self.tx = Some(tx);
                    Ok(f)
                }
                Err(_) => {
                    let mut cpal = CpalSink::with_shared(self.shared.clone())?;
                    let f = cpal.configure(header)?;
                    self.fallback = Some(cpal);
                    Ok(f)
                }
            }
        }

        fn push(&mut self, frame_index: u16, opus: &[u8]) {
            match self.fallback.as_mut() {
                Some(c) => c.push(frame_index, opus),
                None => push_packet(self.tx.as_mut(), &self.shared, frame_index, opus),
            }
        }

        fn control(&self) -> AudioControl {
            AudioControl(self.shared.clone())
        }

        fn stats(&self) -> AudioStats {
            self.shared.snapshot()
        }
    }

    fn now_nanos() -> i64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: valid out pointer; CLOCK_MONOTONIC is the clock AAudio timestamps use here.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        // Both fields are i64 on the 64-bit Android targets this app ships (arm64-v8a only).
        ts.tv_sec * 1_000_000_000 + ts.tv_nsec
    }

    fn open(mut playout: Playout, rate: u32, shared: &Arc<Shared>) -> Result<OwnedStream, AudioError> {
        let dev = |e: ndk::audio::AudioError| AudioError::Device(format!("aaudio: {e}"));
        let mut mixer = Mixer::new(playout.channels, DEVICE_CHANNELS as usize, rate, rate);
        let cb_shared = shared.clone();
        let err_shared = shared.clone();
        let measure_frames = rate * MEASURE_EVERY_MS / 1000;
        let mut since_measure = u32::MAX;
        let mut last_xruns = 0i32;
        let mut size = 0i32;
        let mut tuned = false;

        let builder = AudioStreamBuilder::new()
            .map_err(dev)?
            .direction(AudioDirection::Output)
            .sharing_mode(AudioSharingMode::Shared)
            .performance_mode(AudioPerformanceMode::LowLatency)
            .usage(AudioUsage::Game)
            .content_type(AudioContentType::Music)
            .format(NdkFormat::PCM_Float)
            .channel_count(DEVICE_CHANNELS)
            .sample_rate(rate as i32)
            .data_callback(Box::new(move |stream: &AudioStream, data, num_frames| {
                let frames = num_frames.max(0) as usize;
                // SAFETY: AAudio hands a buffer of `num_frames` frames in the format and channel
                // count checked after open (float, DEVICE_CHANNELS).
                let out = unsafe {
                    std::slice::from_raw_parts_mut(data as *mut f32, frames * DEVICE_CHANNELS as usize)
                };
                mixer.fill(&mut playout, out);

                let sh = &cb_shared;
                if !tuned {
                    tuned = true;
                    size = stream.buffer_size_in_frames();
                    last_xruns = stream.x_run_count();
                }

                // Underruns are read under the same gate as latency: x_run_count takes the
                // AudioTrack's lock on the legacy path too.
                since_measure = since_measure.saturating_add(num_frames.max(0) as u32);
                if since_measure >= measure_frames {
                    since_measure = 0;
                    // Buffer tuning: one burst more per new underrun (AAudio guide's loop).
                    let xruns = stream.x_run_count();
                    if xruns > last_xruns {
                        last_xruns = xruns;
                        let want =
                            math::grown_buffer_frames(size, stream.frames_per_burst(), stream.buffer_capacity_in_frames());
                        if want != size
                            && let Ok(actual) = stream.set_buffer_size_in_frames(want)
                        {
                            size = actual;
                        }
                    }
                    sh.device_xruns.store(xruns.max(0) as u64, Relaxed);
                    sh.device_buffer_ms.store(math::frames_to_ms(size, rate).to_bits(), Relaxed);
                    let written = stream.frames_written();
                    if let Ok(ts) = stream.timestamp(Clockid::Monotonic) {
                        let ms = math::presentation_latency_ms(
                            written,
                            ts.frame_position,
                            ts.time_nanoseconds,
                            now_nanos(),
                            rate,
                        );
                        sh.device_ms.store(ms.to_bits(), Relaxed);
                    }
                    let q = math::queued_ms(written, stream.frames_read(), rate);
                    sh.device_queued_ms.store(q.to_bits(), Relaxed);
                }
                AudioCallbackResult::Continue
            }))
            .error_callback(Box::new(move |_stream, _e| {
                // Disconnect (route change, device lost). The stream is rebuilt at the next
                // `configure`, as with the cpal sink.
                err_shared.device_errors.fetch_add(1, Relaxed);
            }));

        let stream = builder.open_stream().map_err(dev)?;
        if stream.format() != NdkFormat::PCM_Float
            || stream.channel_count() != DEVICE_CHANNELS
            || stream.sample_rate() != rate as i32
        {
            return Err(AudioError::Device(format!(
                "aaudio opened {:?} x{} at {} Hz",
                stream.format(),
                stream.channel_count(),
                stream.sample_rate()
            )));
        }
        let initial = math::initial_buffer_frames(stream.frames_per_burst(), stream.buffer_capacity_in_frames());
        let size = stream.set_buffer_size_in_frames(initial).unwrap_or_else(|_| stream.buffer_size_in_frames());
        shared.device_buffer_ms.store(math::frames_to_ms(size, rate).to_bits(), Relaxed);
        let fast = stream.performance_mode() == AudioPerformanceMode::LowLatency;
        shared.device_fast.store(if fast { 2 } else { 1 }, Relaxed);
        let owned = OwnedStream(std::mem::ManuallyDrop::new(stream));
        owned.0.request_start().map_err(dev)?;
        let _ = owned.0.wait_for_state_change(AudioStreamState::Starting, 2_000_000_000);
        Ok(owned)
    }
}

#[cfg(test)]
mod tests {
    use super::math::*;

    #[test]
    fn initial_buffer_is_two_bursts_within_capacity() {
        // FAST track on a 256-frame HAL.
        assert_eq!(initial_buffer_frames(256, 3072), 512);
        // FAST denied on the SHIELD's bus mixer: AudioFlinger caps the notification period at
        // 20 ms (960 frames) and makes the capacity 4614.
        assert_eq!(initial_buffer_frames(960, 4614), 1920);
        // Capacity smaller than two bursts.
        assert_eq!(initial_buffer_frames(960, 1200), 1200);
        // No burst reported: AAudio's documented 256-frame fallback.
        assert_eq!(initial_buffer_frames(0, 4096), 512);
        assert_eq!(initial_buffer_frames(-1, 0), 512);
    }

    #[test]
    fn buffer_grows_one_burst_per_underrun_up_to_capacity() {
        let (burst, cap) = (960, 4614);
        let mut s = initial_buffer_frames(burst, cap);
        let mut seen = vec![s];
        for _ in 0..4 {
            s = grown_buffer_frames(s, burst, cap);
            seen.push(s);
        }
        assert_eq!(seen, [1920, 2880, 3840, 4614, 4614]);
        assert_eq!(grown_buffer_frames(512, 0, 0), 768);
    }

    #[test]
    fn presentation_latency_from_timestamp() {
        // Frame 48_000 was presented 10 ms ago; 16_800 more frames (350 ms) have been written
        // since: the next frame plays 340 ms from now.
        let now = 5_000_000_000;
        let ms = presentation_latency_ms(64_800, 48_000, now - 10_000_000, now, 48_000);
        assert!((ms - 340.0).abs() < 0.01, "{ms}");
        // A timestamp from the near future (the HAL extrapolates) adds to the latency.
        let ms = presentation_latency_ms(48_480, 48_000, now + 2_000_000, now, 48_000);
        assert!((ms - 12.0).abs() < 0.01, "{ms}");
        // Never negative, and a zero rate is not a division by zero.
        assert_eq!(presentation_latency_ms(0, 48_000, now, now, 48_000), 0.0);
        assert_eq!(presentation_latency_ms(1, 0, 0, 0, 0), 0.0);
    }

    #[test]
    fn queued_and_buffer_ms() {
        assert_eq!(queued_ms(10_000, 6_160, 48_000), 80.0);
        assert_eq!(queued_ms(5, 10, 48_000), 0.0);
        assert_eq!(queued_ms(5, 0, 0), 0.0);
        assert_eq!(frames_to_ms(1920, 48_000), 40.0);
        assert_eq!(frames_to_ms(-5, 48_000), 0.0);
    }
}
