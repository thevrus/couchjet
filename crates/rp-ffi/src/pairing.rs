//! PSN sign-in and pairing for the native apps, with the PIN or through the PSN account.
//! Platform-neutral: the app only shows the sign-in page and the code field.
//!
//! Every call here blocks on the network; the app runs them off the main thread.
//! Sign-in tokens never leave rp-psn (it keeps them in the Keychain). `pair_console` and
//! `pair_console_psn` write the keys straight to the keys directory as a `.regist` file
//! (`rp_core::RegistFile`); `console_keys` reads them back for the app's `EngineConfig`, the
//! only place they cross this boundary.

use crate::EngineFailure;
use crate::remote::{Stage, failure};
use rp_core::{RegistFile, SessionError, hex};
use rp_proto::regist::RegistResult;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard, TryLockError};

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

/// The account ID `pair_console` wants, from a Base64 account ID or a decimal PSN user ID.
/// `None` when it isn't one. Nothing is stored; play over the internet still needs a sign-in.
#[uniffi::export]
pub fn normalize_account_id(input: String) -> Option<String> {
    rp_psn::normalize_account_id(&input)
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
    let (who, kept) = crate::remote::account().sign_in(&code).map_err(sign_in)?;
    Ok(PsnAccount { account_id: who.account_id, online_id: who.online_id, kept: kept.is_ok() })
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

/// Why pairing through the PSN account didn't finish. No variant carries a key, token, account
/// id or console id.
#[derive(Debug, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum PsnPairingError {
    /// A pairing with the console's name (which may be another console of the same name), or
    /// once the console has answered, for its MAC, is already saved. It is left as it is. When
    /// found only after the console registered this device, the new keys are kept beside it in
    /// `<mac>.regist.new`, unused.
    #[error("a pairing with this name or for this console is already saved")]
    AlreadyPaired,
    /// Another `pair_console_psn` in this process is still running: one at a time, so a sheet
    /// closed and opened again can't start a second registration.
    #[error("pairing through PlayStation Network is already running")]
    AlreadyRunning,
    /// The console is not, or no longer, linked to the signed-in account.
    #[error("the console isn't linked to this PlayStation Network account")]
    NotLinked,
    #[error("Remote Play is off on the console")]
    RemotePlayOff,
    /// No sign-in is kept, or Sony no longer accepts it: the person signs in again.
    #[error("sign in to PlayStation Network again")]
    SignInNeeded,
    /// `detail` names the PSN step and status, never an id, token or address.
    #[error("PlayStation Network didn't answer ({detail})")]
    PsnUnavailable { detail: String },
    /// The console didn't join the PSN session or didn't answer the registration.
    #[error("the console didn't answer")]
    Unreachable,
    /// The console answered through PSN, but no direct connection to it could be made.
    #[error("no direct connection to the console from this network")]
    NoPath,
    /// The console registered this device but the keys could not be saved as a pairing. They
    /// are in `<mac>.regist.new` when even that could be written.
    #[error("the keys could not be saved")]
    NotSaved,
    /// Anything else, as a fixed phrase for the log: text from rp-core or rp-psn is not passed
    /// through, so it can never carry a key or id.
    #[error("{detail}")]
    Other { detail: String },
}

impl From<EngineFailure> for PsnPairingError {
    fn from(f: EngineFailure) -> Self {
        match f {
            EngineFailure::SignInNeeded => Self::SignInNeeded,
            EngineFailure::PsnUnavailable { detail } => Self::PsnUnavailable { detail },
            EngineFailure::Unreachable => Self::Unreachable,
            EngineFailure::NoPath => Self::NoPath,
            EngineFailure::RemotePlayOff => Self::RemotePlayOff,
            EngineFailure::Other { .. } | EngineFailure::CannotWake | EngineFailure::Busy | EngineFailure::ConnectionLost => {
                Self::Other { detail: "the PSN session failed".into() }
            }
        }
    }
}

impl From<SessionError> for PsnPairingError {
    fn from(e: SessionError) -> Self {
        match e {
            SessionError::Unreachable => Self::Unreachable,
            SessionError::RemotePlayOff => Self::RemotePlayOff,
            SessionError::Other(_) | SessionError::CannotWake | SessionError::Busy | SessionError::ConnectionLost => {
                Self::Other { detail: "registration failed".into() }
            }
        }
    }
}

