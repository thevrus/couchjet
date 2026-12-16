//! The diagnostic overrides of the sinks: every `RP_MEDIA_*` variable, parsed here and nowhere
//! else, with one vocabulary on every platform. In an Android app, which has no environment,
//! the `debug.rp.*` system property of the same name stands in first (`RP_MEDIA_FRAMEGEN` is
//! `debug.rp.framegen`; `adb shell setprop debug.rp.framegen always`).
//!
//! [`Overrides::read`] reads them all at once. The sinks call it where each value is used,
//! as they always have (most once per sink or stream), so a measuring run can change one
//! between streams.

/// Frame generation, overriding what the sink's owner asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameGen {
    /// `off`: never.
    Off,
    /// `1`: on, for a game at 30 only.
    On,
    /// `always`: on at any rate.
    Always,
}

/// Every override; `None` / `false`: not set, the sink's own choice.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overrides {
    /// `RP_MEDIA_FRAMEGEN`: `1` | `always` | `off`.
    pub framegen: Option<FrameGen>,
    /// `RP_MEDIA_FRAMEGEN_TRACE=1`: a stderr line for every generated frame not made (Apple).
    pub framegen_trace: bool,
    /// `RP_MEDIA_FRAMEGEN_HUD=0`: generated frames stay as the interpolator made them (Apple).
    pub framegen_hud_off: bool,
    /// `RP_MEDIA_UPSCALE`: `metalfx` or `sgsr` (either name, on either platform) forces the
    /// upscale pass on, `off` forces it off.
    pub upscale: Option<bool>,
    /// `RP_MEDIA_DEBAND=1` forces debanding on (Apple).
    pub deband: bool,
    /// `RP_MEDIA_CHROMA=cubic` forces Catmull-Rom chroma (Apple).
    pub chroma_cubic: bool,
    /// `RP_MEDIA_PRESENT`: `link` | `direct` (Apple). Any other value is reported in
    /// [`Overrides::bad_present`] and left unset.
    pub present: Option<Present>,
    pub bad_present: Option<String>,
    /// `RP_MEDIA_MAX_DRAWABLES`: swap-queue depth (Apple).
    pub max_drawables: Option<usize>,
    /// `RP_MEDIA_DISPLAY_SYNC`: `0` / `1` (macOS).
    pub display_sync: Option<bool>,
    /// `RP_MEDIA_LINK_LATENCY`: frames (Apple display link).
    pub link_latency: Option<f32>,
    /// `RP_MEDIA_LINK_FPS=min:max:preferred` (Apple display link); only a valid range
    /// (`0 < min <= preferred <= max`).
    pub link_fps: Option<(f32, f32, f32)>,
    /// `RP_MEDIA_LAZY_SESSION` set (any value): the decoder is built at the first frame (Apple).
    pub lazy_session: bool,
    /// `RP_MEDIA_FRAMELOG=1`: decode and queue times to logcat (Android).
    pub framelog: bool,
}

/// How the Apple presenter gets its drawables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Present {
    Link,
    Direct,
}

impl Overrides {
    /// From the environment (and on Android the `debug.rp.*` properties).
    pub fn read() -> Self {
        Self::parse(lookup)
    }

    fn parse(get: impl Fn(&str) -> Option<String>) -> Self {
        let val = |name: &str| get(name).map(|v| v.trim().to_owned());
        let is = |name: &str, want: &str| val(name).as_deref() == Some(want);
        let (present, bad_present) = match val("RP_MEDIA_PRESENT") {
            None => (None, None),
            Some(v) if v == "link" => (Some(Present::Link), None),
            Some(v) if v == "direct" => (Some(Present::Direct), None),
            Some(v) => (None, Some(v)),
        };
        Self {
            framegen: match val("RP_MEDIA_FRAMEGEN").as_deref() {
                Some("off") => Some(FrameGen::Off),
                Some("1") => Some(FrameGen::On),
                Some("always") => Some(FrameGen::Always),
                _ => None,
            },
            framegen_trace: is("RP_MEDIA_FRAMEGEN_TRACE", "1"),
            framegen_hud_off: is("RP_MEDIA_FRAMEGEN_HUD", "0"),
            upscale: match val("RP_MEDIA_UPSCALE").as_deref() {
                Some("metalfx" | "sgsr") => Some(true),
                Some("off") => Some(false),
                _ => None,
            },
            deband: is("RP_MEDIA_DEBAND", "1"),
            chroma_cubic: is("RP_MEDIA_CHROMA", "cubic"),
            present,
            bad_present,
            max_drawables: num(val("RP_MEDIA_MAX_DRAWABLES")),
            display_sync: num::<u8>(val("RP_MEDIA_DISPLAY_SYNC")).map(|v| v != 0),
            link_latency: num(val("RP_MEDIA_LINK_LATENCY")),
            link_fps: val("RP_MEDIA_LINK_FPS")
                .and_then(|v| {
                    let mut parts = v.split(':').map(|p| p.trim().parse::<f32>().ok());
                    Some((parts.next()??, parts.next()??, parts.next()??))
                })
                .filter(|&(min, max, preferred)| min > 0.0 && min <= preferred && preferred <= max),
            lazy_session: get("RP_MEDIA_LAZY_SESSION").is_some(),
            framelog: is("RP_MEDIA_FRAMELOG", "1"),
        }
    }
}

