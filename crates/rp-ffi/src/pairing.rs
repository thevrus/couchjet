//! PSN sign-in and PIN pairing for the native apps. Platform-neutral: the app only shows the
//! sign-in page and the code field.
//!
//! Every call here blocks on the network; the app runs them off the main thread.
//! Sign-in tokens never leave rp-psn (it keeps them in the Keychain). `pair_console` writes the keys straight to the keys
//! directory as a `.regist` file (`rp_core::RegistFile`); `console_keys` reads them back for
//! the app's `EngineConfig`, the only place they cross this boundary.

use rp_core::{RegistFile, hex};
use std::net::IpAddr;
use std::path::Path;

/// The page the app shows for PSN sign-in.
#[uniffi::export]
pub fn psn_login_url() -> String {
    rp_psn::login_url()
}

/// Sony sends the browser here after sign-in, with `?code=` attached. The app watches for it.
#[uniffi::export]
pub fn psn_redirect_url() -> String {
    rp_psn::REDIRECT_URL.to_owned()
}

/// Who signed in to PSN: the base64 account ID pairing needs, and the online ID to show.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PsnAccount {
    pub account_id: String,
    /// The PSN name friends see; `None` when Sony leaves it out.
    pub online_id: Option<String>,
    /// The sign-in is kept in the Keychain, for play over the internet. False where there is no
    /// Keychain or it refused: pairing works all the same, play over the internet does not.
    pub kept: bool,
}

/// Turns the redirect URL (or a bare code) into the signed-in account, and keeps the sign-in
/// in the Keychain (the item `rp psn login` writes) for play over the internet. Where it can't
/// be kept (no Keychain on this platform, or it refused) pairing still works and `kept` is
/// false. It replaces the kept sign-in only with a whole new one, and only once Sony has
/// accepted the code; nothing else of `rp`'s is touched (pairing keys are not read or written).
#[uniffi::export]
pub fn psn_sign_in(redirect: String) -> Result<PsnAccount, PairingError> {
    let code = rp_psn::extract_code(&redirect).map_err(sign_in)?;
    let (who, kept) = crate::remote::account().sign_in_as(&code).map_err(sign_in)?;
    Ok(PsnAccount { account_id: who.account_id, online_id: who.online_id, kept })
}

/// A console that was just paired. `mac` is lowercase hex without separators, the form the
/// console's discovery host-id uses.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairedConsole {
    pub nickname: String,
    pub mac: String,
    pub target: String,
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum PairingError {
    #[error("the console didn't answer")]
    Unreachable,
    /// The console refused the search: its Link Device (PS5) or Add Device (PS4) screen isn't open.
    #[error("the console's pairing screen isn't open")]
    PinScreenNotOpen,
    #[error("wrong code")]
    WrongPin,
    #[error("the console stopped answering")]
    Timeout,
    #[error("{message}")]
    SignIn { message: String },
    #[error("{message}")]
    Other { message: String },
}

fn sign_in(e: rp_psn::Error) -> PairingError {
    PairingError::SignIn { message: e.to_string() }
}

fn other(message: impl Into<String>) -> PairingError {
    PairingError::Other { message: message.into() }
}

/// Pairs with the console at `host` using the 8-digit code on its screen, then saves the keys
/// as `<keys_dir>/<mac>.regist` (mode 0600 on Unix). An existing file for the same console is
/// renamed to `.regist.bak`, never overwritten.
#[uniffi::export]
pub fn pair_console(host: String, pin: String, account_id: String, keys_dir: String) -> Result<PairedConsole, PairingError> {
    let ip: IpAddr = host.parse().map_err(|_| other(format!("not an IP address: {host}")))?;
    let pin = parse_pin(&pin)?;
    let p = rp_core::pair(ip, pin, &account_id).map_err(|e| match e {
        rp_core::PairError::Unreachable => PairingError::Unreachable,
        rp_core::PairError::PinScreenNotOpen => PairingError::PinScreenNotOpen,
        rp_core::PairError::WrongPin => PairingError::WrongPin,
        rp_core::PairError::Timeout => PairingError::Timeout,
        rp_core::PairError::Other(message) => PairingError::Other { message },
    })?;
    let target = format!("{:?}", p.target);
    let mac = hex(&p.mac);
    let saved = RegistFile {
        target: Some(target.clone()),
        nickname: Some(p.nickname.clone()),
        mac: Some(mac.clone()),
        regist_key: p.regist_key,
        rp_key: p.rp_key,
    };
    saved.save(Path::new(&keys_dir)).map_err(|e| other(format!("couldn't save the keys: {e}")))?;
    Ok(PairedConsole { nickname: p.nickname, mac, target })
}

/// A paired console's keys, for `EngineConfig`. `Debug` never shows them.
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct ConsoleKeys {
    pub regist_key: Vec<u8>,
    pub rp_key: Vec<u8>,
}

impl std::fmt::Debug for ConsoleKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConsoleKeys { <redacted> }")
    }
}

/// The keys in `keys_dir` for a console found by discovery: the `.regist` file whose `mac` is
/// its `host_id`; else, only when either side has no MAC, the one whose `nickname` is `name`.
/// `None` when it isn't paired. Reads files; never touches the network.
#[uniffi::export]
pub fn console_keys(keys_dir: String, host_id: Option<String>, name: String) -> Option<ConsoleKeys> {
    let f = RegistFile::find(Path::new(&keys_dir), host_id.as_deref(), &name)?;
    Some(ConsoleKeys { regist_key: f.regist_key.to_vec(), rp_key: f.rp_key.to_vec() })
}

fn parse_pin(pin: &str) -> Result<u32, PairingError> {
    if pin.len() == 8 && pin.bytes().all(|b| b.is_ascii_digit()) {
        pin.parse().map_err(|_| PairingError::WrongPin)
    } else {
        Err(PairingError::WrongPin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_must_be_eight_digits() {
        assert_eq!(parse_pin("01234567").unwrap(), 1_234_567);
        assert!(parse_pin("1234567").is_err());
        assert!(parse_pin("1234 5678").is_err());
        assert!(parse_pin("+1234567").is_err());
    }

    #[test]
    fn redirect_url_matches_rp_psn() {
        assert_eq!(psn_redirect_url(), rp_psn::REDIRECT_URL);
    }

    #[test]
    fn console_keys_reads_what_pairing_saves() {
        let dir = std::env::temp_dir().join(format!("rp-ffi-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let f = RegistFile {
            target: Some("Ps5_1".into()),
            nickname: Some("Living Room".into()),
            mac: Some("aabbccddeeff".into()),
            regist_key: [1; 16],
            rp_key: [2; 16],
        };
        f.save(&dir).unwrap();
        let d = dir.to_string_lossy().into_owned();
        let keys = console_keys(d.clone(), Some("AABBCCDDEEFF".into()), "Other".into()).unwrap();
        assert_eq!((keys.regist_key, keys.rp_key), (vec![1; 16], vec![2; 16]));
        assert!(console_keys(d.clone(), None, "Living Room".into()).is_some());
        assert!(console_keys(d, Some("001122334455".into()), "Living Room".into()).is_none());
        assert_eq!(format!("{:?}", ConsoleKeys { regist_key: vec![7; 16], rp_key: vec![8; 16] }), "ConsoleKeys { <redacted> }");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
