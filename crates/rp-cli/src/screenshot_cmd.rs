//! `rp screenshot [name|ip regist-file] <out.jpg> [--wait-ms N]`: a headless session, the first
//! decoded picture saved as a JPEG, the session closed. The picture is the decoder's newest
//! frame (`LastFrame::jpeg` in rp-media, the same still the app saves), SDR sRGB, longest side
//! at most 1920 px. It shows the game's picture, so keep it local.

use crate::args::Fail;
use crate::headless;
use serde_json::{Value, json};
use std::net::IpAddr;
use std::time::Duration;

const DEFAULT_WAIT_MS: u64 = 10_000;

#[derive(Debug, PartialEq, Eq)]
pub struct Opts<'a> {
    pub out: &'a str,
    pub wait_ms: u64,
}

pub fn is_out_path(a: &str) -> bool {
    let a = a.to_ascii_lowercase();
    a.ends_with(".jpg") || a.ends_with(".jpeg")
}

/// Only a `.jpg` / `.jpeg` path, so the output can never name a pairing file by mistake.
pub fn parse<'a>(rest: &[&'a str]) -> Result<Opts<'a>, Fail> {
    let mut out = None;
    let mut wait_ms = DEFAULT_WAIT_MS;
    let mut it = rest.iter();
    while let Some(&a) = it.next() {
        match a {
            "--wait-ms" => {
                let v = it.next().ok_or_else(|| Fail::usage("--wait-ms: missing value"))?;
                wait_ms = v.parse().map_err(|e| Fail::usage(format!("--wait-ms: {e}")))?;
            }
            f if f.starts_with('-') => return Err(Fail::usage(format!("unknown flag {f}"))),
            p if out.is_none() => out = Some(p),
            _ => return Err(Fail::usage("one output file only")),
        }
    }
    let out = out.ok_or_else(|| Fail::usage("missing <out.jpg>"))?;
    if !is_out_path(out) {
        return Err(Fail::usage(format!("{out}: the output file must end in .jpg or .jpeg")));
    }
    Ok(Opts { out, wait_ms })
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
    let h = headless::open(ip, regist)?;
    let shot = h.still(Duration::from_millis(o.wait_ms));
    let app = h.app.clone();
    h.close();
    let jpeg = shot?;
    std::fs::write(o.out, &jpeg).map_err(|e| format!("write {}: {e}", o.out))?;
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
        assert_eq!(parse(&["a.jpg"]), Ok(Opts { out: "a.jpg", wait_ms: 10_000 }));
        assert_eq!(parse(&["--wait-ms", "2500", "A.JPEG"]), Ok(Opts { out: "A.JPEG", wait_ms: 2500 }));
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
    fn json_shape() {
        assert_eq!(
            result_json("a.jpg", Some((1920, 1080)), Some("Game")),
            json!({"path": "a.jpg", "width": 1920, "height": 1080, "app": "Game"})
        );
        assert_eq!(result_json("a.jpg", None, None), json!({"path": "a.jpg", "width": null, "height": null, "app": null}));
    }
}
