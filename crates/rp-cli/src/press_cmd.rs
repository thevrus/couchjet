//! `rp press <button>... [--hold-ms N] [--gap-ms N] [--screenshot out.jpg [--force]]`: presses buttons
//! in a headless session through `Session::set_controller`. Opt-in: refused unless
//! `RP_ALLOW_INPUT=1`, because automated input can break PlayStation Network terms.

use crate::args::Fail;
use crate::screenshot_cmd;
use crate::session::headless;
use rp_proto::controller::*;
use std::net::IpAddr;
use std::time::Duration;

pub const ENV: &str = "RP_ALLOW_INPUT";

pub const WARNING: &str = "automated input can break PlayStation Network terms (Terms of Service section 10.7 bans bots or scripts) \
and can get an account or console suspended, so set RP_ALLOW_INPUT=1 only for your own testing or accessibility use";

const DEFAULT_HOLD_MS: u64 = 100;
const DEFAULT_GAP_MS: u64 = 250;
const MAX_MS: u64 = 10_000;
const MAX_BUTTONS: usize = 100;
/// Time for the console to see the controller before the first press.
const SETTLE: Duration = Duration::from_millis(500);
/// Time for the final release to leave before the session stops.
const RELEASE: Duration = Duration::from_millis(150);
/// Time for the game to draw the result of the last press before a still.
const DRAW: Duration = Duration::from_millis(700);

pub fn allowed(env: Option<&str>) -> bool {
    env == Some("1")
}

pub fn gate() -> Result<(), Fail> {
    if allowed(std::env::var(ENV).ok().as_deref()) {
        Ok(())
    } else {
        Err(Fail::usage(format!("rp press is off: {WARNING}.")))
    }
}

/// A button: its bit in `ControllerState::buttons`, and the analog value for a trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Button {
    bits: u32,
    l2: u8,
    r2: u8,
}

const fn bit(bits: u32) -> Button {
    Button { bits, l2: 0, r2: 0 }
}

/// Every button `rp press` takes, in the order help lists them.
const BUTTONS: [(&str, Button); 19] = [
    ("cross", bit(BUTTON_CROSS)),
    ("circle", bit(BUTTON_MOON)),
    ("square", bit(BUTTON_BOX)),
    ("triangle", bit(BUTTON_PYRAMID)),
    ("up", bit(BUTTON_DPAD_UP)),
    ("down", bit(BUTTON_DPAD_DOWN)),
    ("left", bit(BUTTON_DPAD_LEFT)),
    ("right", bit(BUTTON_DPAD_RIGHT)),
    ("l1", bit(BUTTON_L1)),
    ("r1", bit(BUTTON_R1)),
    // The triggers are analog: the digital bit is never set, the value is.
    ("l2", Button { bits: 0, l2: 255, r2: 0 }),
    ("r2", Button { bits: 0, l2: 0, r2: 255 }),
    ("l3", bit(BUTTON_L3)),
    ("r3", bit(BUTTON_R3)),
    ("options", bit(BUTTON_OPTIONS)),
    ("create", bit(BUTTON_SHARE)),
    ("share", bit(BUTTON_SHARE)),
    ("ps", bit(BUTTON_PS)),
    ("touchpad", bit(BUTTON_TOUCHPAD)),
];

pub fn button(name: &str) -> Option<Button> {
    BUTTONS.iter().find(|(n, _)| *n == name).map(|&(_, b)| b)
}

/// The button names, space separated.
pub fn names() -> String {
    BUTTONS.map(|(n, _)| n).join(" ")
}

pub fn is_button(name: &str) -> bool {
    button(name).is_some()
}

pub fn pressed(b: Button) -> ControllerState {
    ControllerState { buttons: b.bits, l2: b.l2, r2: b.r2, ..ControllerState::default() }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Opts<'a> {
    pub buttons: Vec<Button>,
    pub hold_ms: u64,
    pub gap_ms: u64,
    pub screenshot: Option<&'a str>,
    /// Replace the `--screenshot` file when it exists.
    pub force: bool,
}

pub fn parse<'a>(rest: &[&'a str]) -> Result<Opts<'a>, Fail> {
    let mut o = Opts { buttons: vec![], hold_ms: DEFAULT_HOLD_MS, gap_ms: DEFAULT_GAP_MS, screenshot: None, force: false };
    let mut it = rest.iter();
    while let Some(&a) = it.next() {
        let mut val = || it.next().copied().ok_or_else(|| Fail::usage(format!("{a}: missing value")));
        let num = |v: &str| {
            let n = v.parse::<u64>().map_err(|e| Fail::usage(format!("{a}: {e}")))?;
            if n > MAX_MS { Err(Fail::usage(format!("{a}: at most {MAX_MS}"))) } else { Ok(n) }
        };
        match a {
            "--hold-ms" => o.hold_ms = num(val()?)?,
            "--gap-ms" => o.gap_ms = num(val()?)?,
            "--force" => o.force = true,
            "--screenshot" => {
                let p = val()?;
                if !screenshot_cmd::is_out_path(p) {
                    return Err(Fail::usage(format!("{p}: the screenshot file must end in .jpg or .jpeg")));
                }
                o.screenshot = Some(p);
            }
            f if f.starts_with('-') => return Err(Fail::usage(format!("unknown flag {f}"))),
            _ if o.buttons.len() >= MAX_BUTTONS => return Err(Fail::usage(format!("at most {MAX_BUTTONS} buttons per run"))),
            name => o.buttons.push(button(name).ok_or_else(|| Fail::usage(format!("unknown button {name}: use {}", names())))?),
        }
    }
    if o.buttons.is_empty() {
        return Err(Fail::usage(format!("name at least one button: {}", names())));
    }
    Ok(o)
}

