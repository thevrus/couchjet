//! The `.regist` key file: pairing writes it, `rp play`/`rp stream` and the apps read it.
//! One `key value` line per field (`target`, `nickname`, `mac`, `rp-regist-key`, `rp-key`),
//! keys as hex. `Debug` never shows key bytes. The files live in [`config_dir`], one per
//! console, named `<mac>.regist`.

use rp_proto::discovery::same_console_name;
use rp_proto::regist::RegistResult;
use rp_proto::target::Target;
use rp_sys::atomic_file::{self, Existing};
use std::fmt;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, PartialEq, Eq)]
pub struct RegistFile {
    /// The console generation the pairing was made for; `None` when the file names none (or one
    /// this build does not know).
    pub target: Option<Target>,
    /// The console's name at pairing time; may contain spaces.
    pub nickname: Option<String>,
    /// The console's MAC as hex without separators, the form its discovery host-id uses.
    /// Pairing writes lowercase; a read keeps the file's case.
    pub mac: Option<String>,
    pub regist_key: [u8; 16],
    pub rp_key: [u8; 16],
}

impl fmt::Debug for RegistFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistFile")
            .field("target", &self.target)
            .field("nickname", &self.nickname)
            .field("mac", &self.mac)
            .field("regist_key", &"<redacted>")
            .field("rp_key", &"<redacted>")
            .finish()
    }
}

/// Every field of a file, keys or not. A field's last line wins.
#[derive(Default)]
struct Fields {
    target: Option<Target>,
    nickname: Option<String>,
    mac: Option<String>,
    regist_key: Option<[u8; 16]>,
    rp_key: Option<[u8; 16]>,
}

impl Fields {
    /// The key is the line's first word, after any indent; the value is the rest of the line,
    /// trimmed (a nickname keeps its inner spaces), or for the two keys the next word only.
    fn parse(text: &str) -> Fields {
        let mut f = Fields::default();
        for line in text.lines() {
            let Some((key, value)) = line.trim_start().split_once(char::is_whitespace) else { continue };
            let value = value.trim();
            let text = (!value.is_empty()).then(|| value.to_owned());
            match key {
                "target" => f.target = target_from_text(value),
                "nickname" => f.nickname = text,
                "mac" => f.mac = text,
                "rp-regist-key" => f.regist_key = value.split_whitespace().next().and_then(parse_hex16),
                "rp-key" => f.rp_key = value.split_whitespace().next().and_then(parse_hex16),
                _ => {}
            }
        }
        f
    }
}

fn parse_hex16(v: &str) -> Option<[u8; 16]> {
    if v.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(v.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// How the file writes each [`Target`]. Stored data: a name here never changes, whatever the
/// enum's variants are called.
const TARGETS: [(Target, &str); 6] = [
    (Target::Ps4Unknown, "Ps4Unknown"),
    (Target::Ps4_8, "Ps4_8"),
    (Target::Ps4_9, "Ps4_9"),
    (Target::Ps4_10, "Ps4_10"),
    (Target::Ps5Unknown, "Ps5Unknown"),
    (Target::Ps5_1, "Ps5_1"),
];

/// The file's name for `t`, e.g. `Ps5_1`.
pub fn target_text(t: Target) -> &'static str {
    TARGETS.iter().find(|(x, _)| *x == t).map_or("", |(_, s)| s)
}

fn target_from_text(s: &str) -> Option<Target> {
    TARGETS.iter().find(|(_, x)| *x == s).map(|(t, _)| *t)
}

/// `$XDG_CONFIG_HOME/rp`, else `$HOME/.config/rp`: where `rp` keeps its pairings and its console
/// list. The Apple app keeps its pairings in `~/.config/rp` too (`Pairing.swift`).
pub fn config_dir() -> Option<PathBuf> {
    config_dir_from(std::env::var_os("XDG_CONFIG_HOME"), std::env::var_os("HOME"))
}

/// [`config_dir`] from the two variables' values.
fn config_dir_from(xdg: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    match xdg.filter(|x| !x.is_empty()) {
        Some(x) => Some(PathBuf::from(x).join("rp")),
        None => home.filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join(".config").join("rp")),
    }
}

