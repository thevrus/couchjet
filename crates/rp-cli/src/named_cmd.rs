//! `rp use`, `rp consoles`, and the wake credential for a saved console.
//! Only paths are handled here. A regist file is opened read-only, only by `wake_for`, and
//! nothing it holds is ever printed or put in an error.

use crate::args::{Fail, lookup, plain};
use crate::consoles::{self, Consoles, Entry};
use rp_core::RegistFile;
use rp_proto::target::Console;
use serde_json::{Value, json};
use std::net::IpAddr;
use std::path::Path;

pub fn load_all() -> Result<Consoles, Fail> {
    Ok(consoles::load(&consoles::config_dir()?)?)
}

/// `rp use <name>` switches the default. `rp use <name> <ip> <regist-file> [ps4]` saves the
/// console, replacing one of the same name, and makes it the default. A new name must not be
/// a word `reserved` holds.
pub fn use_console(args: &[&str], reserved: impl Fn(&str) -> bool) -> Result<(), Fail> {
    if !matches!(args, [_] | [_, _, _] | [_, _, _, "ps4"]) {
        return Err(Fail::usage("usage: rp use <name> [<ip> <regist-file> [ps4]]"));
    }
    if let [name, _, ..] = args {
        consoles::check_new_name(name, reserved).map_err(Fail::usage)?;
    }
    // The lock covers load, change and save, so two runs at once cannot drop each other's console.
    let name = consoles::modify(&consoles::config_dir()?, |all| match *args {
        [name] => {
            if !all.set_default(name) {
                return Err(Fail::not_found(format!("no saved console named {name} (`rp consoles` lists them)")));
            }
            Ok(name)
        }
        [name, ip, regist] => add(all, name, ip, regist, Console::Ps5),
        [name, ip, regist, _] => add(all, name, ip, regist, Console::Ps4),
        _ => unreachable!("checked above"),
    })?;
    eprintln!("default console is now {name}");
    Ok(())
}

/// `name` has passed `consoles::check_new_name`.
fn add<'a>(all: &mut Consoles, name: &'a str, ip: &str, regist: &str, console: Console) -> Result<&'a str, Fail> {
    let ip: IpAddr = ip.parse().map_err(|e| Fail::usage(format!("bad ip: {e}")))?;
    // The path is stored, never opened here. A relative path would break from another directory.
    let path = std::path::absolute(regist).map_err(|e| format!("bad regist path: {e}"))?;
    let regist = path.to_str().filter(|p| !p.contains(['\n', '\r'])).ok_or_else(|| Fail::usage("regist path must be plain text on one line"))?;
    if !path.is_file() {
        return Err(Fail::usage(format!("no regist file at {regist}")));
    }
    all.upsert(Entry { name: name.to_string(), ip, regist: regist.to_string(), console });
    all.set_default(name);
    // A path the line format cannot carry would corrupt the file, so refuse it here.
    if Consoles::parse(&all.to_text()).as_ref() != Ok(&*all) {
        return Err(Fail::usage("that regist path cannot be saved (no ` #`, no trailing ` ps4`, no trailing space)"));
    }
    Ok(name)
}

pub fn list_json(all: &Consoles) -> Value {
    Value::Array(
        all.entries
            .iter()
            .map(|e| {
                json!({
                    "name": e.name,
                    "ip": e.ip.to_string(),
                    "regist": e.regist,
                    "ps4": e.console == Console::Ps4,
                    "default": all.default.as_deref() == Some(&e.name),
                })
            })
            .collect(),
    )
}

pub fn list(json: bool) -> Result<(), Fail> {
    let all = load_all()?;
    if json {
        println!("{}", list_json(&all));
        return Ok(());
    }
    if all.entries.is_empty() {
        eprintln!("no saved consoles (`rp use <name> <ip> <regist-file>` saves one)");
    }
    for e in &all.entries {
        let mark = if all.default.as_deref() == Some(&e.name) { "*" } else { " " };
        println!("{mark} {:<16} {:<15} {}{}", e.name, e.ip, plain(&e.regist), if e.console == Console::Ps4 { "  ps4" } else { "" });
    }
    Ok(())
}

