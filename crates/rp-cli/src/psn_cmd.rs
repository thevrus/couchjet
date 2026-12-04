//! `rp psn ...`: PSN sign-in for pairing, the kept sign-in for play away from home, and
//! pairing through PSN without a PIN (`rp psn register`).
//! Nothing here prints a token or a key; the account ID is printed only by `rp psn`, whose
//! job it is.

use crate::args::{Fail, plain};
use crate::consoles;
use rp_core::{RegistFile, RemoteLink};
use rp_psn::Account;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Sign in once, print the account ID that `rp regist` needs. Saves nothing.
pub fn account_id() -> Result<(), String> {
    let id = rp_psn::fetch_account_id(&prompt_code()?).map_err(code_hint)?;
    println!("\nPSN account ID (base64): {id}");
    Ok(())
}

/// Sign in and keep the sign-in in the Keychain.
pub fn login() -> Result<(), String> {
    Account::keychain().sign_in(&prompt_code()?).map_err(code_hint)?;
    println!("\nSigned in. The sign-in is saved in your Keychain; `rp psn logout` removes it.");
    Ok(())
}

/// `--json` prints only each console's name and whether Remote Play is on, never its PSN id.
pub fn consoles(json: bool) -> Result<(), String> {
    let list = Account::keychain().consoles().map_err(|e| match e {
        rp_psn::Error::NotSignedIn | rp_psn::Error::SignInExpired => format!("{e}\nRun `rp psn login`."),
        e => e.to_string(),
    })?;
    if json {
        let items: Vec<_> = list.iter().map(|c| serde_json::json!({ "name": c.name, "remote_play": c.remote_play })).collect();
        println!("{}", serde_json::Value::Array(items));
        return Ok(());
    }
    if list.is_empty() {
        println!("No PS5 is linked to this account.");
    }
    for c in list {
        println!("{:<32} Remote Play {}", c.name, if c.remote_play { "on" } else { "off (turn it on in the PS5's settings)" });
    }
    Ok(())
}

pub fn logout() -> Result<(), String> {
    Account::keychain().sign_out().map_err(|e| e.to_string())?;
    println!("Signed out.");
    Ok(())
}

const REGISTER_USAGE: &str = "usage: rp psn register <console name> [--out <dir>] [--replace]";

/// What `rp psn register` was asked to do.
#[derive(Debug, PartialEq, Eq)]
struct RegisterOpts<'a> {
    name: &'a str,
    /// Where the `.regist` file goes. `None` is the config directory.
    out: Option<&'a str>,
    replace: bool,
}

fn parse_register<'a>(args: &[&'a str]) -> Result<RegisterOpts<'a>, Fail> {
    let (mut name, mut out, mut replace) = (None, None, false);
    let mut it = args.iter();
    while let Some(&a) = it.next() {
        match a {
            "--replace" => replace = true,
            "--out" => match it.next() {
                Some(&dir) if out.is_none() && !dir.is_empty() => out = Some(dir),
                _ => return Err(Fail::usage(REGISTER_USAGE)),
            },
            _ if a.starts_with("--") || name.is_some() => return Err(Fail::usage(REGISTER_USAGE)),
            _ => name = Some(a),
        }
    }
    Ok(RegisterOpts { name: name.ok_or_else(|| Fail::usage(REGISTER_USAGE))?, out, replace })
}

/// `rp psn register <console name> [--out <dir>] [--replace]`: pairs with a PS5 through PSN,
/// without a PIN, and saves the keys as PIN pairing does. Never replaces a pairing for the
/// same console (MAC) or name unless `--replace`. Once the console has registered us the
/// keys are never dropped: on a clash found only then they go to a side file.
/// Prints the console's name and file paths only, never a key or account id.
pub fn register(args: &[&str]) -> Result<(), Fail> {
    let opts = parse_register(args)?;
    let dir = match opts.out {
        Some(out) => PathBuf::from(out),
        None => consoles::config_dir()?,
    };
    // Refuse before PSN when the name is taken: registering adds this device on the console.
    // The MAC is known only after registering, so `save_pairing` checks again.
    if !opts.replace {
        refuse_existing(&dir, opts.name)?;
    }
    interrupt::install();
    let link = link(opts.name, &interrupt::HIT)?;
    eprintln!("registering with the console");
    let (result, link) = rp_core::register_remote(link, &interrupt::HIT).map_err(|e| e.to_string())?;
    let file = RegistFile::from_result(&result);
    // Keys on disk before the link is dropped: leaving the PSN session is a network call a
    // second Ctrl-C can cut short.
    let saved = save_pairing(&file, &dir, opts.replace);
    drop(link);
    saved?;
    println!("Registered with {}.", plain(file.nickname.as_deref().unwrap_or(opts.name)));
    Ok(())
}