/// Why [`RegistFile::save_new_pairing`] did not save the pairing in place. Either way the keys
/// went to a side file when that could be written (`aside`): keys a console handed out are
/// never dropped.
#[derive(Debug)]
pub enum SaveError {
    /// A pairing for the same console (MAC) or name is already there, or the folder could not
    /// be read to tell. It is left as it is.
    AlreadyPaired { aside: io::Result<PathBuf> },
    /// The pairing could not be written in place.
    NotSaved { error: io::Error, aside: io::Result<PathBuf> },
}

/// Whether a new pairing may replace one already saved for the same console.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    /// The same console's older files are moved to `.bak` ([`RegistFile::save`]).
    Replace,
    /// A pairing for the same console or name stops the save ([`SaveError::AlreadyPaired`]).
    Keep,
}

/// Lowercase hex, two digits per byte: the `.regist` text form of a key or MAC.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl RegistFile {
    /// What a registration returned, in the form pairing saves: the target, the nickname, the
    /// MAC as lowercase hex, and both keys.
    pub fn from_result(r: &RegistResult) -> RegistFile {
        RegistFile {
            target: Some(r.target),
            nickname: Some(r.server_nickname.clone()),
            mac: Some(hex(&r.server_mac)),
            regist_key: r.rp_regist_key,
            rp_key: r.rp_key,
        }
    }

    /// The `.regist` files in `dir` that are already a pairing for this console: the file
    /// [`Self::save`] would write to, and any whose `mac` (any case) or `nickname`
    /// ([`same_console_name`]) matches. Files are read for those two lines only, keys or not. A missing
    /// `dir` has none.
    pub fn existing(dir: &Path, mac: Option<&str>, nickname: Option<&str>) -> io::Result<Vec<PathBuf>> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let (mac, nickname) = (mac.filter(|s| !s.is_empty()), nickname.filter(|s| !s.is_empty()));
        let mut found = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if !path.extension().is_some_and(|e| e == "regist") {
                continue;
            }
            let named_for_mac = mac.is_some_and(|m| path.file_stem().is_some_and(|s| s.eq_ignore_ascii_case(m)));
            let f = fs::read_to_string(&path).map(|t| Fields::parse(&t)).unwrap_or_default();
            let same_mac = matches!((mac, f.mac.as_deref()), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b));
            let same_name = matches!((nickname, f.nickname.as_deref()), (Some(a), Some(b)) if same_console_name(a, b));
            if named_for_mac || same_mac || same_name {
                found.push(path);
            }
        }
        found.sort();
        Ok(found)
    }

    /// Both keys must be there as 32 hex digits; the other fields are optional.
    pub fn parse(text: &str) -> Result<RegistFile, &'static str> {
        let f = Fields::parse(text);
        Ok(RegistFile {
            regist_key: f.regist_key.ok_or("missing/invalid rp-regist-key")?,
            rp_key: f.rp_key.ok_or("missing/invalid rp-key")?,
            target: f.target,
            nickname: f.nickname,
            mac: f.mac,
        })
    }

    /// The file at `path`. The error names the path or the bad field, never a key.
    pub fn load(path: &Path) -> Result<RegistFile, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        RegistFile::parse(&text).map_err(|e| format!("regist file: {e}"))
    }

    /// The keys for a console found by discovery: the file in `dir` whose `mac` matches
    /// `host_id` (any case); else, only when either side has no MAC, the file whose `nickname`
    /// is `name` ([`same_console_name`]). Files that don't parse are skipped; files are tried in name order.
    pub fn find(dir: &Path, host_id: Option<&str>, name: &str) -> Option<RegistFile> {
        let mut paths: Vec<PathBuf> = fs::read_dir(dir)
            .ok()?
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "regist"))
            .collect();
        paths.sort();
        let files: Vec<RegistFile> =
            paths.iter().filter_map(|p| RegistFile::parse(&fs::read_to_string(p).ok()?).ok()).collect();
        if let Some(id) = host_id
            && let Some(i) = files.iter().position(|f| f.mac.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(id)))
        {
            return files.into_iter().nth(i);
        }
        // By name only where a MAC can't decide: two consoles may share a name.
        files.into_iter().find(|f| (host_id.is_none() || f.mac.is_none()) && f.nickname.as_deref().is_some_and(|n| same_console_name(n, name)))
    }

    /// One `key value` per line, keys as lowercase hex.
    pub fn to_text(&self) -> String {
        // Newlines in a console nickname would break the format.
        let nickname = self.nickname.as_deref().unwrap_or_default().replace(['\n', '\r'], " ");
        format!(
            "target {}\nnickname {}\nmac {}\nrp-regist-key {}\nrp-key {}\n",
            self.target.map_or("", target_text),
            nickname,
            self.mac.as_deref().unwrap_or_default(),
            hex(&self.regist_key),
            hex(&self.rp_key)
        )
    }

    /// Saves as `<dir>/<mac>.regist` (mode 0600 in a 0700 directory on Unix). Writes the new
    /// keys durably first, then moves every older file for this console aside (so readers find
    /// only the new keys), then puts the new file in place. Nothing is ever overwritten or
    /// deleted: a failure at any step leaves the old files or a backup of them. `mac` is required and must be hex: it becomes the file name.
    pub fn save(&self, dir: &Path) -> io::Result<PathBuf> {
        let mac = self.file_mac()?;
        create_private_dir(dir)?;
        let path = dir.join(format!("{mac}.regist"));
        let staged = atomic_file::stage(&path, self.to_text().as_bytes(), 0o600)?;
        for entry in fs::read_dir(dir)? {
            let old = entry?.path();
            if old.extension().is_some_and(|e| e == "regist") && mac_of(&old).is_some_and(|m| m.eq_ignore_ascii_case(mac)) {
                move_to_backup(&old)?;
            }
        }
        // Whatever still holds the target name (no or another `mac` line, unreadable) is kept too.
        if fs::symlink_metadata(&path).is_ok() {
            move_to_backup(&path)?;
        }
        staged.put(&path, Existing::Replace)?;
        Ok(path)
    }

    /// Saves beside the pairings without touching any: `<dir>/<mac>.regist.new` (or `.new2`,
    /// `.new3`...), created new with mode 0600, so keys that cannot go in place yet are kept.
    /// Readers look only at `.regist` files, so this is not used until renamed.
    pub fn save_aside(&self, dir: &Path) -> io::Result<PathBuf> {
        let mac = self.file_mac()?;
        create_private_dir(dir)?;
        let first = dir.join(format!("{mac}.regist.new"));
        let staged = atomic_file::stage(&first, self.to_text().as_bytes(), 0o600)?;
        for n in 1u32.. {
            let path = if n == 1 { first.clone() } else { dir.join(format!("{mac}.regist.new{n}")) };
            match staged.put(&path, Existing::Keep) {
                Ok(()) => return Ok(path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        unreachable!("u32 side file names exhausted")
    }

    /// Whether a pairing named `name` is saved in `dir` (see [`Self::existing`]): checked
    /// before registering, which adds this device on the console.
    pub fn name_taken(dir: &Path, name: &str) -> io::Result<bool> {
        Ok(!Self::existing(dir, None, Some(name))?.is_empty())
    }

    /// Saves a pairing just made, by the one policy every front end uses. With
    /// [`Saved::Keep`], a pairing already in `dir` for the same MAC or nickname (or a folder that
    /// cannot be read) is left alone. When the pairing cannot go in place, the keys go to a side
    /// file ([`Self::save_aside`]).
    pub fn save_new_pairing(&self, dir: &Path, saved: Saved) -> Result<PathBuf, SaveError> {
        let clash = saved == Saved::Keep
            && Self::existing(dir, self.mac.as_deref(), self.nickname.as_deref()).map_or(true, |f| !f.is_empty());
        if clash {
            return Err(SaveError::AlreadyPaired { aside: self.save_aside(dir) });
        }
        self.save(dir).map_err(|error| SaveError::NotSaved { error, aside: self.save_aside(dir) })
    }

    /// The `mac`, checked to be hex: it becomes a file name.
    fn file_mac(&self) -> io::Result<&str> {
        let mac = self.mac.as_deref().filter(|m| !m.is_empty() && m.bytes().all(|b| b.is_ascii_hexdigit()));
        mac.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a .regist file needs the console's mac in hex"))
    }
}

/// The `mac` line of a `.regist` file, if any, keys or not.
fn mac_of(path: &Path) -> Option<String> {
    Fields::parse(&fs::read_to_string(path).ok()?).mac
}

/// Moves `path` to `path.bak` (or `.bak2`, `.bak3`...). Hard-linking refuses an existing name,
/// so a backup that appears meanwhile is never clobbered.
fn move_to_backup(path: &Path) -> io::Result<()> {
    for n in 1u32.. {
        let mut bak = path.as_os_str().to_owned();
        bak.push(if n == 1 { ".bak".to_owned() } else { format!(".bak{n}") });
        match fs::hard_link(path, &bak) {
            Ok(()) => return fs::remove_file(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!("u32 backup names exhausted")
}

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

    fn regist(mac: &str, key: u8) -> RegistFile {
        RegistFile {
            target: Some(Target::Ps5_1),
            nickname: Some("Living\nRoom".into()),
            mac: Some(mac.into()),
            regist_key: [key; 16],
            rp_key: [key + 1; 16],
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rp-core-regist-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn keys(k: u8) -> String {
        format!("rp-regist-key {}\nrp-key {}\n", hex(&[k; 16]), hex(&[k + 1; 16]))
    }

    #[test]
    fn text_is_the_pairing_format() {
        let t = regist("aabbccddeeff", 0xab).to_text();
        let want = format!(
            "target Ps5_1\nnickname Living Room\nmac aabbccddeeff\nrp-regist-key {}\nrp-key {}\n",
            "ab".repeat(16),
            "ac".repeat(16)
        );
        assert_eq!(t, want);
        let back = RegistFile::parse(&t).unwrap();
        assert_eq!(back.nickname.as_deref(), Some("Living Room"));
        assert_eq!((back.regist_key, back.rp_key), ([0xab; 16], [0xac; 16]));
    }

    /// What the old rp-cli reader (whitespace words) and Swift reader (split at the first
    /// space, value trimmed) each accepted.
    #[test]
    fn accepts_both_old_readers_inputs() {
        let cli = format!("  rp-regist-key\t{}  trailing\r\nrp-key {}\r\n", hex(&[1; 16]), hex(&[2; 16]));
        let f = RegistFile::parse(&cli).unwrap();
        assert_eq!((f.regist_key, f.rp_key), ([1; 16], [2; 16]));
        assert_eq!(f.mac, None);

        let swift = format!("nickname  My  PS5 \nmac AABBCCDDEEFF\nrp-regist-key {}\nrp-key {}\n", "07".repeat(16), "AB".repeat(16));
        let f = RegistFile::parse(&swift).unwrap();
        assert_eq!(f.nickname.as_deref(), Some("My  PS5"));
        assert_eq!(f.mac.as_deref(), Some("AABBCCDDEEFF"));
        assert_eq!((f.regist_key, f.rp_key), ([7; 16], [0xab; 16]));
    }

    #[test]
    fn config_dir_prefers_xdg() {
        let o = |s: &str| Some(OsString::from(s));
        assert_eq!(config_dir_from(o("/x"), o("/h")), Some(PathBuf::from("/x/rp")));
        assert_eq!(config_dir_from(o(""), o("/h")), Some(PathBuf::from("/h/.config/rp")));
        assert_eq!(config_dir_from(None, None), None);
    }

    #[test]
    fn every_target_reads_back_as_written() {
        for (t, text) in TARGETS {
            assert_eq!(target_text(t), text);
            let f = RegistFile { target: Some(t), ..regist("aabbccddeeff", 1) };
            assert_eq!(RegistFile::parse(&f.to_text()).unwrap().target, Some(t));
        }
        assert_eq!(target_from_text("Ps6"), None);
    }

    #[test]
    fn needs_both_keys() {
        assert_eq!(RegistFile::parse("rp-key 00").unwrap_err(), "missing/invalid rp-regist-key");
        let one = format!("rp-regist-key {}\n", hex(&[1; 16]));
        assert_eq!(RegistFile::parse(&one).unwrap_err(), "missing/invalid rp-key");
        // The last line of a field wins, valid or not.
        let later_bad = format!("{}rp-key nope\n", keys(1));
        assert!(RegistFile::parse(&later_bad).is_err());
    }

    #[test]
    fn debug_hides_keys() {
        let text = format!("{:?}", regist("aabbccddeeff", 0xab));
        assert!(text.contains("<redacted>"));
        assert!(!text.contains("171") && !text.contains("172"), "{text}");
    }

    #[test]
    fn find_by_mac_then_by_name() {
        let dir = temp_dir("find");
        fs::write(dir.join("a.regist"), format!("nickname Den\n{}", keys(1))).unwrap();
        fs::write(dir.join("b.regist"), format!("nickname Living Room\nmac AABBCCDDEEFF\n{}", keys(2))).unwrap();
        fs::write(dir.join("c.regist"), format!("nickname Living Room\n{}", keys(3))).unwrap();
        fs::write(dir.join("d.regist"), "nickname Broken\nmac 001122334455\n").unwrap();
        fs::write(dir.join("e.txt"), format!("nickname Den\n{}", keys(4))).unwrap();

        let key = |id: Option<&str>, name: &str| RegistFile::find(&dir, id, name).map(|f| f.regist_key[0]);
        assert_eq!(key(Some("aabbccddeeff"), "Anything"), Some(2), "MAC wins, any case");
        assert_eq!(key(Some("aabbccddeeff"), "Den"), Some(2));
        // No MAC match: only files without a MAC can match by name.
        assert_eq!(key(Some("ffffffffffff"), "Living Room"), Some(3));
        assert_eq!(key(Some("ffffffffffff"), "Den"), Some(1));
        // No host-id: any file by name, in name order.
        assert_eq!(key(None, "Living Room"), Some(2));
        assert_eq!(key(Some("001122334455"), "Broken"), None, "a file without keys is skipped");
        assert_eq!(key(None, "Nobody"), None);
        assert_eq!(RegistFile::find(&dir.join("missing"), None, "Den"), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_backs_up_same_console_and_keeps_others() {
        let dir = temp_dir("save");
        fs::write(dir.join("Old Name.regist"), "nickname Old Name\nmac AABBCCDDEEFF\n").unwrap();
        fs::write(dir.join("Other.regist"), "mac 001122334455\n").unwrap();

        let first = regist("aabbccddeeff", 1).save(&dir).unwrap();
        assert_eq!(first, dir.join("aabbccddeeff.regist"));
        assert!(dir.join("Old Name.regist.bak").exists());
        assert!(dir.join("Other.regist").exists());

        // Pairing again moves the first result aside too, without clobbering the first backup.
        regist("aabbccddeeff", 2).save(&dir).unwrap();
        assert!(dir.join("aabbccddeeff.regist.bak").exists());
        assert!(dir.join("Old Name.regist.bak").exists());
        assert_eq!(fs::read_to_string(&first).unwrap(), regist("aabbccddeeff", 2).to_text());
        assert!(!dir.join(".aabbccddeeff.regist.tmp").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&first).unwrap().permissions().mode() & 0o777, 0o600);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_needs_a_mac() {
        let dir = temp_dir("nomac");
        let f = RegistFile { mac: None, ..regist("x", 1) };
        assert_eq!(f.save(&dir).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_refuses_a_mac_that_could_leave_the_directory() {
        let dir = temp_dir("badmac");
        for mac in ["", "../aabbcc", "aa/bb"] {
            assert_eq!(regist(mac, 1).save(&dir).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn backup_never_clobbers() {
        let dir = temp_dir("bak");
        let p = dir.join("x.regist");
        fs::write(&p, "new").unwrap();
        fs::write(dir.join("x.regist.bak"), "first").unwrap();
        move_to_backup(&p).unwrap();
        assert!(!p.exists());
        assert_eq!(fs::read_to_string(dir.join("x.regist.bak")).unwrap(), "first");
        assert_eq!(fs::read_to_string(dir.join("x.regist.bak2")).unwrap(), "new");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_keeps_a_file_holding_the_name_without_a_matching_mac() {
        let dir = temp_dir("squat");
        fs::write(dir.join("aabbccddeeff.regist"), "hand-written, no mac line\n").unwrap();
        let path = regist("aabbccddeeff", 3).save(&dir).unwrap();
        assert_eq!(fs::read_to_string(dir.join("aabbccddeeff.regist.bak")).unwrap(), "hand-written, no mac line\n");
        assert!(fs::read_to_string(path).unwrap().contains(&"03".repeat(16)));
        fs::remove_dir_all(&dir).unwrap();
    }

    fn result() -> RegistResult {
        RegistResult {
            target: rp_proto::target::Target::Ps5_1,
            ap_ssid: "ssid".into(),
            ap_bssid: "bssid".into(),
            ap_key: "apkey".into(),
            ap_name: "ap".into(),
            server_mac: [0xAA, 0xBB, 0xCC, 0x0D, 0x0E, 0x0F],
            server_nickname: "Living Room".into(),
            rp_regist_key: [0x11; 16],
            rp_key_type: 2,
            rp_key: [0x22; 16],
        }
    }

    #[test]
    fn from_result_fills_every_field() {
        let f = RegistFile::from_result(&result());
        assert_eq!(
            f,
            RegistFile {
                target: Some(Target::Ps5_1),
                nickname: Some("Living Room".into()),
                mac: Some("aabbcc0d0e0f".into()),
                regist_key: [0x11; 16],
                rp_key: [0x22; 16],
            }
        );
        // What it writes is what `rp play` reads back.
        assert_eq!(RegistFile::parse(&f.to_text()).unwrap(), f);
    }

    #[test]
    fn save_aside_never_clobbers_and_is_private() {
        let dir = temp_dir("aside");
        fs::write(dir.join("aabbccddeeff.regist"), "old\n").unwrap();
        let first = regist("aabbccddeeff", 1).save_aside(&dir).unwrap();
        let second = regist("aabbccddeeff", 2).save_aside(&dir).unwrap();
        assert_eq!(first, dir.join("aabbccddeeff.regist.new"));
        assert_eq!(second, dir.join("aabbccddeeff.regist.new2"));
        assert_eq!(fs::read_to_string(dir.join("aabbccddeeff.regist")).unwrap(), "old\n");
        assert_eq!(RegistFile::load(&first).unwrap().regist_key, [1; 16]);
        assert_eq!(RegistFile::load(&second).unwrap().regist_key, [2; 16]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&first).unwrap().permissions().mode() & 0o777, 0o600);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn existing_finds_the_same_console_by_mac_name_or_file_name() {
        let dir = temp_dir("existing");
        let none = |mac, name| RegistFile::existing(&dir, mac, name).unwrap();
        assert!(none(Some("aabbccddeeff"), Some("Den")).is_empty(), "empty directory");
        fs::write(dir.join("by-mac.regist"), format!("nickname Other\nmac AABBCCDDEEFF\n{}", keys(1))).unwrap();
        fs::write(dir.join("by-name.regist"), "nickname den\nmac 001122334455\n").unwrap();
        fs::write(dir.join("112233445566.regist"), "no lines this reads\n").unwrap();
        fs::write(dir.join("unrelated.regist"), format!("nickname Attic\nmac 999999999999\n{}", keys(2))).unwrap();
        fs::write(dir.join("den.regist.bak"), "nickname Den\n").unwrap();

        let names = |mac, name| -> Vec<String> {
            none(mac, name).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
        };
        assert_eq!(names(Some("aabbccddeeff"), None), ["by-mac.regist"]);
        assert_eq!(names(None, Some("Den")), ["by-name.regist"], "name, any ASCII case; .bak is not a pairing");
        assert_eq!(names(Some("112233445566"), Some("Nobody")), ["112233445566.regist"], "the file save would replace");
        assert!(names(Some("ffffffffffff"), Some("Nobody")).is_empty());
        assert!(names(Some(""), Some("")).is_empty(), "empty values match nothing");
        assert!(RegistFile::existing(&dir.join("missing"), Some("aabbccddeeff"), Some("Den")).unwrap().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn new_pairing_saves_in_place_when_nothing_is_paired_yet() {
        let dir = temp_dir("newpair-clean");
        let pairing = regist("aabbccddeeff", 1);
        let path = pairing.save_new_pairing(&dir, Saved::Keep).unwrap();
        assert_eq!(path, dir.join("aabbccddeeff.regist"));
        assert_eq!(RegistFile::load(&path).unwrap(), RegistFile::parse(&pairing.to_text()).unwrap());
        assert!(!dir.join("aabbccddeeff.regist.new").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// With [`Saved::Keep`], a pairing already there for the same console stands, and the
    /// keys the console just handed out go to the side file instead of replacing it.
    #[test]
    fn new_pairing_kept_aside_when_already_paired() {
        let dir = temp_dir("newpair-kept");
        regist("aabbccddeeff", 1).save(&dir).unwrap();
        match regist("aabbccddeeff", 2).save_new_pairing(&dir, Saved::Keep) {
            Err(SaveError::AlreadyPaired { aside }) => {
                let aside = aside.unwrap();
                assert_eq!(aside, dir.join("aabbccddeeff.regist.new"));
                assert_eq!(RegistFile::load(&aside).unwrap().regist_key, [2; 16]);
            }
            other => panic!("want AlreadyPaired, got {other:?}"),
        }
        assert_eq!(RegistFile::load(&dir.join("aabbccddeeff.regist")).unwrap().regist_key, [1; 16], "the pairing already there is untouched");
        assert!(!dir.join("aabbccddeeff.regist.bak").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// When the pairing cannot be written in place, the keys still go to the side file.
    #[test]
    fn new_pairing_kept_aside_when_saving_in_place_fails() {
        let dir = temp_dir("newpair-fail");
        // A directory where the .regist file belongs: save() cannot move it aside.
        fs::create_dir(dir.join("aabbccddeeff.regist")).unwrap();
        match regist("aabbccddeeff", 2).save_new_pairing(&dir, Saved::Replace) {
            Err(SaveError::NotSaved { aside, .. }) => {
                let aside = aside.unwrap();
                assert_eq!(aside, dir.join("aabbccddeeff.regist.new"));
                assert_eq!(RegistFile::load(&aside).unwrap().regist_key, [2; 16]);
            }
            other => panic!("want NotSaved, got {other:?}"),
        }
        assert!(dir.join("aabbccddeeff.regist").is_dir());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A MAC that cannot name a file fails both ways; the failure is reported, not hidden.
    #[test]
    fn new_pairing_reports_when_neither_way_can_keep_the_keys() {
        let dir = temp_dir("newpair-lost");
        match regist("not-hex!", 1).save_new_pairing(&dir, Saved::Replace) {
            Err(SaveError::NotSaved { aside, .. }) => assert!(aside.is_err()),
            other => panic!("want NotSaved, got {other:?}"),
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
