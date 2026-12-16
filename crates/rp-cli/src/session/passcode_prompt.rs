//! The console's login passcode for `rp play` / `rp stream`: read from stdin on a detached
//! thread (the event loop keeps polling quit and `Ended`), without echo on a terminal. The
//! typed line is zeroed after use and never printed.

use std::io::BufRead;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

const ASK: &str = "Type the console's 4-digit login passcode and press Return:";
const NOT_FOUR_DIGITS: &str = "The passcode is 4 digits (0-9).";

pub(crate) fn is_passcode(s: &str) -> bool {
    s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit())
}

/// What to do with one typed line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Sent; wait for the console.
    Sent,
    /// Not 4 digits: say why and read another line.
    AskAgain(&'static str),
    /// The session refused it (ended, or not asking any more): stop reading.
    GiveUp(String),
}

/// Checks the line locally, then hands it to `submit`. Zeroes the line either way.
pub(crate) fn handle_line<E: std::fmt::Display>(line: String, submit: impl FnOnce(&str) -> Result<(), E>) -> Step {
    let step = {
        let p = line.trim_end_matches(['\r', '\n']);
        if !is_passcode(p) {
            Step::AskAgain(NOT_FOUR_DIGITS)
        } else {
            match submit(p) {
                Ok(()) => Step::Sent,
                Err(e) => Step::GiveUp(e.to_string()),
            }
        }
    };
    zero(line);
    step
}

fn zero(s: String) {
    let mut b = s.into_bytes();
    b.fill(0);
    std::hint::black_box(&b);
}

/// One prompt per console request; at most one stdin read outstanding.
#[derive(Default)]
pub(crate) struct Prompt {
    /// Requests carry "echo was turned off" so the reader can end the hidden line.
    reader: Option<(Sender<bool>, Receiver<Option<String>>)>,
    /// A read was requested and has not answered yet.
    reading: bool,
}

impl Prompt {
    /// The console asked (again).
    pub(crate) fn ask(&mut self, wrong: bool) {
        if wrong {
            eprintln!("The console refused that passcode.");
        }
        if !self.reading {
            self.read();
        }
    }

    fn read(&mut self) {
        eprintln!("{ASK}");
        let (req, _) = self.reader.get_or_insert_with(spawn_reader);
        // Here, not on the reader: once Drop has restored echo, nothing turns it off again.
        let hidden = echo::off();
        // A reader that has gone (stdin closed) leaves the console to time out.
        self.reading = req.send(hidden).is_ok();
        if !self.reading {
            echo::restore();
        }
    }

    /// Call often from the event loop; never blocks.
    pub(crate) fn poll<E: std::fmt::Display>(&mut self, submit: impl FnOnce(&str) -> Result<(), E>) {
        let Some((_, lines)) = &self.reader else { return };
        let line = match lines.try_recv() {
            Ok(Some(l)) => l,
            Ok(None) | Err(TryRecvError::Disconnected) => {
                self.reading = false;
                return;
            }
            Err(TryRecvError::Empty) => return,
        };
        self.reading = false;
        match handle_line(line, submit) {
            Step::Sent => {}
            Step::AskAgain(why) => {
                eprintln!("{why}");
                self.read();
            }
            Step::GiveUp(why) => eprintln!("{why}"),
        }
    }
}

impl Drop for Prompt {
    /// The reader may still be blocked with echo off: give the terminal back.
    fn drop(&mut self) {
        echo::restore();
    }
}

