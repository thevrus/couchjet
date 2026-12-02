//! `rp play <ip> <regist-file> [...]`: the live stream in a window (macOS only, video only).
//! `rp play --psn <console name> [...]`: the same with the console reached through PSN.
//!
//! A thin wrapper over rp-core: the main thread runs AppKit (`app_window`) and owns the
//! `CAMetalLayer`; a driver thread starts the rp-core session with a `VtMetalSink` on that
//! layer and waits for it to end. rp-core owns the network, decode and present threads.

#[cfg(not(target_os = "macos"))]
pub fn run(_ip: &str, _regist_path: &str, _rest: &[&str]) -> Result<(), String> {
    Err("rp play: macOS only".into())
}

#[cfg(not(target_os = "macos"))]
pub fn run_psn(_name: &str, _rest: &[&str]) -> Result<(), String> {
    Err("rp play: macOS only".into())
}

#[cfg(target_os = "macos")]
pub use mac::{run, run_psn};

#[cfg(target_os = "macos")]
mod mac {
    use crate::app_window;
    use crate::stream_cmd;
    use rp_core::{RegistFile, RemoteLink, Report, Session};
    use rp_media::SinkStats;
    use rp_media::apple::VtMetalSink;
    use std::net::IpAddr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::thread;

    pub fn run(ip: &str, regist_path: &str, rest: &[&str]) -> Result<(), String> {
        let ip: IpAddr = ip.parse().map_err(|e| format!("bad ip: {e}"))?;
        let regist = RegistFile::load(regist_path.as_ref())?;
        let opts = stream_cmd::parse_opts(rest, false)?;
        show(opts, None, move |sink, events, opts| {
            let cfg = stream_cmd::config(ip, &regist, opts);
            Session::start_with(cfg, events, Box::new(sink), stream_cmd::tuning(opts, play_report()))
        })
    }

    /// The console is found and reached through PSN before the window opens: that takes a
    /// few seconds, and what goes wrong there is said in the terminal.
    pub fn run_psn(name: &str, rest: &[&str]) -> Result<(), String> {
        let opts = stream_cmd::parse_opts(rest, false)?;
        interrupt::install();
        let link = psn_link(name)?;
        show(opts, Some(&interrupt::HIT), move |sink, events, opts| {
            // The keys come from the console during the session; none are stored.
            let cfg = stream_cmd::config_with_keys(IpAddr::V4(*link.peer.ip()), [0; 16], [0; 16], opts);
            Session::start_remote(cfg, link, events, Box::new(sink), stream_cmd::tuning(opts, play_report()))
        })
    }

