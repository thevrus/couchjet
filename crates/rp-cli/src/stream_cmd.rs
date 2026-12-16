//! `rp stream <ip> <regist-file> --dump out.h265 [--seconds N] ...`: a thin wrapper over
//! rp-core. The session engine streams; [`FileSink`] (a `VideoSink`) writes every access unit
//! it is given as Annex-B, with the profile header before each profile's frames. Headless, so
//! no audio. Never prints key material.

use crate::session::live::{self, LiveOpts};
use crate::session::Run;
use rp_core::{RegistFile, Report, Session, Tuning};
use rp_media::{SinkStats, VideoFormat, VideoSink};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::net::IpAddr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// `rp stream`'s own options, beside the live ones it shares with `rp play`.
struct DumpOpts {
    path: String,
    /// Test knob: drop every Nth non-IDR frame, N >= 2.
    drop_frame_every: Option<u32>,
    live: LiveOpts,
}

/// Takes `--dump` and `--drop-frame-every` out, and leaves the rest to [`live::parse`].
fn parse(rest: &[&str]) -> Result<DumpOpts, String> {
    let (mut path, mut drop_frame_every, mut others) = (None, None, Vec::new());
    let mut it = rest.iter();
    while let Some(&flag) = it.next() {
        match flag {
            "--dump" => path = Some(it.next().ok_or(format!("{flag}: missing value"))?.to_string()),
            "--drop-frame-every" => {
                let v = it.next().ok_or(format!("{flag}: missing value"))?;
                drop_frame_every = match v.parse::<u32>().map_err(|e| format!("{flag}: {e}"))? {
                    n if n >= 2 => Some(n),
                    n => return Err(format!("--drop-frame-every {n}: use N >= 2")),
                }
            }
            other => others.push(other),
        }
    }
    let live = live::parse(&others)?;
    let path = path.filter(|p| !p.is_empty()).ok_or("--dump <file> is required")?;
    Ok(DumpOpts { path, drop_frame_every, live })
}

/// `--dump`: the Annex-B elementary stream. Headless, so "decoded" means written.
struct FileSink {
    path: String,
    file: BufWriter<File>,
    err: Arc<Mutex<Option<String>>>,
    stats: SinkStats,
}

impl FileSink {
    fn write(&mut self, b: &[u8]) {
        let mut err = self.err.lock().unwrap_or_else(|e| e.into_inner());
        if err.is_none()
            && let Err(e) = self.file.write_all(b)
        {
            *err = Some(format!("write {}: {e}", self.path));
        }
    }
}

impl VideoSink for FileSink {
    fn configure(&mut self, codec: rp_media::Codec, header: &[u8]) -> rp_media::Result<VideoFormat> {
        self.write(header);
        let mut ps = rp_media::annexb::ParamSets::default();
        ps.update_from_stream(codec.is_hevc(), header);
        Ok(VideoFormat::from_param_sets(codec, &ps).unwrap_or(VideoFormat {
            codec,
            width: 0,
            height: 0,
            bit_depth: 8,
            color: rp_media::ColorSpace::of(codec),
        }))
    }

    fn submit(&mut self, au: &[u8], _frame_index: u16, _is_idr: Option<bool>, _arrival: Instant) -> rp_media::Result<()> {
        self.write(au);
        self.stats.frames_submitted += 1;
        self.stats.frames_decoded += 1;
        Ok(())
    }

    fn request_idr(&self) -> bool {
        false
    }

    fn stats(&self) -> SinkStats {
        self.stats
    }
}

impl Drop for FileSink {
    fn drop(&mut self) {
        if let Err(e) = self.file.flush() {
            let mut err = self.err.lock().unwrap_or_else(|e| e.into_inner());
            err.get_or_insert(format!("write {}: {e}", self.path));
        }
    }
}

/// The per-second dump line, the first-frame line once, and the totals at the end.
fn dump_report() -> rp_core::ReportHook {
    let mut first_shown = false;
    Box::new(move |r: &Report| {
        if !first_shown && let Some(ms) = r.first_decoded_ms {
            eprintln!("first_frame_ms {ms:.1} (stream connected -> first frame written)");
            first_shown = true;
        }
        let s = &r.net;
        if r.last {
            let t = &r.total;
            eprintln!(
                "done: {} frames ({} FEC-recovered, {} corrupt), {} packets lost, {} assembler-skipped waiting for IDR, \
                 dropped pool {} late {} gated {}, idr-req {}",
                t.frames, t.fec, t.corrupt, t.lost, r.assembler_skipped_waiting_idr, r.dropped_pool, r.dropped_late,
                r.dropped_gated, r.idr_requests,
            );
            return;
        }
        let lat = if s.frames > 0 { s.latency_sum_us as f64 / s.frames as f64 / 1000.0 } else { 0.0 };
        eprintln!(
            "frames {:>3}  fec {:>2}  corrupt {:>2}  lost {:>4}  {:>6.2} Mbps  assembly {:.2} ms",
            s.frames,
            s.fec,
            s.corrupt,
            s.lost,
            s.av_bytes as f64 * 8.0 / 1e6,
            lat
        );
    })
}

pub fn run(ip: &str, regist_path: &str, rest: &[&str]) -> Result<(), String> {
    let ip: IpAddr = ip.parse().map_err(|e| format!("bad ip: {e}"))?;
    let regist = RegistFile::load(regist_path.as_ref())?;
    let opts = parse(rest)?;
    let file = File::create(&opts.path).map_err(|e| format!("create {}: {e}", opts.path))?;
    let err = Arc::new(Mutex::new(None));
    let sink = FileSink {
        path: opts.path.clone(),
        file: BufWriter::with_capacity(1 << 20, file),
        err: err.clone(),
        stats: SinkStats::default(),
    };
    let cfg = live::config(ip, &regist, &opts.live);
    let tuning = Tuning { no_audio: true, drop_frame_every: opts.drop_frame_every, ..live::tuning(&opts.live, dump_report()) };
    let mut run = Run::start(|events| Session::start_with(cfg, events, Box::new(sink), tuning));
    let r = live::drive(&mut run, opts.live.seconds, &AtomicBool::new(false));
    if let Some(e) = err.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return Err(e);
    }
    r?;
    eprintln!("wrote {}", opts.path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn dump_is_required_and_drop_frame_every_needs_n_of_2_or_more() {
        let o = parse(&["--dump", "o.h265", "--drop-frame-every", "3", "--fps", "30"]).unwrap();
        assert_eq!((o.path.as_str(), o.drop_frame_every, o.live.fps), ("o.h265", Some(3), 30));
        assert_eq!(parse(&["--dump", "o.h265"]).unwrap().drop_frame_every, None);
        assert!(parse(&["--dump", "o.h265", "--drop-frame-every", "1"]).is_err());
        assert!(parse(&["--dump", "o.h265", "--drop-frame-every", "0"]).is_err());
        assert!(parse(&["--fps", "30"]).err().is_some_and(|e| e.contains("--dump")));
    }
}
