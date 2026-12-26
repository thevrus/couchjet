//! `--demo <file.h264>`: replays an Annex-B H.264 elementary stream through the same
//! `VideoSink` calls rp-core makes, one access unit every 1/60 s, looping. No console needed.

use rp_media::annexb::{self, ParamSets};
use rp_media::{Codec, VideoSink};
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

pub struct Demo {
    bytes: Vec<u8>,
    /// Byte range and key-frame flag of each access unit.
    aus: Vec<(Range<usize>, bool)>,
    header: Vec<u8>,
}

const START: [u8; 4] = [0, 0, 0, 1];
const FPS: u32 = 60;
/// After a jump back to the first IDR, wait this long before the next one.
const JUMP_GAP: Duration = Duration::from_millis(500);

impl Demo {
    pub fn load(path: &Path) -> Result<Demo, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Demo::parse(bytes)
    }

    pub fn parse(bytes: Vec<u8>) -> Result<Demo, String> {
        let base = bytes.as_ptr() as usize;
        let aus: Vec<(Range<usize>, bool)> = annexb::access_units(false, &bytes)
            .map(|au| {
                let start = au.as_ptr() as usize - base;
                (start..start + au.len(), crate::sink::is_key(false, au))
            })
            .collect();
        let Some((first, key)) = aus.first() else {
            return Err("no H.264 access units in the demo file".into());
        };
        if !key {
            return Err("the demo file must start with an IDR".into());
        }
        let mut params = ParamSets::default();
        params.update_from_stream(false, &bytes[first.clone()]);
        if !params.is_complete(false) {
            return Err("the first access unit has no SPS and PPS".into());
        }
        let mut header = START.to_vec();
        header.extend_from_slice(&params.sps);
        header.extend_from_slice(&START);
        header.extend_from_slice(&params.pps);
        Ok(Demo { bytes, aus, header })
    }

    pub fn frames(&self) -> usize {
        self.aus.len()
    }

    pub fn key_frames(&self) -> usize {
        self.aus.iter().filter(|a| a.1).count()
    }

    /// Paces access units into `sink` against absolute deadlines. Returns only on an error.
    pub fn run(&self, sink: &mut dyn VideoSink) -> String {
        if let Err(e) = sink.configure(Codec::H264, &self.header) {
            return format!("demo configure: {e}");
        }
        let period = Duration::from_secs(1) / FPS;
        let mut next = Instant::now();
        let mut i = 0usize;
        let mut frame_index = 0u16;
        let mut last_jump: Option<Instant> = None;
        loop {
            if sink.request_idr() && !self.aus[i].1 && last_jump.is_none_or(|t| t.elapsed() > JUMP_GAP) {
                i = 0;
                last_jump = Some(Instant::now());
            }
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            } else if now - next > Duration::from_secs(1) {
                next = now; // the machine slept: restart the schedule instead of bursting
            }
            let (range, key) = &self.aus[i];
            if let Err(e) = sink.submit(&self.bytes[range.clone()], frame_index, Some(*key), Instant::now()) {
                eprintln!("rp-web: demo submit: {e}");
            }
            frame_index = frame_index.wrapping_add(1);
            i = (i + 1) % self.aus.len();
            next += period;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_streams_without_idr_or_params() {
        assert!(Demo::parse(vec![]).is_err());
        // A lone P slice.
        assert!(Demo::parse(vec![0, 0, 0, 1, 0x41, 0x9a, 0x00]).is_err());
        // An IDR without SPS and PPS.
        assert!(Demo::parse(vec![0, 0, 0, 1, 0x65, 0x88, 0x80]).is_err());
    }

    #[test]
    fn splits_and_builds_header() {
        let sps = [0x67, 0x4d, 0x40, 0x20, 0xda, 0x01];
        let pps = [0x68, 0xef, 0x3c, 0x80];
        let mut s = Vec::new();
        for nal in [&[0x09, 0xf0][..], &sps, &pps, &[0x65, 0x88, 0x80], &[0x09, 0xf0], &[0x41, 0x9a, 0x80]] {
            s.extend_from_slice(&START);
            s.extend_from_slice(nal);
        }
        let d = Demo::parse(s).unwrap();
        assert_eq!((d.frames(), d.key_frames()), (2, 1));
        let mut want = START.to_vec();
        want.extend_from_slice(&sps);
        want.extend_from_slice(&START);
        want.extend_from_slice(&pps);
        assert_eq!(d.header, want);
    }
}