    /// A PSN session with the console named `name` and the first hole punched. Prints no
    /// ids, tokens or addresses.
    fn psn_link(name: &str) -> Result<RemoteLink, String> {
        let hint = |e: rp_psn::Error| match e {
            rp_psn::Error::NotSignedIn | rp_psn::Error::SignInExpired => format!("{e}\nRun `rp psn login`."),
            e => e.to_string(),
        };
        let consoles = rp_psn::Account::keychain().consoles().map_err(hint)?;
        let console = consoles
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("No PS5 named \"{name}\" is linked to this account. `rp psn consoles` lists them."))?;
        if !console.remote_play {
            return Err(format!("Remote Play is off on {}. Turn it on in the PS5's settings.", console.name));
        }
        eprintln!("asking PSN for a session with {}", console.name);
        let mut remote = rp_psn::Account::keychain().remote(console).map_err(hint)?;
        eprintln!("finding a path to the console");
        let punched = remote.punch(&interrupt::HIT).map_err(hint)?;
        let secret = remote.regist_secret();
        eprintln!("path found ({}); connecting", if punched.same_network { "home network" } else { "over the internet" });
        Ok(RemoteLink {
            ctrl: punched.socket,
            peer: punched.peer,
            custom_data1: secret.custom_data1,
            data1: secret.data1,
            data2: secret.data2,
            account_id: secret.account_id,
            // Owns the PSN session: it is left when the play session drops this.
            punch_data: Box::new(move |stop| remote.punch(stop).map(|p| p.socket).map_err(|e| e.to_string())),
        })
    }

    /// Ctrl-C during `rp play --psn`. Killed outright, the process would leave its PSN
    /// session open on Sony's side; instead the first Ctrl-C asks for a normal stop, which
    /// leaves the session. A second one ends the process the usual way.
    mod interrupt {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

        pub(super) static HIT: AtomicBool = AtomicBool::new(false);

        /// Only async-signal-safe work: an atomic store and `signal`.
        extern "C" fn on_sigint(_: libc::c_int) {
            HIT.store(true, Relaxed);
            // SAFETY: `signal` with a valid signal number and the default disposition.
            unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
        }

        pub(super) fn install() {
            let handler = on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t;
            // SAFETY: `on_sigint` is a valid handler for the life of the process.
            unsafe { libc::signal(libc::SIGINT, handler) };
        }
    }

    /// The window, with the session `start` makes drawing into it. Setting `interrupted`
    /// quits like Cmd+Q.
    fn show(
        opts: stream_cmd::Opts,
        interrupted: Option<&'static AtomicBool>,
        start: impl FnOnce(VtMetalSink, Arc<stream_cmd::CliEvents>, &stream_cmd::Opts) -> Session + Send + 'static,
    ) -> Result<(), String> {
        let window = app_window::Window::new()?;
        // SAFETY: `layer_ptr` is the window's live CAMetalLayer; the sink retains it.
        let sink = unsafe { VtMetalSink::with_layer(window.layer_ptr()) }.map_err(|e| format!("video sink: {e}"))?;

        let quit = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let driver = {
            let (quit, done) = (quit.clone(), done.clone());
            thread::Builder::new()
                .name("rp-play".into())
                .spawn(move || {
                    let (events, rx) = stream_cmd::events();
                    let session = start(sink, events, &opts);
                    let r = stream_cmd::drive(&session, &rx, opts.seconds, &quit);
                    done.store(true, Relaxed);
                    r
                })
                .map_err(|e| format!("spawn: {e}"))?
        };
        if let Some(interrupted) = interrupted {
            let (quit, done) = (quit.clone(), done.clone());
            // The handler can only set a flag; this carries it to the session.
            let _ = thread::Builder::new().name("rp-interrupt".into()).spawn(move || {
                while !done.load(Relaxed) {
                    if interrupted.load(Relaxed) {
                        eprintln!("interrupted; stopping (Ctrl-C again to quit at once)");
                        quit.store(true, Relaxed);
                        break;
                    }
                    thread::sleep(std::time::Duration::from_millis(100));
                }
            });
        }
        window.run(quit, done);
        driver.join().map_err(|_| "driver thread panicked".to_string())?
    }

    /// The per-second play line, `first_frame_ms` once, and the totals at the end.
    fn play_report() -> rp_core::ReportHook {
        let mut prev = SinkStats::default();
        let (mut late0, mut pool0, mut gated0, mut idr0) = (0, 0, 0, 0);
        let mut first_shown = false;
        Box::new(move |r: &Report| {
            if !first_shown && let Some(ms) = r.first_presented_ms {
                eprintln!("first_frame_ms {ms:.1} (stream connected -> first frame presented)");
                first_shown = true;
            }
            let s = r.sink;
            if r.last {
                eprintln!(
                    "play done: submitted {} decoded {} presented {} decode_errors {} dropped late {} pool {} gated {} sink {} \
                     input_buffers {} frame_copies {} {}x{} {}  idr-req {}",
                    s.frames_submitted,
                    s.frames_decoded,
                    s.frames_presented,
                    s.decode_errors,
                    r.dropped_late,
                    r.dropped_pool,
                    r.dropped_gated,
                    s.frames_dropped,
                    s.input_buffers,
                    s.frame_copies,
                    s.width,
                    s.height,
                    s.pixel_format_fourcc().iter().collect::<String>(),
                    r.idr_requests,
                );
                return;
            }
            let d = s.since(&prev);
            prev = s;
            let delta = |v: u64, p: &mut u64| {
                let d = v - *p;
                *p = v;
                d
            };
            let late = delta(r.dropped_late, &mut late0);
            let pool = delta(r.dropped_pool, &mut pool0);
            let gated = delta(r.dropped_gated, &mut gated0);
            let idr = delta(r.idr_requests, &mut idr0);
            let ms = |us: u64| us as f64 / 1000.0;
            eprintln!(
                "net {:>3} fps  decoded {:>3}  presented {:>3}  dropped late {} pool {} gated {} idr-wait {} decoder {} no-drawable {}  \
                 errors {}  arrival->presented {:.1} ms  decode {:.2} ms  glass {:.1} ms  lost {}  {:.2} Mbps  idr-req {}",
                r.net.frames,
                d.frames_decoded,
                d.frames_presented,
                late,
                pool,
                gated,
                d.dropped_waiting_idr,
                d.dropped_by_decoder,
                d.dropped_no_drawable,
                d.decode_errors,
                ms(d.avg_total_us()),
                ms(d.avg_decode_us()),
                ms(d.avg_glass_us()),
                r.net.lost,
                r.net.av_bytes as f64 * 8.0 / 1e6,
                idr,
            );
        })
    }
}
