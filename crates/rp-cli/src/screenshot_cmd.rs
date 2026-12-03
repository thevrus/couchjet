//! `rp screenshot [name|ip regist-file] <out.jpg> [--wait-ms N] [--force]`: a headless session, the first
//! decoded picture saved as a JPEG, the session closed. The picture is the decoder's newest
//! frame (`LastFrame::jpeg` in rp-media, the same still the app saves), SDR sRGB, longest side
//! at most 1920 px. It shows the game's picture, so keep it local.

use crate::args::Fail;
use crate::headless;
use serde_json::{Value, json};
use std::net::IpAddr;
use std::time::Duration;

const DEFAULT_WAIT_MS: u64 = 10_000;
const MAX_WAIT_MS: u64 = 60_000;

#[derive(Debug, PartialEq, Eq)]
pub struct Opts<'a> {
    pub out: &'a str,
    pub wait_ms: u64,
    /// Replace `out` when it exists. Without it an existing file is refused.
    pub force: bool,
}

pub fn is_out_path(a: &str) -> bool {
    let a = a.to_ascii_lowercase();
    a.ends_with(".jpg") || a.ends_with(".jpeg")
}

/// Only a `.jpg` / `.jpeg` path, so the output can never name a pairing file by mistake.
pub fn parse<'a>(rest: &[&'a str]) -> Result<Opts<'a>, Fail> {
    let mut out = None;
    let mut wait_ms = DEFAULT_WAIT_MS;
    let mut force = false;
    let mut it = rest.iter();
    while let Some(&a) = it.next() {
        match a {
            "--wait-ms" => {
                let v = it.next().ok_or_else(|| Fail::usage("--wait-ms: missing value"))?;
                wait_ms = v.parse().map_err(|e| Fail::usage(format!("--wait-ms: {e}")))?;
                if wait_ms > MAX_WAIT_MS {
                    return Err(Fail::usage(format!("--wait-ms: at most {MAX_WAIT_MS}")));
                }
            }
            "--force" => force = true,
            f if f.starts_with('-') => return Err(Fail::usage(format!("unknown flag {f}"))),
            p if out.is_none() => out = Some(p),
            _ => return Err(Fail::usage("one output file only")),
        }
    }
    let out = out.ok_or_else(|| Fail::usage("missing <out.jpg>"))?;
    if !is_out_path(out) {
        return Err(Fail::usage(format!("{out}: the output file must end in .jpg or .jpeg")));
    }
    Ok(Opts { out, wait_ms, force })
}

/// Refuses an output path that is a symbolic link, or that exists when `force` is off. Run
/// before a session starts so a refused path costs no connection. Exit 2.
pub fn check_out(path: &str, force: bool) -> Result<(), Fail> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(Fail::usage(format!("{path} is a symbolic link: choose a plain file path"))),
        Ok(_) if !force => Err(Fail::usage(format!("{path} already exists: choose another file, or pass --force to replace it"))),
        _ => Ok(()),
    }
}

/// Writes `bytes` to `path` without following a symlink at `path`: a symlink there is refused,
/// and the data goes to a new temporary file (`create_new`, so never through a planted link).
/// With `force` the temporary file is renamed over `path`. Without it, it is hard-linked into
/// place, which fails if `path` appeared meanwhile, so nothing is replaced by accident. On a
/// file system without hard links it falls back to a rename while `path` is still free. Only
/// a temporary file this call created is removed.
pub fn write_file(path: &str, bytes: &[u8], force: bool) -> Result<(), String> {
    use std::io::Write;
    use std::hash::{BuildHasher as _, Hasher as _};
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!("{path} is a symbolic link: choose a plain file path"));
    }
    let rand = std::collections::hash_map::RandomState::new().build_hasher().finish();
    let tmp = format!("{path}.{}.{rand:016x}.tmp", std::process::id());
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|e| format!("write {path}: {e}"))?;
    let put = f.write_all(bytes).and_then(|()| f.flush()).and_then(|()| {
        if force {
            std::fs::rename(&tmp, path)
        } else {
            match std::fs::hard_link(&tmp, path) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    Err(std::io::Error::new(e.kind(), "it already exists (pass --force to replace it)"))
                }
                // exFAT, FAT and some network shares have no hard links. Keep the picture: rename
                // when nothing is at `path` yet (a file appearing in this gap is the only loss).
                Err(_) if std::fs::symlink_metadata(path).is_err() => std::fs::rename(&tmp, path),
                r => r,
            }
        }
    });
    drop(f);
    // After a successful rename the tmp name is gone, and remove_file then fails harmlessly.
    let _ = std::fs::remove_file(&tmp);
    put.map_err(|e| format!("write {path}: {e}"))
}