fn num<T: std::str::FromStr>(v: Option<String>) -> Option<T> {
    v?.parse().ok()
}

#[cfg(not(target_os = "android"))]
fn lookup(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The `debug.rp.<name>` property (`RP_MEDIA_FRAMEGEN` -> `debug.rp.framegen`), or where there
/// is none, the environment variable (tests and command-line tools have an environment).
#[cfg(target_os = "android")]
fn lookup(name: &str) -> Option<String> {
    use std::ffi::{CStr, CString, c_char};
    let short = name.strip_prefix("RP_MEDIA_").unwrap_or(name).to_ascii_lowercase();
    if let Ok(prop) = CString::new(format!("debug.rp.{short}")) {
        let mut value = [0 as c_char; libc::PROP_VALUE_MAX as usize];
        // SAFETY: a NUL-terminated name and room for the longest value, which comes back
        // NUL-terminated.
        let len = unsafe { libc::__system_property_get(prop.as_ptr(), value.as_mut_ptr()) };
        if len > 0 {
            // SAFETY: as above.
            return Some(unsafe { CStr::from_ptr(value.as_ptr()) }.to_string_lossy().into_owned());
        }
    }
    std::env::var(name).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(pairs: &[(&str, &str)]) -> Overrides {
        Overrides::parse(|n| pairs.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string()))
    }

    #[test]
    fn nothing_set_overrides_nothing() {
        assert_eq!(with(&[]), Overrides::default());
    }

    #[test]
    fn one_vocabulary_on_every_platform() {
        assert_eq!(with(&[("RP_MEDIA_FRAMEGEN", "off")]).framegen, Some(FrameGen::Off));
        assert_eq!(with(&[("RP_MEDIA_FRAMEGEN", "1")]).framegen, Some(FrameGen::On));
        assert_eq!(with(&[("RP_MEDIA_FRAMEGEN", "always")]).framegen, Some(FrameGen::Always));
        assert_eq!(with(&[("RP_MEDIA_FRAMEGEN", "yes")]).framegen, None);
        for on in ["metalfx", "sgsr"] {
            assert_eq!(with(&[("RP_MEDIA_UPSCALE", on)]).upscale, Some(true));
        }
        assert_eq!(with(&[("RP_MEDIA_UPSCALE", "off")]).upscale, Some(false));
    }

    #[test]
    fn a_bad_present_mode_is_reported_not_used() {
        let o = with(&[("RP_MEDIA_PRESENT", "vsync")]);
        assert_eq!((o.present, o.bad_present.as_deref()), (None, Some("vsync")));
        assert_eq!(with(&[("RP_MEDIA_PRESENT", "link")]).present, Some(Present::Link));
    }

    #[test]
    fn link_fps_takes_only_a_valid_range() {
        assert_eq!(with(&[("RP_MEDIA_LINK_FPS", "60:120:120")]).link_fps, Some((60.0, 120.0, 120.0)));
        for bad in ["0:120:120", "60:120", "120:60:90", "a:b:c"] {
            assert_eq!(with(&[("RP_MEDIA_LINK_FPS", bad)]).link_fps, None, "{bad}");
        }
    }

    #[test]
    fn numbers_and_switches() {
        let o = with(&[("RP_MEDIA_MAX_DRAWABLES", " 3 "), ("RP_MEDIA_DISPLAY_SYNC", "0"), ("RP_MEDIA_LAZY_SESSION", "")]);
        assert_eq!((o.max_drawables, o.display_sync, o.lazy_session), (Some(3), Some(false), true));
    }
}