/// Pairs with the PS5 `console_id` names (a `PsnLinkedConsole` id) through the signed-in PSN
/// account, without a PIN: a PSN session and a hole punch, then the same registration a PIN
/// pairing does, keyed by the session instead of the PIN. The keys are saved as PIN pairing
/// saves them (`<keys_dir>/<mac>.regist`), so play on the home network reads them unchanged.
///
/// Never replaces a pairing: one already saved under the console's name stops it before PSN is
/// asked, with nothing changed. One found only after the console registered this device (same
/// MAC) is left as it is, and the new keys go to a side file: keys the console handed out are
/// never dropped. Takes a few seconds, up to about two minutes when PSN or the console is slow.
/// One call at a time per process: a second one while the first runs fails at once with
/// `AlreadyRunning`, and never registers. Logs nothing.
#[uniffi::export]
pub fn pair_console_psn(console_id: String, keys_dir: String) -> Result<PairedConsole, PsnPairingError> {
    let _running = one_at_a_time()?;
    let consoles = crate::remote::account().consoles().map_err(|e| failure(&e, Stage::Account))?;
    let console = rp_psn::playable(&consoles, rp_psn::ConsoleRef::Duid(&console_id)).map_err(|e| match e {
        rp_psn::NotPlayable::NotLinked => PsnPairingError::NotLinked,
        rp_psn::NotPlayable::RemotePlayOff(_) => PsnPairingError::RemotePlayOff,
    })?;
    // Never set: the app keeps its setup sheet open until this returns.
    let stop = AtomicBool::new(false);
    register_and_save(Path::new(&keys_dir), &console.name, || {
        let link = crate::remote::link_to(console, &stop, &|| {}, &|_| {})
            .map_err(|e| e.map_or_else(|| PsnPairingError::Other { detail: "stopped".into() }, Into::into))?;
        Ok(rp_core::register_remote(link, &stop)?)
    })
}

/// Held for the whole of a [`pair_console_psn`] call.
static PAIRING: Mutex<()> = Mutex::new(());

/// The [`PAIRING`] lock, or `AlreadyRunning` at once when another call holds it.
fn one_at_a_time() -> Result<MutexGuard<'static, ()>, PsnPairingError> {
    match PAIRING.try_lock() {
        Ok(guard) => Ok(guard),
        // Nothing is kept under the lock, so a panic that poisoned it broke nothing.
        Err(TryLockError::Poisoned(e)) => Ok(e.into_inner()),
        Err(TryLockError::WouldBlock) => Err(PsnPairingError::AlreadyRunning),
    }
}

/// The steps of [`pair_console_psn`] around the registration, which `register` runs and which
/// hands back the console's answer and the PSN link. The link is dropped (leaving the PSN
/// session, a network call) only once the keys are on disk.
fn register_and_save<L>(
    dir: &Path,
    name: &str,
    register: impl FnOnce() -> Result<(RegistResult, L), PsnPairingError>,
) -> Result<PairedConsole, PsnPairingError> {
    // Before PSN: registering adds this device on the console, so a pairing already saved
    // under this name stops it here. A folder that can't be read stops it too.
    let found = RegistFile::existing(dir, None, Some(name))
        .map_err(|e| PsnPairingError::Other { detail: format!("couldn't read the keys folder: {e}") })?;
    if !found.is_empty() {
        return Err(PsnPairingError::AlreadyPaired);
    }
    let (result, link) = register()?;
    let file = RegistFile::from_result(&result);
    let saved = save_new(&file, dir);
    drop(link);
    saved?;
    Ok(PairedConsole {
        nickname: result.server_nickname,
        mac: file.mac.unwrap_or_default(),
        target: file.target.unwrap_or_default(),
    })
}

