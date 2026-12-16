//! Writes a whole file so a reader sees the old bytes or the new ones, never half. The data
//! goes to a new temporary file next to the target (`<name>.<pid>.<random>.tmp`, `create_new`,
//! so never through a planted symlink), is synced, and is then moved into place. Only a
//! temporary file this call created is ever removed.

use std::collections::hash_map::RandomState;
use std::ffi::OsString;
use std::fs;
use std::hash::{BuildHasher as _, Hasher as _};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// What happens when something is already at the target path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    /// Rename over it. A symlink at the path is replaced, not followed.
    Replace,
    /// Fail with `ErrorKind::AlreadyExists`: the temporary file is hard-linked into place, which
    /// fails if the path appeared meanwhile.
    Keep,
}

/// `mode` is the unix permission for a new file (the umask still applies).
pub fn write(path: &Path, bytes: &[u8], existing: Existing, mode: u32) -> io::Result<()> {
    stage(path, bytes, mode)?.put(path, existing)
}

/// Writes and syncs the bytes in a temporary file beside `path`, without touching `path` yet:
/// [`Staged::put`] moves them into place, and dropping the `Staged` removes what is left.
pub fn stage(path: &Path, bytes: &[u8], mode: u32) -> io::Result<Staged> {
    let tmp = tmp_path(path);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, mode);
    #[cfg(not(unix))]
    let _ = mode;
    let mut f = opts.open(&tmp)?;
    let staged = Staged { tmp };
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(staged)
}

/// The new bytes of a file, durable in a temporary file of their own.
#[derive(Debug)]
pub struct Staged {
    tmp: PathBuf,
}

impl Staged {
    /// `path` is in the directory given to [`stage`]. After a failed `Keep`, another `path`
    /// may be tried.
    pub fn put(&self, path: &Path, existing: Existing) -> io::Result<()> {
        match existing {
            Existing::Replace => fs::rename(&self.tmp, path),
            Existing::Keep => match fs::hard_link(&self.tmp, path) {
                // exFAT, FAT and some network shares have no hard links. Rename while nothing is at
                // `path` yet (a file appearing in this gap is the only loss).
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists && fs::symlink_metadata(path).is_err() => {
                    fs::rename(&self.tmp, path)
                }
                r => r,
            },
        }
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        // After a rename the tmp name is gone, and remove_file then fails harmlessly.
        let _ = fs::remove_file(&self.tmp);
    }
}

/// A name no other run (or earlier write of this pid) has used: pid plus 64 random bits from std.
fn tmp_path(path: &Path) -> PathBuf {
    let rand = RandomState::new().build_hasher().finish();
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(format!(".{}.{rand:016x}.tmp", std::process::id()));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("rp-atomic-{}-{:x}", std::process::id(), RandomState::new().build_hasher().finish()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn keep_refuses_an_existing_file_and_replace_overwrites_it() {
        let d = dir();
        let p = d.join("out.jpg");
        write(&p, b"one", Existing::Keep, 0o666).unwrap();
        assert_eq!(write(&p, b"two", Existing::Keep, 0o666).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&p).unwrap(), b"one");
        write(&p, b"two", Existing::Replace, 0o666).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "no temporary file is left behind");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn replace_swaps_a_symlink_for_a_file_without_following_it() {
        let d = dir();
        let target = d.join("target");
        fs::write(&target, b"keep").unwrap();
        let link = d.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write(&link, b"new", Existing::Replace, 0o600).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(!fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        fs::remove_dir_all(&d).unwrap();
    }
}
