//! `play`: a live session against a paired console. Pairing is read the way rp-cli reads it,
//! never written, and no key or regist file content is ever printed.

use crate::sink::{ForwardSink, Notice, Shared};
use crate::wire::state;
use rp_core::{EventSink, RegistFile, Session, SessionConfig, SessionEvent, Tuning};
use std::ffi::OsString;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;

pub struct PlayOpts {
    pub host: Option<IpAddr>,
    pub regist: Option<PathBuf>,
    pub height: u32,
    pub fps: u32,
    pub codec: rp_core::Codec,
}

/// One console line of `<config dir>/consoles`. A read-only copy of the parser in
/// `crates/rp-cli/src/consoles.rs`, which lives in a binary crate.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    name: String,
    ip: IpAddr,
    regist: String,
    ps4: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Consoles {
    default: Option<String>,
    entries: Vec<Entry>,
}

fn strip_comment(line: &str) -> &str {
    if line.trim_start().starts_with('#') {
        return "";
    }
    match line.find(" #").or_else(|| line.find("\t#")) {
        Some(i) => &line[..i],
        None => line,
    }
}

fn parse_consoles(text: &str) -> Result<Consoles, String> {
    let mut c = Consoles::default();
    for (i, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        let bad = |why: &str| format!("consoles file, line {}: {why}", i + 1);
        if let Some(name) = line.strip_prefix("default").filter(|r| r.starts_with(char::is_whitespace)) {
            c.default = Some(name.trim().to_string());
            continue;
        }
        let mut it = line.splitn(3, char::is_whitespace);
        let (name, ip, rest) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or("").trim());
        let ip = ip.parse().map_err(|_| bad("bad ip"))?;
        let (regist, ps4) = match rest.rsplit_once(char::is_whitespace) {
            Some((path, "ps4")) if !path.trim().is_empty() => (path.trim(), true),
            _ => (rest, false),
        };
        if regist.is_empty() {
            return Err(bad("missing regist file"));
        }
        c.entries.push(Entry { name: name.to_string(), ip, regist: regist.to_string(), ps4 });
    }
    Ok(c)
}

fn config_dir() -> Option<PathBuf> {
    let xdg: Option<OsString> = std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.is_empty());
    match xdg {
        Some(x) => Some(PathBuf::from(x).join("rp")),
        None => std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join(".config").join("rp")),
    }
}

/// The console address and regist file: both flags, or the default console filling the gaps.
fn resolve(opts: &PlayOpts) -> Result<(IpAddr, PathBuf), String> {
    if let (Some(h), Some(r)) = (opts.host, &opts.regist) {
        return Ok((h, r.clone()));
    }
    let dir = config_dir().ok_or("cannot find the config directory (HOME is not set)")?;
    let text = std::fs::read_to_string(dir.join("consoles")).map_err(|_| "no consoles file: pass --host and --regist".to_string())?;
    let consoles = parse_consoles(&text)?;
    let def = consoles
        .default
        .as_deref()
        .and_then(|d| consoles.entries.iter().find(|e| e.name == d))
        .ok_or("no default console: pass --host and --regist")?;
    if def.ps4 {
        return Err(format!("the default console {} is a PS4, and the spike supports PS5 only", def.name));
    }
    Ok((opts.host.unwrap_or(def.ip), opts.regist.clone().unwrap_or_else(|| PathBuf::from(&def.regist))))
}

/// Why the process should end, sent to `main`.
pub type Exit = mpsc::UnboundedSender<i32>;

struct Events {
    shared: Arc<Shared>,
    notices: mpsc::UnboundedSender<Notice>,
    exit: Exit,
}

impl Events {
    fn set(&self, st: u8, text: String) {
        self.shared.lock().stream_state = (st, text);
        let _ = self.notices.send(Notice::State);
    }
}

impl EventSink for Events {
    fn on_event(&self, event: SessionEvent) {
        match event {
            SessionEvent::Waking => self.set(state::WAKING, String::new()),
            SessionEvent::Connecting => self.set(state::CONNECTING, String::new()),
            SessionEvent::Streaming { width, height, codec, hdr } => {
                let text = format!("{width}x{height} {codec:?}{}", if hdr { " HDR" } else { "" });
                eprintln!("rp-web: streaming {text}");
                self.set(state::STREAMING, text);
            }
            SessionEvent::Reconnecting => self.set(state::RECONNECTING, String::new()),
            SessionEvent::PasscodeNeeded { .. } => {
                let text = "the console asks for a login passcode, which the spike does not support".to_string();
                eprintln!("rp-web: {text}");
                self.set(state::ENDED, text);
                let _ = self.exit.send(1);
            }
            SessionEvent::Ended { error } => {
                let text = error.as_ref().map(|e| e.to_string()).unwrap_or_default();
                eprintln!("rp-web: session ended {text}");
                self.set(state::ENDED, text);
                let _ = self.exit.send(i32::from(error.is_some()));
            }
            _ => {}
        }
    }
}

/// Starts the session at once, before any browser connects.
pub fn start(opts: &PlayOpts, sink: ForwardSink, shared: Arc<Shared>, notices: mpsc::UnboundedSender<Notice>, exit: Exit) -> Result<Session, String> {
    let (host, regist_path) = resolve(opts)?;
    let regist = RegistFile::load(Path::new(&regist_path)).map_err(|_| "cannot read the regist file".to_string())?;
    let cfg = SessionConfig {
        host,
        regist_key: regist.regist_key,
        rp_key: regist.rp_key,
        height: opts.height,
        fps: opts.fps,
        hdr: false,
        codec_pref: opts.codec,
        bitrate_kbps: None,
        high_quality: false,
        microphone: false,
    };
    let events = Arc::new(Events { shared, notices, exit });
    eprintln!("rp-web: starting a session with {host}");
    Ok(Session::start_with(cfg, events, Box::new(sink), Tuning { no_audio: true, ..Tuning::default() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consoles_file() {
        let c = parse_consoles("# hi\n\ndefault a # the main one\na 10.0.0.1 /k/a#1.regist\nb 10.0.0.2 /k/my b.regist ps4\n").unwrap();
        assert_eq!(c.default.as_deref(), Some("a"));
        assert_eq!(c.entries[0], Entry { name: "a".into(), ip: "10.0.0.1".parse().unwrap(), regist: "/k/a#1.regist".into(), ps4: false });
        assert_eq!((c.entries[1].regist.as_str(), c.entries[1].ps4), ("/k/my b.regist", true));
        assert!(parse_consoles("a nope /k").is_err());
        assert!(parse_consoles("a 10.0.0.1").is_err());
    }
}
