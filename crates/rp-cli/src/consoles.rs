//! Named consoles: `<config dir>/consoles`, one `name ip regist-file [ps4]` per line, plus a
//! `default name` line and `#` comments. The config directory also holds pairing keys, so
//! this module only ever creates or replaces the `consoles` file (through a uniquely named
//! `consoles.<pid>.<random>.tmp`), creates `consoles.lock` to serialize writers, never reads
//! another file there, and never opens a regist file at all.

use rp_proto::target::Console;
use std::ffi::OsString;
use std::fs;
use rp_sys::atomic_file::{self, Existing};
use std::io::{self, Read as _};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

const FILE: &str = "consoles";
const LOCK: &str = "consoles.lock";
/// A consoles file is a few short lines. Anything bigger is not one.
const MAX_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub ip: IpAddr,
    pub regist: String,
    pub console: Console,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Consoles {
    pub default: Option<String>,
    pub entries: Vec<Entry>,
}

/// A name must survive the line format and never be mistaken for an address or an option.
pub fn check_name(name: &str) -> Result<(), String> {
    let bad = name.is_empty()
        || name == "default"
        || name.starts_with('-')
        || name.contains('#')
        || name.chars().any(|c| c.is_whitespace() || c.is_control())
        || name.parse::<IpAddr>().is_ok();
    if bad { Err(format!("bad console name {name:?} (no spaces, not an address, not `default`)")) } else { Ok(()) }
}

/// For a console being saved now: also not a partial address, which the address-first forms
/// read as such, and not a word `reserved` holds (what other commands read before a console
/// name, a button or an output file). Names already in the file still load (`check_name`), and
/// those commands refuse to guess when one collides.
pub fn check_new_name(name: &str, reserved: impl Fn(&str) -> bool) -> Result<(), String> {
    check_name(name)?;
    if name.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Err(format!("bad console name {name:?} (digits and dots only reads as an address)"));
    }
    if reserved(name) {
        return Err(format!("bad console name {name:?} (it reads as a button or a .jpg/.jpeg file name)"));
    }
    Ok(())
}

impl Consoles {
    pub fn parse(text: &str) -> Result<Consoles, String> {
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
            check_name(name).map_err(|_| bad("bad console name"))?;
            let ip = ip.parse().map_err(|_| bad("bad ip"))?;
            let (regist, console) = match rest.rsplit_once(char::is_whitespace) {
                Some((path, "ps4")) if !path.trim().is_empty() => (path.trim(), Console::Ps4),
                _ => (rest, Console::Ps5),
            };
            if regist.is_empty() {
                return Err(bad("missing regist file"));
            }
            c.entries.push(Entry { name: name.to_string(), ip, regist: regist.to_string(), console });
        }
        if let Some(d) = &c.default
            && c.get(d).is_none()
        {
            return Err("consoles file: the default names a console that is not listed".into());
        }
        Ok(c)
    }

    pub fn to_text(&self) -> String {
        let mut s = String::from("# Saved consoles for `rp`. Written by `rp use`. Holds paths only, no keys.\n");
        if let Some(d) = &self.default {
            s.push_str(&format!("default {d}\n"));
        }
        for e in &self.entries {
            s.push_str(&format!("{} {} {}{}\n", e.name, e.ip, e.regist, if e.console == Console::Ps4 { " ps4" } else { "" }));
        }
        s
    }

    pub fn get(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    pub fn default_entry(&self) -> Option<&Entry> {
        self.get(self.default.as_deref()?)
    }

    /// Replaces the entry of the same name in place, or appends.
    pub fn upsert(&mut self, e: Entry) {
        match self.entries.iter_mut().find(|x| x.name == e.name) {
            Some(x) => *x = e,
            None => self.entries.push(e),
        }
    }

    /// False when no console has that name.
    pub fn set_default(&mut self, name: &str) -> bool {
        let found = self.get(name).is_some();
        if found {
            self.default = Some(name.to_string());
        }
        found
    }
}

/// A trailing ` # note` or a whole-line comment. A `#` inside a word stays.
fn strip_comment(line: &str) -> &str {
    if line.trim_start().starts_with('#') {
        return "";
    }
    match line.find(" #").or_else(|| line.find("\t#")) {
        Some(i) => &line[..i],
        None => line,
    }
}

/// `$XDG_CONFIG_HOME/rp`, else `$HOME/.config/rp`. The Apple app keeps its pairings in
/// `~/.config/rp` (`Pairing.swift`), and rp-core takes the directory as an argument.
pub fn config_dir_from(xdg: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    match xdg.filter(|x| !x.is_empty()) {
        Some(x) => Some(PathBuf::from(x).join("rp")),
        None => home.filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join(".config").join("rp")),
    }
}

pub fn config_dir() -> Result<PathBuf, String> {
    config_dir_from(std::env::var_os("XDG_CONFIG_HOME"), std::env::var_os("HOME"))
        .ok_or_else(|| "cannot find the config directory (HOME is not set)".to_string())
}

