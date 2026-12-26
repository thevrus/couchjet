//! rp-web: the web client spike's agent (docs/web-client-plan.md). Runs a Remote Play session
//! (or a demo file) on this machine and forwards the encoded video to a browser over a WebRTC
//! DataChannel, without decoding it. The browser decodes and draws, reads a gamepad and
//! measures what it adds to delay.

mod clock;
mod demo;
mod http;
mod play;
mod rtc;
mod sink;
mod wire;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use tokio::sync::mpsc;

const USAGE: &str = "\
usage:
  rp-web --demo <file.h264> [options]
  rp-web play [--host <ip>] [--regist <file>] [--height 720] [--fps 60] [--codec h264|h265] [options]

options:
  --port <n>            HTTPS and WSS on all interfaces (8443)
  --http-port <n>       plain HTTP and WS on 127.0.0.1, 0 turns it off (8080)
  --udp-port <n>        the WebRTC socket (8444)
  --ip <addr>           LAN address to advertise and certify (detected)
  --player-dir <path>   the player's static files (web/player/dist in the repo)
  --expect-frames <n>   exit 0 once the browser reports n frames drawn with a synced clock
  --timeout <s>         with --expect-frames: exit 1 after this long

Trusted home LAN only. Anyone with the printed link controls the console. Never port-forward.";

enum Mode {
    Demo(PathBuf),
    Play(play::PlayOpts),
}

struct Args {
    mode: Mode,
    port: u16,
    http_port: u16,
    udp_port: u16,
    ip: Option<IpAddr>,
    player_dir: PathBuf,
    expect_frames: Option<u32>,
    timeout: Option<u64>,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut demo = None;
    let mut play = false;
    let mut p = play::PlayOpts { host: None, regist: None, height: 720, fps: 60, codec: rp_core::Codec::H264 };
    let mut a = Args {
        mode: Mode::Demo(PathBuf::new()),
        port: 8443,
        http_port: 8080,
        udp_port: 8444,
        ip: None,
        player_dir: PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/player/dist")),
        expect_frames: None,
        timeout: None,
    };
    let mut it = argv.iter();
    while let Some(arg) = it.next() {
        let mut val = |name: &str| it.next().cloned().ok_or(format!("{name} needs a value"));
        fn num<T: std::str::FromStr>(name: &str, v: String) -> Result<T, String> {
            v.parse().map_err(|_| format!("bad {name}: {v}"))
        }
        match arg.as_str() {
            "play" => play = true,
            "--demo" => demo = Some(PathBuf::from(val("--demo")?)),
            "--port" => a.port = num("--port", val("--port")?)?,
            "--http-port" => a.http_port = num("--http-port", val("--http-port")?)?,
            "--udp-port" => a.udp_port = num("--udp-port", val("--udp-port")?)?,
            "--ip" => a.ip = Some(num("--ip", val("--ip")?)?),
            "--player-dir" => a.player_dir = PathBuf::from(val("--player-dir")?),
            "--expect-frames" => a.expect_frames = Some(num("--expect-frames", val("--expect-frames")?)?),
            "--timeout" => a.timeout = Some(num("--timeout", val("--timeout")?)?),
            "--host" => p.host = Some(num("--host", val("--host")?)?),
            "--regist" => p.regist = Some(PathBuf::from(val("--regist")?)),
            "--height" => p.height = num("--height", val("--height")?)?,
            "--fps" => p.fps = num("--fps", val("--fps")?)?,
            "--codec" => {
                p.codec = match val("--codec")?.as_str() {
                    "h264" => rp_core::Codec::H264,
                    "h265" => rp_core::Codec::H265,
                    other => return Err(format!("bad --codec: {other} (h264 or h265)")),
                }
            }
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    a.mode = match (demo, play) {
        (Some(f), false) => Mode::Demo(f),
        (None, true) => {
            if !matches!(p.fps, 30 | 60) {
                return Err("--fps is 30 or 60".into());
            }
            Mode::Play(p)
        }
        _ => return Err("give either --demo <file> or play".into()),
    };
    Ok(a)
}

/// The primary LAN address: the source address the OS would use toward a public address.
/// Connecting a UDP socket sends nothing.
fn detect_lan_ip() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect(("192.0.2.1", 9)).ok()?;
    Some(s.local_addr().ok()?.ip()).filter(|ip| !ip.is_unspecified())
}

fn token() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("system random source");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_args(&argv) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("rp-web: {e}");
            }
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("rp-web: runtime: {e}");
            std::process::exit(1);
        }
    };
    let code = rt.block_on(run(args));
    // The session (if any) was stopped inside `run` and given time to say goodbye.
    rt.shutdown_timeout(Duration::from_millis(200));
    std::process::exit(code);
}

async fn run(args: Args) -> i32 {
    match serve(args).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("rp-web: {e}");
            1
        }
    }
}