/// Reads one line per request. Detached: it may stay blocked in `read_line` after the session.
fn spawn_reader() -> (Sender<bool>, Receiver<Option<String>>) {
    let (req_tx, req_rx) = mpsc::channel::<bool>();
    let (line_tx, line_rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("rp-passcode".into()).spawn(move || {
        for hidden in req_rx {
            let mut line = String::new();
            let r = std::io::stdin().lock().read_line(&mut line);
            echo::restore();
            if hidden {
                eprintln!(); // the Return was not echoed
            }
            match r {
                Ok(n) if n > 0 => {
                    if let Err(mpsc::SendError(Some(l))) = line_tx.send(Some(line)) {
                        zero(l);
                        return;
                    }
                }
                _ => {
                    let _ = line_tx.send(None);
                    return;
                }
            }
        }
    });
    if spawned.is_err() {
        eprintln!("cannot read the passcode from stdin");
    }
    (req_tx, line_rx)
}

/// Terminal echo for stdin. The original settings are kept once and put back by `restore`
/// (idempotent, any thread). While echo is off, SIGINT, SIGTERM and SIGHUP put the settings
/// back before the default action runs, so Ctrl-C at the prompt leaves a working terminal.
#[cfg(unix)]
mod echo {
    use std::cell::UnsafeCell;
    use std::sync::Mutex;

    /// The settings to restore; `Some` exactly while echo is off and the handlers are in.
    static SAVED: Mutex<Option<Hidden>> = Mutex::new(None);

    struct Hidden {
        original: libc::termios,
        /// Dispositions replaced by `on_signal`, per `SIGNALS` entry (None: left alone).
        previous: [Option<libc::sighandler_t>; 3],
    }

    const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

    /// The handler's copy of the original settings. Written only under `SAVED`'s lock while no
    /// handler is installed; read only by the handler. Not behind the mutex: a handler must not
    /// lock.
    struct SignalCopy(UnsafeCell<std::mem::MaybeUninit<libc::termios>>);
    // SAFETY: see the type's comment; writes and handler reads never overlap.
    unsafe impl Sync for SignalCopy {}
    static SIGNAL_COPY: SignalCopy = SignalCopy(UnsafeCell::new(std::mem::MaybeUninit::uninit()));

    /// Only async-signal-safe calls (POSIX signal-safety list: tcsetattr, signal, raise).
    extern "C" fn on_signal(sig: libc::c_int) {
        // SAFETY: SIGNAL_COPY was fully written before this handler was installed.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, (*SIGNAL_COPY.0.get()).as_ptr());
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }

    /// Echo off if stdin is a terminal; true if it was turned off.
    pub(super) fn off() -> bool {
        let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: plain termios and signal calls on fd 0 with properly sized, initialised structs.
        unsafe {
            if libc::isatty(libc::STDIN_FILENO) != 1 {
                return false;
            }
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut t) != 0 {
                return false;
            }
            if saved.is_none() {
                (*SIGNAL_COPY.0.get()).write(t);
                let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
                let mut previous = [None; 3];
                for (i, &sig) in SIGNALS.iter().enumerate() {
                    let old = libc::signal(sig, handler);
                    if old == libc::SIG_IGN {
                        // Ignored on purpose (nohup): keep it that way.
                        libc::signal(sig, libc::SIG_IGN);
                    } else if old != libc::SIG_ERR {
                        previous[i] = Some(old);
                    }
                }
                *saved = Some(Hidden { original: t, previous });
            }
            let mut quiet = t;
            quiet.c_lflag &= !libc::ECHO;
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &quiet) != 0 {
                drop(saved);
                restore();
                return false;
            }
        }
        true
    }

    pub(super) fn restore() {
        let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = saved.take() {
            // SAFETY: `original` came from tcgetattr on the same fd; `previous` from signal().
            // Settings first: a signal landing in between restores the same settings again.
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &h.original);
                for (&sig, prev) in SIGNALS.iter().zip(h.previous) {
                    if let Some(p) = prev {
                        libc::signal(sig, p);
                    }
                }
            }
        }
    }
}

#[cfg(not(unix))]
mod echo {
    pub(super) fn off() -> bool {
        false
    }
    pub(super) fn restore() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Child side of a pty harness (see the fc-passcode commit): only runs with RP_ECHO_HARNESS=1 on a
    /// pty. Turns echo off, says READY, then waits to be signalled.
    #[test]
    #[ignore]
    fn echo_child_for_pty_harness() {
        if std::env::var_os("RP_ECHO_HARNESS").is_none() {
            return;
        }
        assert!(echo::off(), "stdin is not a terminal");
        eprintln!("READY");
        std::thread::sleep(std::time::Duration::from_secs(10));
        echo::restore();
    }

    #[test]
    fn four_ascii_digits_only() {
        assert!(is_passcode("0429"));
        for bad in ["", "123", "12345", "12a4", " 123", "１２３４", "12\n4"] {
            assert!(!is_passcode(bad), "{bad:?}");
        }
    }

    #[test]
    fn bad_input_asks_again_without_submitting() {
        let step = handle_line("12x4\n".into(), |_| -> Result<(), String> { panic!("must not submit") });
        assert_eq!(step, Step::AskAgain(NOT_FOUR_DIGITS));
    }

    #[test]
    fn good_input_is_submitted_without_the_newline() {
        let mut got = String::new();
        let step = handle_line("0429\r\n".into(), |p| -> Result<(), String> {
            got = p.to_owned();
            Ok(())
        });
        assert_eq!((step, got.as_str()), (Step::Sent, "0429"));
    }

    #[test]
    fn a_refusal_stops_the_prompt() {
        // The session ended or stopped asking: no endless "not asking" loop.
        let step = handle_line("0429\n".into(), |_| Err("The console is not asking for a passcode."));
        assert_eq!(step, Step::GiveUp("The console is not asking for a passcode.".into()));
    }
}
