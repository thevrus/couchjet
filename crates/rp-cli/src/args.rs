//! Argument handling shared by the commands: the global `--json` flag, the exit codes, and
//! how a name, an address, or nothing picks a saved console.

use crate::consoles::{Consoles, Entry};
use std::net::IpAddr;

/// A failed command and the exit code that says why.
#[derive(Debug, PartialEq, Eq)]
pub struct Fail {
    pub code: u8,
    pub msg: String,
}

impl Fail {
    pub fn usage(msg: impl Into<String>) -> Fail {
        Fail { code: 2, msg: msg.into() }
    }

    pub fn not_found(msg: impl Into<String>) -> Fail {
        Fail { code: 3, msg: msg.into() }
    }
}

impl From<String> for Fail {
    fn from(msg: String) -> Fail {
        Fail { code: 1, msg }
    }
}

/// Takes every `--json` out of the arguments and says whether there was one.
/// Text for a terminal: control characters (escape sequences, newlines) dropped, because a
/// console's name or a path in the consoles file is not ours to let steer the terminal.
/// JSON output is escaped already and does not need this.
pub fn plain(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

pub fn strip_json(args: Vec<String>) -> (Vec<String>, bool) {
    let json = args.iter().any(|a| a == "--json");
    (args.into_iter().filter(|a| a != "--json").collect(), json)
}

/// The console a `rest`, `play` or `stream` run is for, as the arguments gave it.
#[derive(Debug, PartialEq, Eq)]
pub enum Spec<'a> {
    /// `<ip> <regist-file> [rest...]`, the original form.
    Explicit { ip: &'a str, regist: &'a str, rest: &'a [&'a str] },
    /// A saved name, or none for the default, then the rest of the arguments.
    Named { name: Option<&'a str>, rest: &'a [&'a str] },
}

/// An address first means the original form. Anything else that is not an option is a name.
pub fn split_spec<'a>(args: &'a [&'a str]) -> Result<Spec<'a>, Fail> {
    match args {
        [ip, rest @ ..] if ip.parse::<IpAddr>().is_ok() => match rest {
            [regist, rest @ ..] => Ok(Spec::Explicit { ip, regist, rest }),
            [] => Err(Fail::usage("missing <regist-file> after the address")),
        },
        [first, ..] if !first.starts_with('-') => Ok(Spec::Named { name: Some(first), rest: &args[1..] }),
        _ => Ok(Spec::Named { name: None, rest: args }),
    }
}

/// Like [`split_spec`], for commands whose first positional argument can be something else
/// (a button, an output file): when `not_a_console(first)` holds, nothing names a console and
/// the default is used.
pub fn split_spec_unless<'a>(args: &'a [&'a str], not_a_console: impl Fn(&str) -> bool) -> Result<Spec<'a>, Fail> {
    match args {
        [first, ..] if first.parse::<IpAddr>().is_err() && not_a_console(first) => Ok(Spec::Named { name: None, rest: args }),
        _ => split_spec(args),
    }
}

/// The first argument reads as a button or an output file. A saved console of that name makes
/// it ambiguous, so say so instead of guessing. A consoles file that cannot be read is no
/// collision: resolving the console reports that.
pub fn check_collision(args: &[&str], not_a_console: impl Fn(&str) -> bool, load: impl FnOnce() -> Result<Consoles, Fail>) -> Result<(), Fail> {
    let [first, ..] = args else { return Ok(()) };
    if first.parse::<IpAddr>().is_ok() || !not_a_console(first) {
        return Ok(());
    }
    match load() {
        Ok(c) if c.get(first).is_some() => {
            Err(Fail::usage(format!("{first} is both a saved console and a button/output file: use the address form or rename it")))
        }
        _ => Ok(()),
    }
}

impl<'a> Spec<'a> {
    /// The arguments after the console, whichever form named it.
    pub fn rest(&self) -> &'a [&'a str] {
        match self {
            Spec::Explicit { rest, .. } | Spec::Named { rest, .. } => rest,
        }
    }
}

/// Where to connect and with which pairing file.
#[derive(Debug, PartialEq, Eq)]
pub struct Resolved<'a> {
    pub ip: IpAddr,
    pub regist: String,
    pub rest: &'a [&'a str],
}

/// `load` reads the saved consoles, and is only called for a named console.
pub fn resolve<'a>(spec: Spec<'a>, load: impl FnOnce() -> Result<Consoles, Fail>) -> Result<Resolved<'a>, Fail> {
    match spec {
        Spec::Explicit { ip, regist, rest } => {
            let ip = ip.parse().map_err(|e| Fail::usage(format!("bad ip: {e}")))?;
            Ok(Resolved { ip, regist: regist.to_string(), rest })
        }
        Spec::Named { name, rest } => {
            let consoles = load()?;
            let e = lookup(&consoles, name)?;
            Ok(Resolved { ip: e.ip, regist: e.regist.clone(), rest })
        }
    }
}

