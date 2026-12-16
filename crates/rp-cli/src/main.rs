#[cfg(target_os = "macos")]
mod app_window;
mod args;
mod atomic_file;
mod consoles;
mod headless;
mod hevc_refs;
mod live;
mod named_cmd;
mod passcode_prompt;
mod play_cmd;
mod press_cmd;
mod psn_cmd;
mod rest_cmd;
mod screenshot_cmd;
mod session;
mod status_cmd;
mod stream_cmd;

use rp_proto::discovery::{self, Console};
use std::net::IpAddr;
use std::process::ExitCode;
use args::Fail;

const SKILL: &str = include_str!("SKILL.md");

const USAGE: &str = "rp: Remote Play for PS5 and PS4, from the terminal

CONSOLE is a saved name, nothing for the default console, or <ip> <regist-file>.

Find and check
  rp discover [ip]                   find consoles on this network (broadcast, or ask one address)
  rp status [CONSOLE]                state (ready or standby) and the running game
  rp consoles                        list the saved consoles
  rp use <name> <ip> <regist-file> [ps4]
                                     save a console and make it the default
  rp use <name>                      make a saved console the default

Power
  rp wake [CONSOLE]                  wake from rest mode (or: rp wake <ip> <regist-key-hex> [ps4])
  rp rest [CONSOLE]                  put into rest mode, a running game is suspended

See and drive
  rp screenshot [CONSOLE] <out.jpg> [--wait-ms N] [--force]
                                     save the picture as a JPEG (macOS). Never wakes a console
                                     in rest mode (exit 3). Waits up to 10000 ms for a picture.
                                     Refuses an existing file unless --force
  rp press [CONSOLE] <button>... [--hold-ms N] [--gap-ms N] [--screenshot <out.jpg> [--force]]
                                     press up to 100 buttons (hold 100 ms, gap 250 ms):
{buttons}
                                     Off unless RP_ALLOW_INPUT=1. Automated input can break
                                     PlayStation Network terms (Terms of Service section 10.7
                                     bans bots or scripts) and get an account or console
                                     suspended. Set it only for your own testing or accessibility
  rp play [CONSOLE] [--fps 60] [--width 1920 --height 1080] [--bitrate-kbps N]
          [--deadline-ms N] [--codec h264|h265|h265hdr] [--record <file.rprec>]
                                     live video in a window (macOS, Cmd+F full screen, Cmd+Q quit)
                                     --record keeps decrypted media for rp-bench. It holds your
                                     game's picture and sound, never commit it
  rp play --psn <console name> [same options]
                                     experimental: the same over the internet, after rp psn login

Pair and sign in
  rp psn                             sign in to PSN and print your account ID (for regist)
  rp psn login                       sign in and stay signed in (kept in the Keychain)
  rp psn consoles                    list the PS5s linked to the signed-in account
  rp psn logout                      remove the saved sign-in
  rp psn register <console name> [--out <dir>] [--replace]
                                     experimental: pair a PS5 through PSN, no PIN, after
                                     rp psn login. Saves the keys in the config directory (or
                                     --out). Refuses to replace a saved pairing for the same
                                     console or name unless --replace (the old file is kept as
                                     .bak). If a clash shows up only after the console answered,
                                     the new keys go to <mac>.regist.new instead
  rp regist <ip> <pin> <psn-account-id>
                                     pair with a console. The account ID is the Base64 value
                                     or the numeric user ID. Keep its Link Device screen with
                                     the PIN open

Developer tools
  rp stream [CONSOLE] --dump <out> [--seconds N] [--res 720|1080|1440|2160] [--fps 30|60]
            [--bitrate kbps] [--codec h264|h265|h265hdr] [--deadline-ms N]
                                     stream video to an Annex-B file (default 1080p60 H.265)
            [--drop-frame-every N]   drop every Nth non-IDR frame (N >= 2), report it corrupt,
                                     ask for no IDR
            [--idr-wait-on-loss]     after a lost H.265 frame, wait for an IDR (also for play)
                                     instead of skipping only the frames that reference it
  rp hevc-refs <file.h265>           per access unit of an Annex-B dump: POC, slice count, the
                                     pictures its RPS references, and the ones the dump lacks