pub fn run(ip: IpAddr, regist: &str, o: &Opts) -> Result<(), Fail> {
    if o.screenshot.is_some() {
        headless::check_stills()?;
    }
    if let Some(out) = o.screenshot {
        screenshot_cmd::check_out(out, o.force)?;
    }
    let mut h = headless::open(ip, regist)?;
    let r = sequence(&mut h, o);
    if r.is_err() {
        // Whatever stopped the run, never leave a button held on the console.
        h.set_controller(&ControllerState::default());
        std::thread::sleep(RELEASE);
    }
    // The session is closed before the file is written, as `rp screenshot` does.
    h.close();
    if let (Some(out), Some(jpeg)) = (o.screenshot, r?) {
        screenshot_cmd::write_file(out, &jpeg, o.force)?;
        eprintln!("wrote {out}");
    }
    Ok(())
}

/// The presses, then the still when asked for.
fn sequence(h: &mut headless::Headless, o: &Opts) -> Result<Option<Vec<u8>>, Fail> {
    h.pump(SETTLE)?;
    for (i, b) in o.buttons.iter().enumerate() {
        h.set_controller(&pressed(*b));
        h.pump(Duration::from_millis(o.hold_ms))?;
        h.set_controller(&ControllerState::default());
        if i + 1 < o.buttons.len() {
            h.pump(Duration::from_millis(o.gap_ms))?;
        }
    }
    h.pump(RELEASE)?;
    if o.screenshot.is_none() {
        return Ok(None);
    }
    h.pump(DRAW)?;
    h.still(Duration::from_secs(5)).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_needs_exactly_1() {
        assert!(allowed(Some("1")));
        for v in [None, Some(""), Some("0"), Some("true"), Some("yes")] {
            assert!(!allowed(v), "{v:?}");
        }
        assert!(WARNING.contains("10.7") && WARNING.contains("RP_ALLOW_INPUT=1"));
    }

    #[test]
    fn names_map_to_their_bits_and_unknown_does_not() {
        assert!(!is_button("x") && !is_button("Cross"));
        assert_eq!(button("create"), button("share"));
        assert_eq!(pressed(button("cross").unwrap()).buttons, BUTTON_CROSS);
        assert_eq!(pressed(button("circle").unwrap()).buttons, BUTTON_MOON);
        assert_eq!(pressed(button("up").unwrap()).buttons, BUTTON_DPAD_UP);
    }

    #[test]
    fn the_agent_guide_lists_every_button() {
        let skill = include_str!("SKILL.md");
        let line = skill.lines().find(|l| l.contains("Buttons are")).unwrap();
        for (n, _) in BUTTONS {
            assert!(line.contains(n), "SKILL.md does not list {n}");
        }
    }

    #[test]
    fn triggers_are_analog() {
        let l2 = pressed(button("l2").unwrap());
        assert_eq!((l2.buttons, l2.l2, l2.r2), (0, 255, 0));
        let r2 = pressed(button("r2").unwrap());
        assert_eq!((r2.buttons, r2.l2, r2.r2), (0, 0, 255));
    }

    #[test]
    fn parses_buttons_and_timing() {
        let o = parse(&["cross", "down", "--hold-ms", "50", "--gap-ms", "10", "--screenshot", "a.jpg"]).unwrap();
        assert_eq!((o.buttons.len(), o.hold_ms, o.gap_ms, o.screenshot), (2, 50, 10, Some("a.jpg")));
        let o = parse(&["ps"]).unwrap();
        assert_eq!((o.hold_ms, o.gap_ms, o.screenshot), (100, 250, None));
    }

    #[test]
    fn times_are_capped() {
        assert!(parse(&["cross", "--hold-ms", "10000", "--gap-ms", "10000"]).is_ok());
        assert_eq!(parse(&["cross", "--hold-ms", "10001"]).unwrap_err().code, 2);
        assert_eq!(parse(&["cross", "--gap-ms", "10001"]).unwrap_err().code, 2);
    }

    #[test]
    fn button_count_is_capped() {
        let mut a = vec!["cross"; 100];
        assert_eq!(parse(&a).unwrap().buttons.len(), 100);
        a.push("cross");
        assert_eq!(parse(&a).unwrap_err().code, 2);
    }

    #[test]
    fn unknown_button_or_flag_is_a_usage_error_listing_names() {
        let e = parse(&["cross", "bogus"]).unwrap_err();
        assert_eq!(e.code, 2);
        assert!(e.msg.contains("bogus") && e.msg.contains("triangle"));
        for bad in [&[][..], &["cross", "--fps", "1"], &["cross", "--hold-ms"], &["cross", "--hold-ms", "x"], &["cross", "--screenshot", "a.png"]] {
            assert_eq!(parse(bad).unwrap_err().code, 2, "{bad:?}");
        }
    }
}
