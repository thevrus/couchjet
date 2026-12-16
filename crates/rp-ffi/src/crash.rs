//! The last engine panic, kept in a file for the app's diagnostics report. Release builds abort
//! on panic (workspace `panic = "abort"`), so nothing else outlives the process: the OS crash
//! report shows where it stopped, but not the panic message. Nothing is sent anywhere.

use std::panic::{self, PanicHookInfo};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

static PATH: OnceLock<PathBuf> = OnceLock::new();

/// One recorded panic, as [`keep_panics`] wrote it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PanicRecord {
    /// Unix seconds.
    pub at: u64,
    pub thread: String,
    pub location: String,
    pub message: String,
}

/// The last panic `keep_panics` recorded, read back from its file, or `None` when no panic was
/// recorded (or `keep_panics` was never called). The format is Rust's to keep: the app never
/// parses the file itself.
#[uniffi::export]
pub fn last_panic() -> Option<PanicRecord> {
    let text = std::fs::read_to_string(PATH.get()?).ok()?;
    let mut record = PanicRecord { at: 0, thread: String::new(), location: String::new(), message: String::new() };
    let mut seen = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        match key {
            "at" => {
                record.at = value.parse().unwrap_or(0);
                seen = true;
            }
            "thread" => record.thread = value.to_owned(),
            "location" => record.location = value.to_owned(),
            "message" => record.message = value.to_owned(),
            _ => {}
        }
    }
    seen.then_some(record)
}

/// From now on a panic in the engine overwrites `path` with a few `key=value` lines (`at`, Unix
/// seconds; `thread`; `location`; `message`) before the process ends. [`last_panic`] reads it
/// back, and the next panic replaces it. A build that unwinds (tests, a debug build) records
/// a panic the app survived too. Only the first call counts.
#[uniffi::export]
pub fn keep_panics(path: String) {
    if PATH.set(PathBuf::from(path)).is_err() {
        return;
    }
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if let Some(path) = PATH.get() {
            let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let thread = std::thread::current();
            let _ = std::fs::write(path, describe(info, thread.name().unwrap_or("unnamed"), at));
        }
        previous(info);
    }));
}

fn describe(info: &PanicHookInfo<'_>, thread: &str, at: u64) -> String {
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(no message)");
    let location = info.location().map_or_else(|| "unknown".to_owned(), |l| format!("{}:{}", short(l.file()), l.line()));
    // One line per key: a message with newlines stays on its line.
    format!("at={at}\nthread={thread}\nlocation={location}\nmessage={}\n", message.replace('\n', " | "))
}

/// The last three path parts: a dependency's source sits under the builder's home folder
/// (`/Users/<name>/.cargo/registry/...`), and the name has no place in a report.
fn short(file: &str) -> String {
    let parts: Vec<&str> = file.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    parts[parts.len().saturating_sub(3)..].join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn short_drops_the_home_folder() {
        assert_eq!(short("/Users/someone/.cargo/registry/src/index/foo-1.0/src/lib.rs"), "foo-1.0/src/lib.rs");
        assert_eq!(short("crates/rp-core/src/engine.rs"), "rp-core/src/engine.rs");
        assert_eq!(short("lib.rs"), "lib.rs");
    }

    #[test]
    fn describe_names_message_thread_and_place() {
        // The hook is process-wide: catch only this test's panic, by its thread name.
        static SEEN: Mutex<String> = Mutex::new(String::new());
        let previous = panic::take_hook();
        panic::set_hook(Box::new(|info| {
            if std::thread::current().name() == Some("crash-describe") {
                *SEEN.lock().unwrap() = describe(info, "engine", 7);
            }
        }));
        let result = std::thread::Builder::new()
            .name("crash-describe".into())
            .spawn(|| panic!("bad frame {}\nsecond line", 3))
            .unwrap()
            .join();
        panic::set_hook(previous);
        assert!(result.is_err());
        let text = SEEN.lock().unwrap().clone();
        assert!(text.starts_with("at=7\nthread=engine\nlocation=rp-ffi/src/crash.rs:"), "{text}");
        assert!(text.ends_with("message=bad frame 3 | second line\n"), "{text}");
    }
}