Agents and scripts
  --json                             JSON on stdout for discover, status, consoles, psn consoles
                                     and screenshot. Errors stay on stderr
  rp --skill                         a short guide for AI agents (markdown)
  rp help, rp --version

One session at a time. After any session ends the console answers busy for 10 to 14 s,
so wait 15 s between screenshot, press, play and stream runs.

exit codes: 0 ok, 1 error, 2 usage error, 3 console not found or not answering";

/// [`USAGE`] with the button names filled in, wrapped under the description column.
fn usage() -> String {
    let indent = " ".repeat(37);
    let mut lines: Vec<String> = vec![];
    for name in press_cmd::names().split(' ') {
        match lines.last_mut() {
            Some(l) if l.len() + 1 + name.len() <= indent.len() + 56 => {
                l.push(' ');
                l.push_str(name);
            }
            _ => lines.push(format!("{indent}{name}")),
        }
    }
    USAGE.replace("{buttons}", &lines.join("\n"))
}

/// A wrong command line: the one-line reason, then where to look.
fn usage_hint(what: &str) -> Fail {
    Fail::usage(format!("{what}\nrun `rp help` for the commands"))
}

fn main() -> ExitCode {
    let (args, json) = args::strip_json(std::env::args().skip(1).collect());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match run(&args, json) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", e.msg);
            ExitCode::from(e.code)
        }
    }
}

/// Commands that print JSON under `--json`, by their leading words.
const JSON_COMMANDS: [&[&str]; 5] = [&["discover"], &["status"], &["screenshot"], &["consoles"], &["psn", "consoles"]];

fn takes_json(args: &[&str]) -> bool {
    JSON_COMMANDS.iter().any(|c| args.starts_with(c))
}

