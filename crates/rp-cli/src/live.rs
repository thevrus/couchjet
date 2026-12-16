//! What `rp play` and `rp stream` share: the live picture options, the session they make,
//! and the loop that runs it until it ends, `--seconds` pass, the window quits or Ctrl-C.

use crate::session::{Run, interrupt};
use rp_core::{RegistFile, SessionConfig, SessionEvent, Tuning};
use rp_proto::stream::Codec;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SECOND_US: u64 = 1_000_000;

pub(crate) struct LiveOpts {
    pub seconds: Option<u64>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: Codec,
    /// Frame assembly deadline; default two frame intervals (see `parse`).
    pub deadline_us: Option<u64>,
    /// After a lost H.265 frame, wait for an IDR as before instead of concealing the loss.
    pub idr_wait_on_loss: bool,
    /// `--record <file>`: each stream's decrypted media for `rp-bench`. The user's content:
    /// keep it local (`*.rprec` is ignored by git).
    pub record: Option<std::path::PathBuf>,
}

pub(crate) fn parse(rest: &[&str]) -> Result<LiveOpts, String> {
    let mut o = LiveOpts {
        seconds: None,
        width: 1920,
        height: 1080,
        fps: 60,
        bitrate_kbps: 30000,
        codec: Codec::H265,
        deadline_us: None,
        idr_wait_on_loss: false,
        record: None,
    };
    let mut it = rest.iter();
    while let Some(&flag) = it.next() {
        let mut val = || it.next().copied().ok_or(format!("{flag}: missing value"));
        let num = |v: &str| v.parse::<u32>().map_err(|e| format!("{flag}: {e}"));
        match flag {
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

pub(crate) fn config(ip: IpAddr, regist: &RegistFile, o: &LiveOpts) -> SessionConfig {
    config_with_keys(ip, regist.regist_key, regist.rp_key, o)
}

pub(crate) fn config_with_keys(ip: IpAddr, regist_key: [u8; 16], rp_key: [u8; 16], o: &LiveOpts) -> SessionConfig {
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

/// With game audio and the console woken when asleep. `rp stream` turns the audio off.
pub(crate) fn tuning(o: &LiveOpts, report: rp_core::ReportHook) -> Tuning {
    Tuning {
        deadline_us: o.deadline_us,
        width: Some(o.width),
        verbose: true,
        report: Some(report),
        idr_wait_on_loss: o.idr_wait_on_loss,
        record: o.record.clone(),
        ..Tuning::default()
    }
}

/// Waits for `Ended`, stopping the session after `seconds` of streaming, when `quit` is set
/// (the window closed) or on Ctrl-C once `interrupt` is installed.
pub(crate) fn drive(run: &mut Run, seconds: Option<u64>, quit: &AtomicBool) -> Result<(), String> {
    let mut deadline: Option<Instant> = None;
    let mut stop_logged = false;
    loop {
        match run.next(Duration::from_millis(50))? {
            Some(SessionEvent::Streaming { width, height, codec, hdr }) => {
                eprintln!("streaming {width}x{height} {codec:?}{}", if hdr { " HDR" } else { "" });
                if deadline.is_none() {
                    deadline = seconds.map(|s| Instant::now() + Duration::from_micros(s * SECOND_US));
                }
            }
            Some(SessionEvent::Ended { error }) => return error.map_or(Ok(()), |e| Err(e.to_string())),
            Some(ev) => eprintln!("{ev:?}"),
            None => {}
        }
        let why = if deadline.is_some_and(|d| Instant::now() >= d) {
            Some("--seconds reached")
        } else if interrupt::hit() {
            Some("interrupted (Ctrl-C again to quit at once)")
        } else if quit.load(Ordering::Relaxed) {
            Some("quit requested by the UI")
        } else {
            None
        };
        if let Some(why) = why {
            if !stop_logged {
                eprintln!("stopping: {why}");
                stop_logged = true;
            }
            run.session().stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn idr_wait_on_loss_is_a_switch() {
        assert!(parse(&["--idr-wait-on-loss"]).unwrap().idr_wait_on_loss);
        assert!(!parse(&[]).unwrap().idr_wait_on_loss);
        assert!(parse(&["--drop-frame-every", "3"]).is_err(), "rp stream only");
        assert!(parse(&["--dump", "o.h265"]).is_err(), "rp stream only");
    }

    /// `--record` takes only a `.rprec` path: never a pairing file or anything else by mistake.
    #[test]
    fn record_takes_only_an_rprec_path() {
        let o = parse(&["--record", "recordings/run.rprec"]).unwrap();
        assert_eq!(o.record.as_deref(), Some(std::path::Path::new("recordings/run.rprec")));
        for bad in ["pairing/regist.json", "run", "run.rprec.bak", "notes.txt"] {
            let e = parse(&["--record", bad]).err().unwrap_or_default();
            assert!(e.contains(".rprec"), "{bad}: {e}");
        }
        assert!(parse(&["--record"]).is_err(), "a path is required");
    }
}