/// The wake credential, the way the app derives it (`wake_credential` in rp-core's engine):
/// the regist key's bytes up to the first NUL, read as ASCII hex.
pub fn wake_credential(regist_key: &[u8; 16]) -> Option<u64> {
    let len = regist_key.iter().position(|&b| b == 0).unwrap_or(16);
    u64::from_str_radix(std::str::from_utf8(&regist_key[..len]).ok()?, 16).ok()
}

/// Address, credential and console type for waking a saved console.
pub fn wake_for(name: Option<&str>) -> Result<(IpAddr, u64, Console), Fail> {
    let all = load_all()?;
    let e = lookup(&all, name)?;
    // `RegistFile::load` reads only, and its errors name the path or the bad field, never a key.
    let regist = RegistFile::load(Path::new(&e.regist))?;
    let cred = wake_credential(&regist.regist_key)
        .ok_or_else(|| Fail::from("this regist file has no wake credential (its registration key is not hex text), so pass the key: rp wake <ip> <regist-key-hex>".to_string()))?;
    Ok((e.ip, cred, e.console))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_is_hex_text_up_to_the_nul() {
        let mut k = [0u8; 16];
        k[..8].copy_from_slice(b"1234abcd");
        assert_eq!(wake_credential(&k), Some(0x1234abcd));
        assert_eq!(wake_credential(&[b'f'; 16]), Some(u64::MAX));
        // Binary keys and empty keys give nothing, and the error says no more than that.
        assert_eq!(wake_credential(&[0xFF; 16]), None);
        assert_eq!(wake_credential(&[0; 16]), None);
    }

    fn tried(path: &str) -> Result<(), Fail> {
        // Paths do not need to exist for the round-trip check, so build the list directly.
        let mut all = Consoles::default();
        all.upsert(Entry { name: "den".into(), ip: "10.0.0.7".parse().unwrap(), regist: path.into(), console: Console::Ps5 });
        all.set_default("den");
        if Consoles::parse(&all.to_text()).as_ref() != Ok(&all) { Err(Fail::usage("x")) } else { Ok(()) }
    }

    #[test]
    fn paths_the_line_format_cannot_carry_are_rejected() {
        assert!(tried("/k/a.regist").is_ok() && tried("/k/my den.regist").is_ok() && tried("/k/a#1").is_ok());
        for bad in ["/k/a #b", "/k/a ps4", "/k/a ", "/k/a\tps4"] {
            assert!(tried(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn add_refuses_an_unsavable_path_for_a_real_file() {
        let dir = std::env::temp_dir().join(format!("rp-cli-add-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("a ps4");
        std::fs::write(&bad, "x").unwrap();
        let mut all = Consoles::default();
        let e = add(&mut all, "den", "10.0.0.7", bad.to_str().unwrap(), Console::Ps5).unwrap_err();
        assert_eq!(e.code, 2);
        let good = dir.join("a.regist");
        std::fs::write(&good, "x").unwrap();
        assert!(add(&mut all, "den", "10.0.0.7", good.to_str().unwrap(), Console::Ps5).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn consoles_json_shape_has_no_key_fields() {
        let mut all = Consoles::default();
        all.upsert(Entry { name: "den".into(), ip: "10.0.0.7".parse().unwrap(), regist: "/k/den.regist".into(), console: Console::Ps5 });
        all.upsert(Entry { name: "attic".into(), ip: "10.0.0.8".parse().unwrap(), regist: "/k/attic.regist".into(), console: Console::Ps4 });
        all.set_default("attic");
        let v = list_json(&all);
        assert_eq!(
            v,
            json!([
                {"name": "den", "ip": "10.0.0.7", "regist": "/k/den.regist", "ps4": false, "default": false},
                {"name": "attic", "ip": "10.0.0.8", "regist": "/k/attic.regist", "ps4": true, "default": true},
            ])
        );
        assert_eq!(list_json(&Consoles::default()), json!([]));
    }
}