/// Saves `file` as a new pairing in `dir`. The MAC is known only now, so a pairing already
/// there for the same MAC or nickname is checked for again: it is left alone and the keys go to
/// a side file ([`RegistFile::save_aside`]), as does anything [`RegistFile::save`] fails on.
fn save_new(file: &RegistFile, dir: &Path) -> Result<(), PsnPairingError> {
    // A folder that cannot be read counts as a clash: nothing in it is put at risk.
    let clash = RegistFile::existing(dir, file.mac.as_deref(), file.nickname.as_deref()).map_or(true, |f| !f.is_empty());
    if !clash && file.save(dir).is_ok() {
        return Ok(());
    }
    let _ = file.save_aside(dir);
    Err(if clash { PsnPairingError::AlreadyPaired } else { PsnPairingError::NotSaved })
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

    use rp_proto::target::Target;
    use std::cell::Cell;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rp-ffi-psn-pair-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// What a PS5 answers a registration with. No console or PSN involved.
    fn answer(mac: [u8; 6], nickname: &str, key: u8) -> RegistResult {
        RegistResult {
            target: Target::Ps5_1,
            ap_ssid: String::new(),
            ap_bssid: String::new(),
            ap_key: String::new(),
            ap_name: String::new(),
            server_mac: mac,
            server_nickname: nickname.into(),
            rp_regist_key: [key; 16],
            rp_key_type: 0,
            rp_key: [key + 1; 16],
        }
    }

    const MAC: [u8; 6] = [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];

    /// Stands in for the PSN link: on drop (leaving the PSN session) it records whether the
    /// keys were already on disk.
    struct Link<'a> {
        dir: &'a Path,
        keys_on_disk_at_leave: &'a Cell<Option<bool>>,
    }

    impl Drop for Link<'_> {
        fn drop(&mut self) {
            let any = std::fs::read_dir(self.dir).unwrap().any(|e| {
                let name = e.unwrap().file_name().to_string_lossy().into_owned();
                name.ends_with(".regist") || name.contains(".regist.new")
            });
            self.keys_on_disk_at_leave.set(Some(any));
        }
    }

    #[test]
    fn psn_pairing_saves_keys_as_pin_pairing_does_before_leaving_psn() {
        let dir = temp_dir("fresh");
        let left = Cell::new(None);
        let paired =
            register_and_save(&dir, "Den", || Ok((answer(MAC, "Den", 1), Link { dir: &dir, keys_on_disk_at_leave: &left })))
                .unwrap();
        assert_eq!(paired, PairedConsole { nickname: "Den".into(), mac: "aabbccddeeff".into(), target: "Ps5_1".into() });
        assert_eq!(left.get(), Some(true), "keys saved before the PSN session is left");
        assert_eq!(files(&dir), ["aabbccddeeff.regist"]);
        // What play on the home network reads: the same lookup the app uses after a PIN pairing.
        let keys = console_keys(dir.to_string_lossy().into_owned(), Some("AABBCCDDEEFF".into()), "Den".into()).unwrap();
        assert_eq!((keys.regist_key, keys.rp_key), (vec![1; 16], vec![2; 16]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("aabbccddeeff.regist")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_pairing_saved_under_the_name_stops_it_before_psn_is_asked() {
        let dir = temp_dir("same-name");
        let old = RegistFile::from_result(&answer([1, 2, 3, 4, 5, 6], "Living Room", 7)).to_text();
        std::fs::write(dir.join("old.regist"), &old).unwrap();
        let asked = Cell::new(false);
        let e = register_and_save(&dir, "LIVING ROOM", || -> Result<(RegistResult, ()), _> {
            asked.set(true);
            Err(PsnPairingError::Unreachable)
        })
        .unwrap_err();
        assert_eq!(e, PsnPairingError::AlreadyPaired);
        assert!(!asked.get(), "PSN must not be asked");
        assert_eq!(std::fs::read_to_string(dir.join("old.regist")).unwrap(), old);
        assert_eq!(files(&dir), ["old.regist"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The console was renamed since it was paired: only its answer (its MAC) shows the clash.
    /// The old pairing stays as it was, and the keys the console handed out are kept aside.
    #[test]
    fn a_pairing_for_the_same_console_found_after_registering_keeps_both() {
        let dir = temp_dir("same-mac");
        let old = RegistFile::from_result(&answer(MAC, "Old Name", 7)).to_text();
        std::fs::write(dir.join("aabbccddeeff.regist"), &old).unwrap();
        let left = Cell::new(None);
        let e = register_and_save(&dir, "New Name", || {
            Ok((answer(MAC, "New Name", 1), Link { dir: &dir, keys_on_disk_at_leave: &left }))
        })
        .unwrap_err();
        assert_eq!(e, PsnPairingError::AlreadyPaired);
        assert_eq!(left.get(), Some(true));
        assert_eq!(std::fs::read_to_string(dir.join("aabbccddeeff.regist")).unwrap(), old);
        assert_eq!(files(&dir), ["aabbccddeeff.regist", "aabbccddeeff.regist.new"]);
        let aside = RegistFile::load(&dir.join("aabbccddeeff.regist.new")).unwrap();
        assert_eq!(aside, RegistFile::from_result(&answer(MAC, "New Name", 1)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_registration_saves_nothing() {
        let dir = temp_dir("refused");
        let e = register_and_save(&dir, "Den", || -> Result<(RegistResult, ()), _> {
            Err(SessionError::Other("The console did not accept this PSN account for Remote Play".into()).into())
        })
        .unwrap_err();
        assert_eq!(e, PsnPairingError::Other { detail: "registration failed".into() });
        assert!(files(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_keys_folder_that_cannot_be_read_stops_it_before_psn_is_asked() {
        let dir = temp_dir("not-a-folder");
        // A file where the folder should be.
        let blocked = dir.join("keys");
        std::fs::write(&blocked, "").unwrap();
        let asked = Cell::new(false);
        let e = register_and_save(&blocked, "Den", || -> Result<(RegistResult, ()), _> {
            asked.set(true);
            Err(PsnPairingError::Unreachable)
        })
        .unwrap_err();
        assert!(matches!(&e, PsnPairingError::Other { detail } if detail.starts_with("couldn't read the keys folder")), "{e:?}");
        assert!(!asked.get(), "PSN must not be asked");
        assert_eq!(files(&dir), ["keys"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The pairing can't be written in place (a folder sits where its temporary file goes), so
    /// the keys the console handed out go to the side file.
    #[test]
    fn keys_that_cannot_go_in_place_are_kept_in_the_side_file() {
        let dir = temp_dir("kept-aside");
        std::fs::create_dir(dir.join(".aabbccddeeff.regist.tmp")).unwrap();
        let left = Cell::new(None);
        let e = register_and_save(&dir, "Den", || {
            Ok((answer(MAC, "Den", 1), Link { dir: &dir, keys_on_disk_at_leave: &left }))
        })
        .unwrap_err();
        assert_eq!(e, PsnPairingError::NotSaved);
        assert_eq!(left.get(), Some(true), "keys kept before the PSN session is left");
        assert_eq!(files(&dir), [".aabbccddeeff.regist.tmp", "aabbccddeeff.regist.new"]);
        let aside = RegistFile::load(&dir.join("aabbccddeeff.regist.new")).unwrap();
        assert_eq!(aside, RegistFile::from_result(&answer(MAC, "Den", 1)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The folder turns read-only while the console registers: neither the pairing nor the
    /// side file can be written. Said as `NotSaved`, nothing is written, the link is dropped.
    #[cfg(unix)]
    #[test]
    fn keys_that_cannot_be_written_at_all_are_reported_and_the_link_is_dropped() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("read-only");
        let keys = dir.join("keys");
        std::fs::create_dir(&keys).unwrap();
        let left = Cell::new(None);
        let e = register_and_save(&keys, "Den", || {
            std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o500)).unwrap();
            Ok((answer(MAC, "Den", 1), Link { dir: &keys, keys_on_disk_at_leave: &left }))
        })
        .unwrap_err();
        let written = files(&keys);
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(e, PsnPairingError::NotSaved);
        assert_eq!(left.get(), Some(false), "the link is dropped, with nothing on disk");
        assert!(written.is_empty(), "{written:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_second_pairing_while_one_runs_fails_at_once() {
        let first = one_at_a_time().unwrap();
        assert_eq!(one_at_a_time().unwrap_err(), PsnPairingError::AlreadyRunning);
        std::thread::scope(|s| {
            assert_eq!(s.spawn(|| one_at_a_time().err()).join().unwrap(), Some(PsnPairingError::AlreadyRunning));
        });
        drop(first);
        assert!(one_at_a_time().is_ok());
    }

    #[test]
    fn psn_pairing_errors_name_no_key_or_id() {
        let all = [
            PsnPairingError::AlreadyPaired,
            PsnPairingError::NotLinked,
            PsnPairingError::RemotePlayOff,
            PsnPairingError::SignInNeeded,
            PsnPairingError::from(EngineFailure::PsnUnavailable { detail: "create session: HTTP 503".into() }),
            PsnPairingError::Unreachable,
            PsnPairingError::NoPath,
            PsnPairingError::NotSaved,
            PsnPairingError::from(EngineFailure::Busy),
            PsnPairingError::from(EngineFailure::Other { message: "id 00aa11bb".into() }),
            PsnPairingError::from(SessionError::Other("regist key 0101 for aabbcc".into())),
            PsnPairingError::AlreadyRunning,
        ];
        for e in all {
            let text = format!("{e} {e:?}");
            assert!(!text.contains("0101") && !text.contains("aabbcc") && !text.contains("00aa11bb"), "{text}");
        }
    }

    #[test]
    fn what_went_wrong_on_the_way_to_the_console_keeps_its_meaning() {
        assert_eq!(PsnPairingError::from(EngineFailure::SignInNeeded), PsnPairingError::SignInNeeded);
        assert_eq!(PsnPairingError::from(EngineFailure::RemotePlayOff), PsnPairingError::RemotePlayOff);
        assert_eq!(PsnPairingError::from(EngineFailure::NoPath), PsnPairingError::NoPath);
        assert_eq!(PsnPairingError::from(EngineFailure::Unreachable), PsnPairingError::Unreachable);
        assert_eq!(PsnPairingError::from(SessionError::Unreachable), PsnPairingError::Unreachable);
        assert_eq!(
            PsnPairingError::from(failure(&rp_psn::Error::Status(503), Stage::Console)),
            PsnPairingError::PsnUnavailable { detail: "session: HTTP 503".into() }
        );
    }
}
