//! The sink that plays to an output device. A back end ([`Output`]) only opens a stream that
//! pulls from a [`Playout`]; parsing the header, the ring, the counters and the control handle
//! are the same for every back end.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use rtrb::{Producer, RingBuffer};

use crate::playout::{Packet, Playout, RING_SLOTS};
use crate::{AudioControl, AudioError, AudioFormat, AudioSink, AudioStats, MAX_PACKET, Shared};

/// One way to reach the speaker.
pub(crate) trait Output: Send {
    /// Opens and starts a stream that plays `playout` (at `rate`) until the returned handle is
    /// dropped, reporting into `shared`.
    fn open(&self, playout: Playout, rate: u32, shared: &Arc<Shared>) -> Result<Box<dyn Send>, AudioError>;
}

/// Plays through the first of its outputs that opens; a later one only when the ones before
/// it fail (each failure counted in [`AudioStats::device_fallbacks`]).
pub(crate) struct DeviceSink {
    outputs: Vec<Box<dyn Output>>,
    shared: Arc<Shared>,
    tx: Option<Producer<Packet>>,
    stream: Option<Box<dyn Send>>,
}

impl DeviceSink {
    pub fn new(outputs: Vec<Box<dyn Output>>) -> Self {
        DeviceSink { outputs, shared: Arc::new(Shared::new()), tx: None, stream: None }
    }
}

impl AudioSink for DeviceSink {
    fn configure(&mut self, header: &[u8]) -> Result<AudioFormat, AudioError> {
        let f = AudioFormat::parse(header)?;
        self.stream = None;
        self.tx = None;
        self.shared.device_fast.clear();
        let mut failed = Err(AudioError::NoDevice);
        for (i, output) in self.outputs.iter().enumerate() {
            if i > 0 {
                self.shared.device_fallbacks.fetch_add(1, Relaxed);
            }
            let (tx, rx) = RingBuffer::new(RING_SLOTS);
            let playout = Playout::new(rx, &f, self.shared.clone())?;
            match output.open(playout, f.rate, &self.shared) {
                Ok(stream) => {
                    self.stream = Some(stream);
                    self.tx = Some(tx);
                    return Ok(f);
                }
                Err(e) => failed = Err(e),
            }
        }
        failed
    }

    fn push(&mut self, frame_index: u16, opus: &[u8]) {
        let shared = &self.shared;
        let Some(tx) = self.tx.as_mut() else {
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

    fn control(&self) -> AudioControl {
        AudioControl(self.shared.clone())
    }

    fn stats(&self) -> AudioStats {
        self.shared.snapshot()
    }
}

// Every output's stream is Send (cpal 0.18: "Streams are Send+Sync everywhere"; the AAudio
// stream by its own impl); a regression must break the build, not the session thread.
const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<DeviceSink>();
};
