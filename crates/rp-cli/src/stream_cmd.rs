//! `rp stream <ip> <regist-file> --dump out.h265 [--seconds N] ...`: a thin wrapper over
//! rp-core. The session engine streams; [`FileSink`] (a `VideoSink`) writes every access unit
//! it is given as Annex-B, with the profile header before each profile's frames. Never prints
//! key material.
//!
//! [`parse_opts`] and [`drive`] are shared with `rp play`.

use crate::passcode_prompt;
use rp_core::{RegistFile, Report, Session, SessionConfig, SessionEvent, Tuning};
use rp_media::{SinkStats, VideoFormat, VideoSink};
use rp_proto::stream::Codec;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SECOND_US: u64 = 1_000_000;

pub(crate) struct Opts {
    pub dump: String,
    pub seconds: Option<u64>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: Codec,
    /// Frame assembly deadline; default two frame intervals (see `parse_opts`).
    pub deadline_us: Option<u64>,
    /// Test knob (`rp stream` only): drop every Nth non-IDR frame, N >= 2.
    pub drop_frame_every: Option<u32>,
    /// After a lost H.265 frame, wait for an IDR as before instead of concealing the loss.
    pub idr_wait_on_loss: bool,
    /// `--record <file>`: each stream's decrypted media for `rp-bench`. The user's content:
    /// keep it local (`*.rprec` is ignored by git).
    pub record: Option<std::path::PathBuf>,
}

/// `dump_required`: `rp stream` needs `--dump`; `rp play` rejects it.
pub(crate) fn parse_opts(rest: &[&str], dump_required: bool) -> Result<Opts, String> {
    let mut o = Opts {
        dump: String::new(),
        seconds: None,
        width: 1920,
        height: 1080,
        fps: 60,
        bitrate_kbps: 30000,
        codec: Codec::H265,
        deadline_us: None,
        drop_frame_every: None,
        idr_wait_on_loss: false,
        record: None,
    };
    let mut it = rest.iter();
    while let Some(&flag) = it.next() {
        let mut val = || it.next().copied().ok_or(format!("{flag}: missing value"));
        let num = |v: &str| v.parse::<u32>().map_err(|e| format!("{flag}: {e}"));
        match flag {
            "--dump" => o.dump = val()?.to_string(),
            "--seconds" => o.seconds = Some(num(val()?)? as u64),
            "--res" => {
                (o.width, o.height) = match val()? {
                    "360" => (640, 360),
                    "540" => (960, 540),
                    "720" => (1280, 720),
                    "1080" => (1920, 1080),
                    "1440" => (2560, 1440),
                    "2160" => (3840, 2160),
                    v => return Err(format!("--res {v}: use 360|540|720|1080|1440|2160")),
                }
            }
            "--record" => o.record = Some(record_path(val()?)?),
            "--deadline-ms" => o.deadline_us = Some(num(val()?)? as u64 * 1000),
            "--drop-frame-every" => {
                o.drop_frame_every = match num(val()?)? {
                    n if n >= 2 => Some(n),
                    n => return Err(format!("--drop-frame-every {n}: use N >= 2")),
                }
            }
            "--idr-wait-on-loss" => o.idr_wait_on_loss = true,
            "--width" => o.width = num(val()?)?,
            "--height" => o.height = num(val()?)?,
            "--fps" => o.fps = num(val()?)?,
            "--bitrate" | "--bitrate-kbps" => o.bitrate_kbps = num(val()?)?,
            "--codec" => {
                o.codec = match val()? {
                    "h264" => Codec::H264,
                    "h265" => Codec::H265,
                    "h265hdr" => Codec::H265Hdr,
                    v => return Err(format!("--codec {v}: use h264|h265|h265hdr")),
                }
            }
            f => return Err(format!("unknown flag {f}")),
        }
    }
    if o.fps == 0 {
        return Err("--fps must be > 0".into());
    }
    // Live PS5 paces a frame's units over most of the frame interval (a 17-unit 1080p frame
    // took ~14.5 ms at 60 fps), so the library's 8 ms default abandons every frame. Two frame
    // intervals still catches stalls; a new frame index also ends the previous frame.
    o.deadline_us.get_or_insert(2 * SECOND_US / o.fps as u64);
    if dump_required && o.dump.is_empty() {
        return Err("--dump <file> is required".into());
    }
    if !dump_required && !o.dump.is_empty() {
        return Err("--dump is not supported here".into());
    }
    if !dump_required && o.drop_frame_every.is_some() {
        return Err("--drop-frame-every is not supported here (rp stream only)".into());
    }
    Ok(o)
}

/// `--record`'s file: only a `.rprec` path, so the flag can never name a pairing file or any
/// other file by mistake (rp-core also refuses to overwrite an existing file).
fn record_path(v: &str) -> Result<std::path::PathBuf, String> {
    let p = std::path::PathBuf::from(v);
    if p.extension().is_some_and(|e| e == "rprec") {
        Ok(p)
    } else {
        Err(format!("--record {v}: the file must end in .rprec"))
    }
}

pub(crate) fn config(ip: IpAddr, regist: &RegistFile, o: &Opts) -> SessionConfig {
    config_with_keys(ip, regist.regist_key, regist.rp_key, o)
}