/// No file yet is an empty list. A file over 64 KiB is refused without reading the rest.
pub fn load(dir: &Path) -> Result<Consoles, String> {
    let path = dir.join(FILE);
    let f = match fs::File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Consoles::default()),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    let mut bytes = Vec::new();
    f.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| format!("read {}: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("{} is over {} KiB: that is not a consoles file", path.display(), MAX_BYTES / 1024));
    }
    let text = String::from_utf8(bytes).map_err(|_| format!("{} is not text", path.display()))?;
    Consoles::parse(&text)
}

/// Holds an exclusive `flock` on `consoles.lock` until dropped (closing the file releases it).
#[derive(Debug)]
struct Lock(#[allow(dead_code)] fs::File);

/// Blocks until no other `rp` holds the lock. The lock file is created 0600 and opened with
/// `O_NOFOLLOW`, so a symlink in its place is refused. Not unix: no lock, nothing to hold.
fn lock(dir: &Path) -> io::Result<Lock> {
    create_private_dir(dir)?;
    let mut opts = fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let f = opts.open(dir.join(LOCK))?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd as _;
        loop {
            // flock(2): blocks for LOCK_EX, returns -1 with errno set (EINTR when a signal woke it).
            // SAFETY: the fd is open for the whole call because `f` outlives it.
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } == 0 {
                break;
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }
    Ok(Lock(f))
}

/// Load, change and save under the lock, so concurrent `rp use` runs cannot lose each other's
/// consoles. Nothing is saved when `f` fails.
pub fn modify<T, E: From<String>>(dir: &Path, f: impl FnOnce(&mut Consoles) -> Result<T, E>) -> Result<T, E> {
    let _lock = lock(dir).map_err(|e| E::from(format!("lock consoles: {e}")))?;
    let mut all = load(dir)?;
    let out = f(&mut all)?;
    save(dir, &all).map_err(|e| E::from(format!("save consoles: {e}")))?;
    Ok(out)
}

/// Replaces `consoles` through `atomic_file` (a new 0600 temporary file, then a rename).
/// Callers that read first go through `modify`, which holds the lock.
fn save(dir: &Path, c: &Consoles) -> io::Result<()> {
    create_private_dir(dir)?;
    atomic_file::write(&dir.join(FILE), c.to_text().as_bytes(), Existing::Replace, 0o600)
}

/// Mode 0700 for a directory made here. An existing directory keeps its permissions.
#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Consoles {
        let mut c = Consoles::default();
        c.upsert(Entry { name: "den".into(), ip: "10.0.0.7".parse().unwrap(), regist: "/keys/my den.regist".into(), console: Console::Ps5 });
        c.upsert(Entry { name: "attic".into(), ip: "10.0.0.8".parse().unwrap(), regist: "/keys/attic.regist".into(), console: Console::Ps4 });
        c.set_default("attic");
        c
    }

    #[test]
    fn new_names_cannot_be_reserved_words() {
        let reserved = |n: &str| n == "cross";
        assert!(check_new_name("cross", reserved).is_err());
        assert!(check_new_name("den", reserved).is_ok());
        // An existing file with such a name still loads.
        assert!(Consoles::parse("cross 10.0.0.7 /k/r\n").is_ok());
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rp-cli-consoles-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn text_roundtrip() {
        let c = sample();
        assert_eq!(Consoles::parse(&c.to_text()).unwrap(), c);
    }

    #[test]
    fn parses_comments_and_blank_lines() {
        let c = Consoles::parse("# hi\n\ndefault a # the main one\na 10.0.0.1 /k/a#1.regist # note\n  b 10.0.0.2 /k/b ps4\n").unwrap();
        assert_eq!(c.default.as_deref(), Some("a"));
        assert_eq!(c.entries[0].regist, "/k/a#1.regist");
        assert!(c.entries[1].console == Console::Ps4 && c.entries[1].regist == "/k/b");
    }

    #[test]
    fn rejects_bad_lines_without_echoing_them() {
        for t in ["a notanip /f\n", "a 10.0.0.1\n", "10.0.0.1 10.0.0.2 /f\n", "default x\n"] {
            let e = Consoles::parse(t).unwrap_err();
            assert!(!e.contains("/f"), "{e}");
        }
        assert!(check_name("default").is_err() && check_name("-x").is_err() && check_name("a b").is_err());
        assert!(check_name("den").is_ok());
    }

    #[test]
    fn upsert_keeps_order_and_default_switches() {
        let mut c = sample();
        c.upsert(Entry { name: "den".into(), ip: "10.0.0.9".parse().unwrap(), regist: "/n".into(), console: Console::Ps5 });
        assert_eq!(c.entries[0].ip.to_string(), "10.0.0.9");
        assert_eq!(c.entries.len(), 2);
        assert!(c.set_default("den") && !c.set_default("nope"));
        assert_eq!(c.default_entry().unwrap().name, "den");
    }

    #[test]
    fn config_dir_prefers_xdg() {
        let o = |s: &str| Some(OsString::from(s));
        assert_eq!(config_dir_from(o("/x"), o("/h")), Some(PathBuf::from("/x/rp")));
        assert_eq!(config_dir_from(o(""), o("/h")), Some(PathBuf::from("/h/.config/rp")));
        assert_eq!(config_dir_from(None, None), None);
    }

    #[test]
    fn save_is_atomic_and_leaves_other_files_alone() {
        let dir = temp("save");
        let key = dir.join("den.regist");
        fs::write(&key, "rp-key not-a-real-key\n").unwrap();
        assert_eq!(load(&dir).unwrap(), Consoles::default());
        save(&dir, &sample()).unwrap();
        assert_eq!(load(&dir).unwrap(), sample());
        assert_eq!(fs::read_to_string(&key).unwrap(), "rp-key not-a-real-key\n");
        let mut names: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["consoles", "den.regist"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn saved_file_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp("mode");
        // A file of an old run, with loose permissions, is neither used nor removed.
        fs::write(dir.join("consoles.tmp"), "old").unwrap();
        fs::set_permissions(dir.join("consoles.tmp"), fs::Permissions::from_mode(0o644)).unwrap();
        save(&dir, &sample()).unwrap();
        assert_eq!(fs::metadata(dir.join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(dir.join("consoles.tmp")).unwrap(), "old");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_tmp_is_not_written_through() {
        let dir = temp("symlink");
        let key = dir.join("den.regist");
        fs::write(&key, "rp-key not-a-real-key\n").unwrap();
        std::os::unix::fs::symlink(&key, dir.join("consoles.tmp")).unwrap();
        save(&dir, &sample()).unwrap();
        assert_eq!(fs::read_to_string(&key).unwrap(), "rp-key not-a-real-key\n");
        let meta = fs::symlink_metadata(dir.join(FILE)).unwrap();
        assert!(meta.is_file() && !meta.file_type().is_symlink());
        assert_eq!(load(&dir).unwrap(), sample());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_new_config_dir_is_private_and_an_old_one_is_left_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = temp("dirmode");
        let fresh = base.join("a").join("rp");
        save(&fresh, &sample()).unwrap();
        assert_eq!(fs::metadata(&fresh).unwrap().permissions().mode() & 0o777, 0o700);
        let old = base.join("old");
        fs::create_dir(&old).unwrap();
        fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
        save(&old, &sample()).unwrap();
        assert_eq!(fs::metadata(&old).unwrap().permissions().mode() & 0o777, 0o755);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn concurrent_writers_all_survive() {
        let dir = temp("threads");
        let names: Vec<String> = (0..16).map(|i| format!("box{i}")).collect();
        std::thread::scope(|s| {
            for n in &names {
                let dir = &dir;
                s.spawn(move || {
                    modify::<_, String>(dir, |all| {
                        all.upsert(Entry { name: n.clone(), ip: "10.0.0.7".parse().unwrap(), regist: format!("/k/{n}"), console: Console::Ps5 });
                        all.set_default(n);
                        Ok(())
                    })
                    .unwrap();
                });
            }
        });
        let all = load(&dir).unwrap();
        for n in &names {
            assert!(all.get(n).is_some(), "{n} was lost");
        }
        assert_eq!(all.entries.len(), names.len());
        let mut left: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["consoles", "consoles.lock"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_change_saves_nothing() {
        let dir = temp("nochange");
        assert_eq!(modify::<(), String>(&dir, |_| Err("no".into())), Err("no".into()));
        assert!(!dir.join(FILE).exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_lock_file_is_private_and_a_symlink_there_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp("lockmode");
        modify::<(), String>(&dir, |_| Ok(())).unwrap();
        assert_eq!(fs::metadata(dir.join(LOCK)).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_file(dir.join(LOCK)).unwrap();
        let key = dir.join("den.regist");
        fs::write(&key, "rp-key not-a-real-key\n").unwrap();
        std::os::unix::fs::symlink(&key, dir.join(LOCK)).unwrap();
        assert!(modify::<(), String>(&dir, |_| Ok(())).is_err());
        assert_eq!(fs::read_to_string(&key).unwrap(), "rp-key not-a-real-key\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_over_64_kib_is_refused() {
        let dir = temp("big");
        fs::write(dir.join(FILE), format!("# {}\n", "x".repeat(70_000))).unwrap();
        let e = load(&dir).unwrap_err();
        assert!(e.contains("64 KiB") && !e.contains("xxxx"), "{e}");
        fs::write(dir.join(FILE), "# ok\n").unwrap();
        assert!(load(&dir).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn new_names_cannot_be_digits_and_dots() {
        for bad in ["10", "10.0", "1.2.3", "...", "0"] {
            assert!(check_new_name(bad, |_| false).is_err(), "{bad}");
        }
        assert!(check_new_name("ps5", |_| false).is_ok() && check_new_name("1a", |_| false).is_ok());
        assert!(Consoles::parse("10 10.0.0.7 /k/r\n").is_ok());
    }
}