/// The saved console called `name`, or the default one for `None`.
pub fn lookup<'c>(consoles: &'c Consoles, name: Option<&str>) -> Result<&'c Entry, Fail> {
    match name {
        Some(n) => consoles.get(n).ok_or_else(|| Fail::not_found(format!("no saved console named {n} (`rp consoles` lists them)"))),
        None => consoles.default_entry().ok_or_else(|| Fail::not_found("no default console (save one with `rp use <name> <ip> <regist-file>`)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rp_proto::target::Console;

    fn saved() -> Consoles {
        let mut c = Consoles::default();
        c.upsert(Entry { name: "den".into(), ip: "10.0.0.7".parse().unwrap(), regist: "/k/den.regist".into(), console: Console::Ps5 });
        c.upsert(Entry { name: "attic".into(), ip: "10.0.0.8".parse().unwrap(), regist: "/k/attic.regist".into(), console: Console::Ps4 });
        c.set_default("den");
        c
    }

    #[test]
    fn json_is_stripped_anywhere() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(strip_json(v(&["--json", "status"])), (v(&["status"]), true));
        assert_eq!(strip_json(v(&["status", "x", "--json"])), (v(&["status", "x"]), true));
        assert_eq!(strip_json(v(&["status"])), (v(&["status"]), false));
    }

    #[test]
    fn ip_first_is_the_original_form() {
        let args = ["10.0.0.9", "a.regist", "--fps", "60"];
        assert_eq!(split_spec(&args), Ok(Spec::Explicit { ip: "10.0.0.9", regist: "a.regist", rest: &["--fps", "60"] }));
        assert_eq!(split_spec(&["10.0.0.9"]).unwrap_err().code, 2);
    }

    #[test]
    fn name_or_nothing_otherwise() {
        assert_eq!(split_spec(&["attic", "--fps", "60"]), Ok(Spec::Named { name: Some("attic"), rest: &["--fps", "60"] }));
        assert_eq!(split_spec(&["--fps", "60"]), Ok(Spec::Named { name: None, rest: &["--fps", "60"] }));
        assert_eq!(split_spec(&[]), Ok(Spec::Named { name: None, rest: &[] }));
    }

    #[test]
    fn first_argument_that_is_not_a_console_keeps_the_default() {
        let is_file = |a: &str| a.ends_with(".jpg");
        assert_eq!(split_spec_unless(&["a.jpg"], is_file), Ok(Spec::Named { name: None, rest: &["a.jpg"] }));
        assert_eq!(split_spec_unless(&["attic", "a.jpg"], is_file), Ok(Spec::Named { name: Some("attic"), rest: &["a.jpg"] }));
        assert_eq!(
            split_spec_unless(&["10.0.0.9", "k", "a.jpg"], is_file),
            Ok(Spec::Explicit { ip: "10.0.0.9", regist: "k", rest: &["a.jpg"] })
        );
        assert_eq!(split_spec(&["attic", "a.jpg"]).unwrap().rest(), &["a.jpg"]);
    }

    #[test]
    fn a_saved_console_named_like_the_first_argument_is_refused() {
        let is_file = |a: &str| a.ends_with(".jpg");
        let mut c = saved();
        c.upsert(Entry { name: "x.jpg".into(), ip: "10.0.0.9".parse().unwrap(), regist: "/k/x".into(), console: Console::Ps5 });
        let e = check_collision(&["x.jpg"], is_file, || Ok(c.clone())).unwrap_err();
        assert_eq!(e.code, 2);
        assert!(e.msg.contains("both a saved console and a button/output file"));
        assert_eq!(check_collision(&["y.jpg"], is_file, || Ok(c.clone())), Ok(()));
        assert_eq!(check_collision(&["den"], is_file, || panic!("loaded")), Ok(()));
        assert_eq!(check_collision(&["10.0.0.9"], is_file, || panic!("loaded")), Ok(()));
        assert_eq!(check_collision(&[], is_file, || panic!("loaded")), Ok(()));
    }

    #[test]
    fn resolves_name_default_and_explicit() {
        let r = resolve(split_spec(&["attic"]).unwrap(), || Ok(saved())).unwrap();
        assert_eq!((r.ip.to_string(), r.regist.as_str()), ("10.0.0.8".into(), "/k/attic.regist"));
        let r = resolve(split_spec(&[]).unwrap(), || Ok(saved())).unwrap();
        assert_eq!(r.ip.to_string(), "10.0.0.7");
        // The original form never reads the saved consoles.
        let r = resolve(split_spec(&["10.0.0.9", "f"]).unwrap(), || panic!("loaded")).unwrap();
        assert_eq!((r.ip.to_string(), r.regist.as_str()), ("10.0.0.9".into(), "f"));
    }

    #[test]
    fn unknown_name_and_missing_default_exit_3() {
        assert_eq!(resolve(split_spec(&["nope"]).unwrap(), || Ok(saved())).unwrap_err().code, 3);
        assert_eq!(resolve(split_spec(&[]).unwrap(), || Ok(Consoles::default())).unwrap_err().code, 3);
    }
}