async fn serve(args: Args) -> Result<i32, String> {
    clock::init();
    let lan = args.ip.or_else(detect_lan_ip);
    let token = token();

    // Load the demo before binding anything, so a bad file fails fast.
    let (fps, initial_state, demo) = match &args.mode {
        Mode::Demo(path) => {
            let d = demo::Demo::load(path)?;
            eprintln!("rp-web: demo {} access units, {} key frames, 60 fps, looping", d.frames(), d.key_frames());
            (60u8, wire::state::DEMO, Some(d))
        }
        Mode::Play(p) => (p.fps as u8, wire::state::CONNECTING, None),
    };
    let shared = sink::Shared::new(fps, initial_state);
    let (frame_tx, frame_rx) = mpsc::channel(sink::QUEUE_FRAMES);
    let (notice_tx, notice_rx) = mpsc::unbounded_channel();
    let (signal_tx, signal_rx) = mpsc::unbounded_channel();
    let (exit_tx, mut exit_rx) = mpsc::unbounded_channel::<i32>();
    let forward = sink::ForwardSink::new(shared.clone(), frame_tx, notice_tx.clone());

    let socket = rtc::bind(args.udp_port).await.map_err(|e| format!("bind udp {}: {e}", args.udp_port))?;
    let app = Arc::new(http::App { token: token.clone(), player_dir: args.player_dir.clone(), signals: signal_tx, next_peer: AtomicU64::new(1) });
    let https = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), args.port);
    let http = (args.http_port != 0).then(|| SocketAddr::new(Ipv4Addr::LOCALHOST.into(), args.http_port));
    http::serve_all(app, https, http, lan).await?;

    // Start the source. Frames submitted before a browser connects are counted as no-peer drops.
    // Controller target: the session in play, a log at most once a second in demo.
    let (session, controller): (Option<Arc<rp_core::Session>>, rtc::ControllerOut) = match &args.mode {
        Mode::Demo(_) => {
            let demo = demo.ok_or("demo not loaded")?;
            let exit = exit_tx.clone();
            std::thread::Builder::new()
                .name("rp-web-demo".into())
                .spawn(move || {
                    let mut sink = forward;
                    let e = demo.run(&mut sink);
                    eprintln!("rp-web: {e}");
                    let _ = exit.send(1);
                })
                .map_err(|e| format!("demo thread: {e}"))?;
            let mut last_log: Option<std::time::Instant> = None;
            let mut last: Option<wire::ControllerMsg> = None;
            (None, Box::new(move |m: &wire::ControllerMsg| {
                let changed = last.is_none_or(|l| wire::ControllerMsg { seq: l.seq, ..*m } != l);
                last = Some(*m);
                if changed && last_log.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                    last_log = Some(std::time::Instant::now());
                    eprintln!(
                        "rp-web: controller seq {} buttons {:#06x} left {},{} right {},{} l2 {} r2 {}",
                        m.seq, m.buttons, m.left_x, m.left_y, m.right_x, m.right_y, m.l2, m.r2
                    );
                }
            }))
        }
        Mode::Play(p) => {
            let s = Arc::new(play::start(p, forward, shared.clone(), notice_tx.clone(), exit_tx.clone())?);
            let target = s.clone();
            (Some(s), Box::new(move |m: &wire::ControllerMsg| target.set_controller(&m.state())))
        }
    };
    let expect = args.expect_frames.map(|frames| rtc::Expect { frames, exit: exit_tx.clone() });
    let task = rtc::RtcTask::new(socket, lan, shared.clone(), controller, expect);
    tokio::spawn(task.run(rtc::Inputs { signals: signal_rx, frames: frame_rx, notices: notice_rx }));

    let lan_host = lan.filter(|ip| !ip.is_loopback()).map(|ip| ip.to_string()).unwrap_or_else(|| "localhost".into());
    println!("https://{lan_host}:{}/?k={token}", args.port);
    if args.http_port != 0 {
        println!("http://localhost:{}/?k={token}", args.http_port);
    }
    eprintln!("rp-web: webrtc on udp {}, player files from {}", args.udp_port, args.player_dir.display());

    let timeout = async {
        match args.timeout.filter(|_| args.expect_frames.is_some()) {
            Some(s) => tokio::time::sleep(Duration::from_secs(s)).await,
            None => std::future::pending().await,
        }
    };
    let code = tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            eprintln!("rp-web: stopping");
            0
        }
        _ = terminate() => {
            eprintln!("rp-web: stopping (SIGTERM)");
            0
        }
        Some(code) = exit_rx.recv() => code,
        _ = timeout => {
            eprintln!("rp-web: timed out before {} frames were drawn", args.expect_frames.unwrap_or(0));
            1
        }
    };
    if let Some(s) = &session {
        s.stop();
    }
    // Let a last STATE reach the browser and the session say goodbye to the console.
    let linger = if session.is_some() { 500 } else { 100 };
    tokio::time::sleep(Duration::from_millis(linger)).await;
    Ok(code)
}

/// Resolves on SIGTERM, so a plain `kill` still stops the session cleanly.
async fn terminate() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut s) = signal(SignalKind::terminate()) {
            s.recv().await;
            return;
        }
    }
    std::future::pending::<()>().await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Result<Args, String> {
        parse_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn cli() {
        let a = args("--demo x.h264 --http-port 0 --expect-frames 120 --timeout 30").unwrap();
        assert!(matches!(a.mode, Mode::Demo(ref f) if f == &PathBuf::from("x.h264")));
        assert_eq!((a.port, a.http_port, a.udp_port, a.expect_frames, a.timeout), (8443, 0, 8444, Some(120), Some(30)));
        let a = args("play --host 10.0.0.2 --fps 30 --codec h265").unwrap();
        let Mode::Play(p) = a.mode else { panic!("not play") };
        assert_eq!((p.host, p.fps, p.height, p.codec), (Some("10.0.0.2".parse().unwrap()), 30, 720, rp_core::Codec::H265));
        assert!(args("").is_err());
        assert!(args("play --demo x").is_err());
        assert!(args("play --fps 45").is_err());
        assert!(args("--demo").is_err());
    }

    #[test]
    fn token_is_32_hex() {
        let t = token();
        assert_eq!(t.len(), 32);
        assert!(t.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    }
}