pub(crate) fn config_with_keys(ip: IpAddr, regist_key: [u8; 16], rp_key: [u8; 16], o: &Opts) -> SessionConfig {
    SessionConfig {
        host: ip,
        regist_key,
        rp_key,
        height: o.height,
        fps: o.fps,
        hdr: o.codec == Codec::H265Hdr,
        codec_pref: if o.codec == Codec::H264 { rp_core::Codec::H264 } else { rp_core::Codec::H265 },
        bitrate_kbps: Some(o.bitrate_kbps),
        high_quality: false,
        microphone: false,
    }
}

pub(crate) fn tuning(o: &Opts, report: rp_core::ReportHook) -> Tuning {
    // `rp stream --dump` is headless; `rp play` plays game audio.
    let no_audio = !o.dump.is_empty();
    Tuning { deadline_us: o.deadline_us, width: Some(o.width), verbose: true, report: Some(report), no_audio, no_wake: false, drop_frame_every: o.drop_frame_every, idr_wait_on_loss: o.idr_wait_on_loss, record: o.record.clone() }
}

/// Forwards state events to the CLI's main loop (stats are printed from the report hook).
pub(crate) struct CliEvents(pub Mutex<Sender<SessionEvent>>);

impl rp_core::EventSink for CliEvents {
    fn on_event(&self, ev: SessionEvent) {
        if !matches!(ev, SessionEvent::Stats(_) | SessionEvent::Rumble(_) | SessionEvent::Triggers(_)) {
            let _ = self.0.lock().unwrap_or_else(|e| e.into_inner()).send(ev);
        }
    }
}

pub(crate) fn events() -> (Arc<CliEvents>, Receiver<SessionEvent>) {
    let (tx, rx) = mpsc::channel();
    (Arc::new(CliEvents(Mutex::new(tx))), rx)
}

/// Waits for `Ended`, stopping the session after `seconds` of streaming or when `quit` is set.
pub(crate) fn drive(session: &Session, rx: &Receiver<SessionEvent>, seconds: Option<u64>, quit: &AtomicBool) -> Result<(), String> {
    let mut deadline: Option<Instant> = None;
    let mut stop_logged = false;
    // Dropped on every return: gives the terminal its echo back.
    let mut passcode = passcode_prompt::Prompt::default();
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(SessionEvent::Streaming { width, height, codec, hdr }) => {
                eprintln!("streaming {width}x{height} {codec:?}{}", if hdr { " HDR" } else { "" });
                if deadline.is_none() {
                    deadline = seconds.map(|s| Instant::now() + Duration::from_micros(s * SECOND_US));
                }
            }
            Ok(SessionEvent::Ended { error }) => return error.map_or(Ok(()), |e| Err(e.to_string())),
            Ok(SessionEvent::PasscodeNeeded { wrong }) => passcode.ask(wrong),
            Ok(ev) => eprintln!("{ev:?}"),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err("session engine went away".into()),
        }
        passcode.poll(|p| session.submit_passcode(p));
        let timed_out = deadline.is_some_and(|d| Instant::now() >= d);
        if quit.load(Ordering::Relaxed) || timed_out {
            if !stop_logged {
                eprintln!("stopping: {}", if timed_out { "--seconds reached" } else { "quit requested by the UI" });
                stop_logged = true;
            }
            session.stop();
        }
    }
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
            color: codec.color(),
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
    let opts = parse_opts(rest, true)?;
    let file = File::create(&opts.dump).map_err(|e| format!("create {}: {e}", opts.dump))?;
    let err = Arc::new(Mutex::new(None));
    let sink = FileSink {
        path: opts.dump.clone(),
        file: BufWriter::with_capacity(1 << 20, file),
        err: err.clone(),
        stats: SinkStats::default(),
    };
    let (events, rx) = events();
    let session = Session::start_with(config(ip, &regist, &opts), events, Box::new(sink), tuning(&opts, dump_report()));
    let r = drive(&session, &rx, opts.seconds, &AtomicBool::new(false));
    if let Some(e) = err.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return Err(e);
    }
    r?;
    eprintln!("wrote {}", opts.dump);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_opts;

    #[test]
    fn drop_frame_every_needs_n_of_2_or_more_and_rp_stream() {
        let o = parse_opts(&["--dump", "o.h265", "--drop-frame-every", "3"], true).unwrap();
        assert_eq!(o.drop_frame_every, Some(3));
        assert_eq!(parse_opts(&["--dump", "o.h265"], true).unwrap().drop_frame_every, None);
        assert!(parse_opts(&["--dump", "o.h265", "--drop-frame-every", "1"], true).is_err());
        assert!(parse_opts(&["--dump", "o.h265", "--drop-frame-every", "0"], true).is_err());
        assert!(parse_opts(&["--idr-wait-on-loss"], false).unwrap().idr_wait_on_loss);
        assert!(!parse_opts(&[], false).unwrap().idr_wait_on_loss);
        assert!(parse_opts(&["--drop-frame-every", "3"], false).err().is_some_and(|e| e.contains("not supported")));
    }
    /// `--record` takes only a `.rprec` path: never a pairing file or anything else by mistake.
    #[test]
    fn record_takes_only_an_rprec_path() {
        let o = parse_opts(&["--record", "recordings/run.rprec"], false).unwrap();
        assert_eq!(o.record.as_deref(), Some(std::path::Path::new("recordings/run.rprec")));
        for bad in ["pairing/regist.json", "run", "run.rprec.bak", "notes.txt"] {
            let e = parse_opts(&["--record", bad], false).err().unwrap_or_default();
            assert!(e.contains(".rprec"), "{bad}: {e}");
        }
        assert!(parse_opts(&["--record"], false).is_err(), "a path is required");
    }
}
