#[cfg(target_os = "macos")]
mod app_window;
mod hevc_refs;
mod passcode_prompt;
mod play_cmd;
mod psn_cmd;
mod rest_cmd;
mod stream_cmd;

use rp_proto::discovery::{self, Console};
use std::net::IpAddr;
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "usage:
  rp discover [ip]                      find consoles (broadcast, or unicast to ip)
  rp wake <ip> <regist-key-hex> [ps4]   wake a console from rest mode
  rp rest <ip> <regist-file>            put a console into rest mode (a running game is suspended)
  rp psn                                sign in to PSN, print your account ID (for regist)
  rp psn login                          sign in to PSN and stay signed in (saved in the Keychain)
  rp psn consoles                       list the PS5s linked to the signed-in account
  rp psn logout                         remove the saved PSN sign-in
  rp regist <ip> <pin> <psn-account-id-base64>
                                        pair with a console (keep its Link Device /
                                        Add Device screen with the PIN open)
  rp stream <ip> <regist-file> --dump <out> [--seconds N] [--res 720|1080|1440|2160] [--deadline-ms N]
            [--fps 30|60] [--bitrate kbps] [--codec h264|h265|h265hdr]
            [--drop-frame-every N]    test knob: drop every Nth non-IDR frame (N >= 2), report it
                                      corrupt, ask for no IDR
            [--idr-wait-on-loss]      after a lost H.265 frame, wait for an IDR as before
                                      (also for rp play) instead of skipping only the frames
                                      that reference the lost picture
                                        stream video to an Annex-B file (default 1080p60 H.265)
  rp hevc-refs <file.h265>              per access unit of an Annex-B HEVC dump: POC, slice count, the
                                        pictures its RPS references, and the ones the dump lacks
  rp play <ip> <regist-file> [--fps 60] [--width 1920 --height 1080] [--bitrate-kbps N]
          [--deadline-ms N] [--codec h264|h265|h265hdr] [--record <file.rprec>]
                                        live video in a window (macOS; Cmd+F full screen, Cmd+Q quit);
                                        --record keeps each stream's decrypted media for rp-bench
                                        (your game's picture and sound, no keys; never commit it)
  rp play --psn <console name> [same options]
                                        experimental: the same over the internet, through PSN
                                        (after `rp psn login`; `rp psn consoles` lists the names)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["discover"] => discover(None),
        ["discover", ip] => ip.parse().map_err(|e| format!("bad ip: {e}")).and_then(|ip| discover(Some(ip))),
        ["wake", ip, key] => wake(ip, key, Console::Ps5),
        ["wake", ip, key, "ps4"] => wake(ip, key, Console::Ps4),
        ["rest", ip, regist_file] => rest_cmd::run(ip, regist_file),
        ["psn"] => psn_cmd::account_id(),
        ["psn", "login"] => psn_cmd::login(),
        ["psn", "consoles"] => psn_cmd::consoles(),
        ["psn", "logout"] => psn_cmd::logout(),
        ["regist", ip, pin, account_id] => regist(ip, pin, account_id),
        ["hevc-refs", rest @ ..] => hevc_refs::run(rest),
        ["stream", ip, regist_file, rest @ ..] => stream_cmd::run(ip, regist_file, rest),
        ["play", "--psn", name, rest @ ..] => play_cmd::run_psn(name, rest),
        ["play", ip, regist_file, rest @ ..] => play_cmd::run(ip, regist_file, rest),
        _ => Err(USAGE.into()),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn discover(target: Option<IpAddr>) -> Result<(), String> {
    let hosts = discovery::discover(target, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    if hosts.is_empty() {
        return Err("no consoles found (same subnet? Remote Play enabled?)".into());
    }
    for h in hosts {
        println!(
            "{:<15} {:?} {:?}  {}  id={}  fw={}  app={}",
            h.addr,
            h.console(),
            h.state,
            h.host_name.as_deref().unwrap_or("?"),
            h.host_id.as_deref().unwrap_or("?"),
            h.system_version.as_deref().unwrap_or("?"),
            h.running_app_name.as_deref().unwrap_or("-"),
        );
    }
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
    let p = rp_core::pair(ip, pin, account_id).map_err(|e| e.to_string())?;
    println!("target          {:?}", p.target);
    println!("nickname        {}", p.nickname);
    println!("mac             {}", rp_core::hex(&p.mac));
    println!("rp-regist-key   {}", rp_core::hex(&p.regist_key));
    println!("rp-key          {}", rp_core::hex(&p.rp_key));
    Ok(())
}