fn run(args: &[&str], json: bool) -> Result<(), Fail> {
    if json && !takes_json(args) {
        let names: Vec<String> = JSON_COMMANDS.iter().map(|c| c.join(" ")).collect();
        let (last, rest) = names.split_last().expect("not empty");
        return Err(Fail::usage(format!("--json works with {} and {last}", rest.join(", "))));
    }
    let s = |r: Result<(), String>| r.map_err(Fail::from);
    let Some((&cmd, rest)) = args.split_first() else {
        println!("{}", usage());
        return Ok(());
    };
    let wrong = || Err(usage_hint(&format!("wrong arguments for rp {cmd}")));
    match cmd {
        "help" | "-h" | "--help" | "--version" | "-V" | "--skill" if !rest.is_empty() => wrong(),
        "help" | "-h" | "--help" => {
            println!("{}", usage());
            Ok(())
        }
        "--version" | "-V" => {
            println!("rp {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "--skill" => {
            print!("{SKILL}");
            Ok(())
        }
        "discover" => match rest {
            [] => status_cmd::discover(None, json),
            [ip] => status_cmd::discover(Some(ip.parse().map_err(|e| Fail::usage(format!("bad ip: {e}")))?), json),
            _ => wrong(),
        },
        "status" => match rest {
            [] => status_target(None, json),
            [target] => status_target(Some(target), json),
            _ => wrong(),
        },
        "consoles" => match rest {
            [] => named_cmd::list(json),
            _ => wrong(),
        },
        "use" => named_cmd::use_console(rest, reserved_word),
        "wake" => match rest {
            [ip, key] if ip.parse::<IpAddr>().is_ok() => s(wake(ip, key, Console::Ps5)),
            [ip, key, "ps4"] if ip.parse::<IpAddr>().is_ok() => s(wake(ip, key, Console::Ps4)),
            [] => wake_saved(None),
            [name] if name.parse::<IpAddr>().is_err() => wake_saved(Some(name)),
            _ => wrong(),
        },
        "rest" => {
            let r = args::resolve(args::split_spec(rest)?, named_cmd::load_all)?;
            if !r.rest.is_empty() {
                return Err(usage_hint(&format!("rp rest takes no options, got {}", r.rest.join(" "))));
            }
            s(rest_cmd::run(&r.ip.to_string(), &r.regist))
        }
        "screenshot" => {
            args::check_collision(rest, screenshot_cmd::is_out_path, named_cmd::load_all)?;
            let spec = args::split_spec_unless(rest, screenshot_cmd::is_out_path)?;
            let opts = screenshot_cmd::parse(spec.rest())?;
            let r = args::resolve(spec, named_cmd::load_all)?;
            screenshot_cmd::run(r.ip, &r.regist, &opts, json)
        }
        "press" => {
            press_cmd::gate()?;
            args::check_collision(rest, press_cmd::is_button, named_cmd::load_all)?;
            let spec = args::split_spec_unless(rest, press_cmd::is_button)?;
            let opts = press_cmd::parse(spec.rest())?;
            let r = args::resolve(spec, named_cmd::load_all)?;
            press_cmd::run(r.ip, &r.regist, &opts)
        }
        "psn" => match rest {
            [] => s(psn_cmd::account_id()),
            ["login"] => s(psn_cmd::login()),
            ["consoles"] => s(psn_cmd::consoles(json)),
            ["logout"] => s(psn_cmd::logout()),
            ["register", rest @ ..] => psn_cmd::register(rest),
            _ => wrong(),
        },
        "regist" => match rest {
            [ip, pin, account_id] => s(regist(ip, pin, account_id)),
            _ => wrong(),
        },
        "hevc-refs" => s(hevc_refs::run(rest)),
        "stream" => {
            let r = args::resolve(args::split_spec(rest)?, named_cmd::load_all)?;
            s(stream_cmd::run(&r.ip.to_string(), &r.regist, r.rest))
        }
        "play" => match rest {
            ["--psn", name, rest @ ..] => s(play_cmd::run_psn(name, rest)),
            _ => {
                let r = args::resolve(args::split_spec(rest)?, named_cmd::load_all)?;
                s(play_cmd::run(&r.ip.to_string(), &r.regist, r.rest))
            }
        },
        _ => Err(usage_hint(&format!("unknown command {cmd}"))),
    }
}

/// A word `rp press` or `rp screenshot` reads as a button or an output file before it reads a
/// console name, so a new saved console may not be called that.
fn reserved_word(a: &str) -> bool {
    press_cmd::is_button(a) || screenshot_cmd::is_out_path(a)
}

/// An address is probed as given. A name, or nothing for the default, is looked up first.
fn status_target(target: Option<&str>, json: bool) -> Result<(), Fail> {
    let ip = match target.map(str::parse::<IpAddr>) {
        Some(Ok(ip)) => ip,
        _ => args::lookup(&named_cmd::load_all()?, target)?.ip,
    };
    status_cmd::status(ip, json)
}

fn wake_saved(name: Option<&str>) -> Result<(), Fail> {
    let (ip, cred, console) = named_cmd::wake_for(name)?;
    discovery::wakeup(ip, console, cred).map_err(|e| e.to_string())?;
    println!("wake sent to {ip}");
    Ok(())
}

fn wake(ip: &str, key: &str, console: Console) -> Result<(), String> {
    let ip: IpAddr = ip.parse().map_err(|e| format!("bad ip: {e}"))?;
    let cred = u64::from_str_radix(key, 16).map_err(|e| format!("bad regist key: {e}"))?;
    discovery::wakeup(ip, console, cred).map_err(|e| e.to_string())?;
    println!("wake sent to {ip}");
    Ok(())
}

fn regist(ip: &str, pin: &str, account_id: &str) -> Result<(), String> {
    let ip: IpAddr = ip.parse().map_err(|e| format!("bad ip: {e}"))?;
    let pin: u32 = pin.parse().map_err(|e| format!("bad pin (8 decimal digits): {e}"))?;
    // The same ID the apps accept when someone types it instead of signing in.
    let account_id = rp_psn::normalize_account_id(account_id)
        .ok_or("PSN account id must be the Base64 value or the numeric user id")?;
    let p = rp_core::pair(ip, pin, &account_id).map_err(|e| e.to_string())?;
    println!("target          {:?}", p.target);
    println!("nickname        {}", p.nickname);
    println!("mac             {}", rp_core::hex(&p.mac));
    println!("rp-regist-key   {}", rp_core::hex(&p.regist_key));
    println!("rp-key          {}", rp_core::hex(&p.rp_key));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_only_where_it_is_supported() {
        assert!(takes_json(&["discover"]) && takes_json(&["status", "den"]) && takes_json(&["consoles"]) && takes_json(&["psn", "consoles"]));
        assert!(!takes_json(&["wake", "den"]) && !takes_json(&["play"]) && !takes_json(&["psn", "login"]));
        assert_eq!(run(&["wake"], true).unwrap_err().code, 2);
        assert!(takes_json(&["screenshot", "a.jpg"]) && !takes_json(&["press", "cross"]));
    }

    #[test]
    fn press_is_refused_without_the_opt_in() {
        if std::env::var_os(press_cmd::ENV).is_some() {
            return;
        }
        let e = run(&["press", "cross"], false).unwrap_err();
        assert_eq!(e.code, 2);
        assert!(e.msg.contains("10.7") && e.msg.contains("RP_ALLOW_INPUT=1"));
        assert_eq!(run(&["press", "cross"], true).unwrap_err().code, 2);
    }

    #[test]
    fn old_forms_keep_their_errors() {
        assert_eq!(run(&["wake", "10.0.0.7"], false).unwrap_err().code, 2);
        assert_eq!(run(&["wake", "10.0.0.7", "zz"], false).unwrap_err().code, 1);
        assert_eq!(run(&["rest", "10.0.0.7"], false).unwrap_err().code, 2);
    }

    #[test]
    fn unknown_commands_are_usage_errors() {
        assert_eq!(run(&["bogus"], false).unwrap_err().code, 2);
        assert_eq!(run(&["discover", "not-an-ip"], false).unwrap_err().code, 2);
        let wrong = run(&["wake", "a", "b", "c", "d"], false).unwrap_err();
        assert_eq!((wrong.code, wrong.msg.lines().next()), (2, Some("wrong arguments for rp wake")));
    }

    #[test]
    fn new_console_names_cannot_be_buttons_or_jpeg_paths() {
        for bad in ["cross", "l2", "share", "ps", "a.jpg", "shot.JPEG"] {
            let e = run(&["use", bad, "10.0.0.7", "/k/r"], false).unwrap_err();
            assert!(e.code == 2 && e.msg.contains("button"), "{bad}: {e:?}");
        }
        assert!(!reserved_word("den") && !reserved_word("jpg"));
    }

    #[test]
    fn psn_register_checks_its_arguments_before_any_network() {
        assert_eq!(run(&["psn", "register"], false).unwrap_err().code, 2);
        assert_eq!(run(&["psn", "register", "Den", "--out"], false).unwrap_err().code, 2);
        assert_eq!(run(&["psn", "register", "Den"], true).unwrap_err().code, 2, "no --json");
    }

    #[test]
    fn help_and_version_succeed() {
        for a in [&[][..], &["help"], &["-h"], &["--help"], &["--version"], &["-V"]] {
            assert!(run(a, false).is_ok(), "{a:?}");
        }
    }

    #[test]
    fn usage_fits_a_terminal_and_has_no_semicolons() {
        assert!(usage().lines().all(|l| l.chars().count() <= 100), "a usage line is over 100 columns");
        assert!(!usage().contains(';'));
        assert!(press_cmd::names().split(' ').all(|n| usage().contains(n)));
    }

    #[test]
    fn usage_lists_the_exit_codes_and_skill_has_no_addresses() {
        assert!(USAGE.contains("exit codes: 0 ok, 1 error, 2 usage error, 3 console not found"));
        assert!(!SKILL.contains(';'));
        assert!(USAGE.contains("RP_ALLOW_INPUT=1") && USAGE.contains("10.7"));
        assert!(SKILL.contains("RP_ALLOW_INPUT=1") && SKILL.contains("10.7"));
        assert!(!SKILL.split(|c: char| !(c.is_ascii_digit() || c == '.')).any(|w| w.parse::<IpAddr>().is_ok()));
    }
}