/// Width and height from a JPEG's start-of-frame marker.
pub fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            return None;
        }
        let m = b[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let s = b.get(i + 5..i + 9)?;
            return Some((u16::from_be_bytes([s[2], s[3]]) as u32, u16::from_be_bytes([s[0], s[1]]) as u32));
        }
        i += 2 + len;
    }
    None
}

pub fn result_json(path: &str, size: Option<(u32, u32)>, app: Option<&str>) -> Value {
    json!({
        "path": path,
        "width": size.map(|s| s.0),
        "height": size.map(|s| s.1),
        "app": app,
    })
}

pub fn run(ip: IpAddr, regist: &str, o: &Opts, json: bool) -> Result<(), Fail> {
    if !cfg!(target_os = "macos") {
        return Err("screenshot needs macOS".to_string().into());
    }
    check_out(o.out, o.force)?;
    let h = headless::open(ip, regist)?;
    let shot = h.still(Duration::from_millis(o.wait_ms));
    let app = h.app.clone();
    h.close();
    let jpeg = shot?;
    write_file(o.out, &jpeg, o.force)?;
    let size = jpeg_size(&jpeg);
    if json {
        println!("{}", result_json(o.out, size, app.as_deref()));
    } else if let Some((w, h)) = size {
        eprintln!("wrote {} ({w}x{h})", o.out);
    } else {
        eprintln!("wrote {}", o.out);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_out_path_and_wait() {
        assert_eq!(parse(&["a.jpg"]), Ok(Opts { out: "a.jpg", wait_ms: 10_000, force: false }));
        assert_eq!(parse(&["--wait-ms", "2500", "A.JPEG", "--force"]), Ok(Opts { out: "A.JPEG", wait_ms: 2500, force: true }));
        for bad in [&[][..], &["a.png"], &["a.jpg", "b.jpg"], &["a.jpg", "--wait-ms"], &["a.jpg", "--wait-ms", "x"], &["a.jpg", "--fps", "1"]] {
            assert_eq!(parse(bad).unwrap_err().code, 2, "{bad:?}");
        }
    }

    #[test]
    fn size_comes_from_the_frame_header() {
        // SOI, APP0 (len 4), SOF0 (len 11): 8 bit, 1080 high, 1920 wide.
        let b = [0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0, 0xFF, 0xC0, 0, 11, 8, 0x04, 0x38, 0x07, 0x80, 1, 1, 0x11, 0];
        assert_eq!(jpeg_size(&b), Some((1920, 1080)));
        assert_eq!(jpeg_size(&b[..10]), None);
        assert_eq!(jpeg_size(&[]), None);
    }

    #[test]
    fn wait_is_capped() {
        assert!(parse(&["a.jpg", "--wait-ms", "60000"]).is_ok());
        assert_eq!(parse(&["a.jpg", "--wait-ms", "60001"]).unwrap_err().code, 2);
    }

    #[test]
    #[cfg(unix)]
    fn writes_a_plain_file_and_refuses_a_symlink() {
        let dir = std::env::temp_dir().join(format!("rp-cli-shot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("a.jpg");
        let out = out.to_str().unwrap();
        write_file(out, b"one", false).unwrap();
        assert_eq!(std::fs::read(out).unwrap(), b"one");
        // An existing file is refused, early and at write time, and left as it was.
        assert_eq!(check_out(out, false).unwrap_err().code, 2);
        assert!(check_out(out, true).is_ok());
        assert!(write_file(out, b"two", false).unwrap_err().contains("--force"));
        assert_eq!(std::fs::read(out).unwrap(), b"one");
        write_file(out, b"two", true).unwrap();
        assert_eq!(std::fs::read(out).unwrap(), b"two");
        // No temporary file is left behind,.
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["a.jpg"]);
        let victim = dir.join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        let link = dir.join("l.jpg");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        assert!(write_file(link.to_str().unwrap(), b"x", true).is_err());
        assert_eq!(check_out(link.to_str().unwrap(), true).unwrap_err().code, 2);
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn json_shape() {
        assert_eq!(
            result_json("a.jpg", Some((1920, 1080)), Some("Game")),
            json!({"path": "a.jpg", "width": 1920, "height": 1080, "app": "Game"})
        );
        assert_eq!(result_json("a.jpg", None, None), json!({"path": "a.jpg", "width": null, "height": null, "app": null}));
    }
}