/// Saves `file` as the console's pairing in `dir`. Without `replace`, a pairing already there
/// for the same MAC or nickname is left alone and the new keys go to a side file
/// ([`RegistFile::save_aside`]), and so does anything [`RegistFile::save`] fails on: keys the
/// console handed out are never dropped. With `replace`, the same console's older files are
/// moved to `.bak` by [`RegistFile::save`], never overwritten.
fn save_pairing(file: &RegistFile, dir: &Path, replace: bool) -> Result<PathBuf, Fail> {
    let name = plain(file.nickname.as_deref().unwrap_or("this console"));
    // A directory that cannot be read counts as a clash: nothing in it is put at risk.
    let clash = !replace && RegistFile::existing(dir, file.mac.as_deref(), file.nickname.as_deref()).map_or(true, |f| !f.is_empty());
    let why = if clash {
        format!("A pairing for {name} (same console or same name) is already saved in {}.", dir.display())
    } else {
        match file.save(dir) {
            Ok(path) => return Ok(path),
            Err(e) => format!("Could not save the keys for {name} in {}: {e}.", dir.display()),
        }
    };
    match file.save_aside(dir) {
        Ok(aside) => Err(Fail::from(format!(
            "{why}\nThe console registered this device, so the new keys are kept in {}.\n\
             To use them, move the old pairing file out of that directory, then rename this file \
             to end in .regist instead of .regist.new.",
            aside.display()
        ))),
        Err(e) => Err(Fail::from(format!("{why}\nThe new keys could not be kept either ({e}). Run again to register anew."))),
    }
}

/// Before PSN: refuses when a pairing named `name` is saved in `dir`.
fn refuse_existing(dir: &Path, name: &str) -> Result<(), Fail> {
    let found = RegistFile::existing(dir, None, Some(name)).map_err(|e| format!("could not read {}: {e}", dir.display()))?;
    if found.is_empty() {
        return Ok(());
    }
    Err(Fail::from(format!(
        "A pairing named {} is already saved in {}. Nothing was changed.\n\
         Pass --replace to register anyway. An older file for the same console is then kept as \
         .bak. A file for another console that only shares the name is left as it is.",
        plain(name),
        dir.display()
    )))
}

/// A PSN session with the console named `name` and the first hole punched. Setting `stop`
/// ends the punch early. Prints no ids, tokens or addresses.
pub fn link(name: &str, stop: &'static AtomicBool) -> Result<RemoteLink, String> {
    let hint = |e: rp_psn::Error| match e {
        rp_psn::Error::NotSignedIn | rp_psn::Error::SignInExpired => format!("{e}\nRun `rp psn login`."),
        e => e.to_string(),
    };
    let consoles = Account::keychain().consoles().map_err(hint)?;
    let console = consoles
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("No PS5 named \"{}\" is linked to this account. `rp psn consoles` lists them.", plain(name)))?;
    if !console.remote_play {
        return Err(format!("Remote Play is off on {}. Turn it on in the PS5's settings.", plain(&console.name)));
    }
    eprintln!("asking PSN for a session with {}", plain(&console.name));
    let mut remote = Account::keychain().remote(console).map_err(hint)?;
    eprintln!("finding a path to the console");
    let punched = remote.punch(stop).map_err(hint)?;
    let secret = remote.regist_secret();
    eprintln!("path found ({}), connecting", if punched.same_network { "home network" } else { "over the internet" });
    Ok(RemoteLink {
        ctrl: punched.socket,
        peer: punched.peer,
        custom_data1: secret.custom_data1,
        data1: secret.data1,
        data2: secret.data2,
        account_id: secret.account_id,
        // Owns the PSN session: it is left when whoever holds the link drops it.
        punch_data: Box::new(move |stop| remote.punch(stop).map(|p| p.socket).map_err(|e| e.to_string())),
    })
}

/// Ctrl-C during a PSN run. Killed outright, the process would leave its PSN session open on
/// Sony's side. Instead the first Ctrl-C asks for a normal stop, which leaves the session. A
/// second one ends the process the usual way.
pub mod interrupt {
    use std::sync::atomic::AtomicBool;

    pub static HIT: AtomicBool = AtomicBool::new(false);

