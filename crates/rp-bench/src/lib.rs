//! rp-bench: replays a stream [Recording](rp_core::stream::recording) through rp-core's media
//! half ([`MediaRx`](rp_core::stream::media_rx::MediaRx)) on the recording's own time, with
//! [`CountIo`] as the world, and reports deterministic counters. [`synth`] writes the seeded
//! synthetic recording CI replays; real captures never leave the machine that took them.

pub mod synth;

use rp_core::SessionEvent;
use rp_core::stream::io::{Configure, InputTx, NetSample, StreamIo};
use rp_core::stream::recording::{self, Reader, Replay};
use rp_proto::frame::Frame;
use rp_proto::mic::MicPacket;
use std::fmt::Write as _;
use std::io;
use std::path::Path;

/// A [`StreamIo`] that counts and keeps nothing, so it allocates nothing itself.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CountIo {
    pub frames: u64,
    pub idr_frames: u64,
    /// Bytes handed to `frame`: against AV bytes received, the copy count of this stage.
    pub frame_bytes: u64,
    pub audio: u64,
    pub haptics: u64,
    pub rumbles: u64,
    pub video_headers: u64,
    pub audio_headers: u64,
}

impl StreamIo for CountIo {
    fn transmit(&mut self, _: &[u8]) {}
    fn frame(&mut self, f: &Frame<'_>) {
        self.frames += 1;
        self.idr_frames += (f.is_idr == Some(true)) as u64;
        self.frame_bytes += f.data.len() as u64;
    }
    fn audio(&mut self, _: u16, _: &[u8]) {
        self.audio += 1;
    }
    /// No pad actuators here: haptics frames become rumble, as without a DualSense.
    fn haptics(&mut self, _: &[u8]) -> bool {
        self.haptics += 1;
        false
    }
    fn configure(&mut self, c: Configure<'_>) {
        match c {
            Configure::Video { .. } => self.video_headers += 1,
            Configure::Audio { .. } => self.audio_headers += 1,
        }
    }
    fn event(&mut self, ev: SessionEvent) {
        if matches!(ev, SessionEvent::Rumble(_)) {
            self.rumbles += 1;
        }
    }
    // A replay drives only the media half: these are the stream's.
    fn sample(&mut self, _: &NetSample) {}
    fn connected(&mut self, _: u64, _: InputTx) {}
    fn closing(&mut self) {}
    fn mic(&mut self, _: &mut Vec<MicPacket>) -> bool {
        false
    }
}

/// One replay's result: rp-core's account and the adapter's.
#[derive(Debug, Clone, PartialEq)]
pub struct Bench {
    pub replay: Replay,
    pub io: CountIo,
}

impl Bench {
    /// The counters as `key value` lines, the golden file's format.
    pub fn counters(&self) -> String {
        let (r, io) = (&self.replay, &self.io);
        let mean_us = r.net.latency_sum_us.checked_div(r.net.frames).unwrap_or(0);
        let rows: [(&str, u64); 23] = [
            ("records", r.records),
            ("av_packets", r.av),
            ("av_bytes", r.net.av_bytes),
            ("frames", r.net.frames),
            ("frames_idr", io.idr_frames),
            ("frames_recovered_by_fec", r.net.fec),
            ("frames_corrupt", r.net.corrupt),
            ("frames_skipped_waiting_idr", r.asm_skipped),
            ("frames_concealed", r.net.concealed),
            ("frame_bytes", io.frame_bytes),
            ("assembly_latency_sum_us", r.net.latency_sum_us),
            ("assembly_latency_mean_us", mean_us),
            ("asks_corrupt", r.corrupt_asks),
            ("asks_corrupt_live", r.recorded_corrupt_asks),
            ("asks_idr", r.idr_asks),
            ("asks_idr_live", r.recorded_idr_asks),
            ("audio_frames", io.audio),
            ("haptics_frames", io.haptics),
            ("rumble_events", io.rumbles),
            ("video_headers", io.video_headers),
            ("audio_headers", io.audio_headers),
            ("live_frames", r.end.map_or(0, |e| e.frames)),
            ("recorder_dropped", r.end.map_or(0, |e| e.recorder_dropped)),
        ];
        let mut s = String::new();
        for (k, v) in rows {
            let _ = writeln!(s, "{k} {v}");
        }
        s
    }
}

/// `rp-bench count`: replays `path` as fast as it reads.
pub fn count(path: &Path) -> io::Result<Bench> {
    let mut io = CountIo::default();
    let replay = recording::replay(&mut Reader::open(path)?, &mut io)?;
    Ok(Bench { replay, io })
}