    /// Only async-signal-safe work: an atomic store and `signal`.
    #[cfg(unix)]
    extern "C" fn on_sigint(_: libc::c_int) {
        HIT.store(true, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: `signal` with a valid signal number and the default disposition.
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
    }

    #[cfg(unix)]
    pub fn install() {
        let handler = on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: `on_sigint` is a valid handler for the life of the process.
        unsafe { libc::signal(libc::SIGINT, handler) };
    }

    /// Elsewhere Ctrl-C ends the process at once.
    #[cfg(not(unix))]
    pub fn install() {}
}

fn code_hint(e: rp_psn::Error) -> String {
    format!("{e}\nThe code is single-use and expires fast; run again and paste right away.")
}

/// Opens the PSN sign-in page and reads the redirect URL the person pastes back.
fn prompt_code() -> Result<String, String> {
    let url = rp_psn::login_url();
    let opener = if cfg!(target_os = "macos") { "open" } else if cfg!(windows) { "explorer" } else { "xdg-open" };
    // Only pop the browser for an interactive run; piped input already has the URL.
    if io::stdin().is_terminal() && !std::process::Command::new(opener).arg(&url).status().is_ok_and(|s| s.success()) {
        println!("Open this URL in a browser:\n\n{url}\n");
    }
    println!("1. Sign in to PSN in the browser.");
    println!("2. You'll land on {} (blank or error page is fine).", rp_psn::REDIRECT_URL);
    println!("3. Copy the full address bar URL and paste it here.\n");
    print!("Redirect URL: ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line).map_err(|e| e.to_string())?;
    rp_psn::extract_code(&line).map_err(code_hint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rp-cli-psn-register-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A registration's result as `register` saves it. No console or PSN involved.
    fn registered(mac: &str, nickname: &str, key: u8) -> RegistFile {
        RegistFile {
            target: Some("Ps5_1".into()),
            nickname: Some(nickname.into()),
            mac: Some(mac.into()),
            regist_key: [key; 16],
            rp_key: [key + 1; 16],
        }
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn register_arguments() {
        let ok = |a: &[&'static str]| parse_register(a).unwrap();
        assert_eq!(ok(&["Den"]), RegisterOpts { name: "Den", out: None, replace: false });
        assert_eq!(
            ok(&["--out", "/x", "Den", "--replace"]),
            RegisterOpts { name: "Den", out: Some("/x"), replace: true }
        );
        let bad: [&[&str]; 6] =
            [&[], &["--replace"], &["Den", "Attic"], &["Den", "--out"], &["Den", "--out", "a", "--out", "b"], &["Den", "--force"]];
        for args in bad {
            assert_eq!(parse_register(args).unwrap_err().code, 2, "{args:?}");
        }
    }

    #[test]
    fn saves_into_a_missing_directory() {
        let dir = temp_dir("fresh");
        let out = dir.join("new");
        let path = save_pairing(&registered("aabbccddeeff", "Den", 1), &out, false).unwrap();
        assert_eq!(path, out.join("aabbccddeeff.regist"));
        assert_eq!(RegistFile::load(&path).unwrap(), registered("aabbccddeeff", "Den", 1));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A clash found after registering: the old pairing is untouched, the new keys are kept
    /// in a side file, and the message names that file but no key.
    fn assert_kept_aside(dir: &Path, new: &RegistFile, aside: &str) {
        let e = save_pairing(new, dir, false).unwrap_err();
        assert_eq!(e.code, 1);
        assert!(e.msg.contains("already saved") && e.msg.contains(aside), "{}", e.msg);
        assert!(!e.msg.contains("0101") && !e.msg.contains("0202"), "no keys: {}", e.msg);
        assert_eq!(RegistFile::load(&dir.join(aside)).unwrap(), *new);
    }

    #[test]
    fn same_mac_under_another_name_keeps_the_old_pairing_and_the_new_keys() {
        let dir = temp_dir("same-mac");
        let old = registered("AABBCCDDEEFF", "Living Room", 7).to_text();
        fs::write(dir.join("old.regist"), &old).unwrap();
        // The check before PSN, by the typed name only, cannot see this clash.
        assert!(refuse_existing(&dir, "Renamed").is_ok());

        assert_kept_aside(&dir, &registered("aabbccddeeff", "Renamed", 1), "aabbccddeeff.regist.new");
        assert_eq!(fs::read_to_string(dir.join("old.regist")).unwrap(), old);
        assert_eq!(files(&dir), ["aabbccddeeff.regist.new", "old.regist"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn same_name_refuses_before_psn_and_keeps_new_keys_after() {
        let dir = temp_dir("same-name");
        let old = registered("AABBCCDDEEFF", "Living Room", 7).to_text();
        fs::write(dir.join("old.regist"), &old).unwrap();

        let e = refuse_existing(&dir, "LIVING ROOM").unwrap_err();
        assert!(e.msg.contains("Nothing was changed") && e.msg.contains("left as it is"), "{}", e.msg);
        assert!(refuse_existing(&dir, "Den").is_ok());

        assert_kept_aside(&dir, &registered("001122334455", "living room", 2), "001122334455.regist.new");
        assert_eq!(fs::read_to_string(dir.join("old.regist")).unwrap(), old);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replace_saves_and_keeps_the_old_file_as_a_backup() {
        let dir = temp_dir("replace");
        let old = registered("aabbccddeeff", "Den", 7).to_text();
        fs::write(dir.join("aabbccddeeff.regist"), &old).unwrap();

        let path = save_pairing(&registered("aabbccddeeff", "Den", 1), &dir, true).unwrap();
        assert_eq!(RegistFile::load(&path).unwrap(), registered("aabbccddeeff", "Den", 1));
        assert_eq!(fs::read_to_string(dir.join("aabbccddeeff.regist.bak")).unwrap(), old);
        assert_eq!(files(&dir), ["aabbccddeeff.regist", "aabbccddeeff.regist.bak"]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
