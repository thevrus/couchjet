//! Play over the internet: the consoles linked to the signed-in PSN account, and the way to one
//! of them (a PSN session and a hole punch) that `EngineStream::start_remote` plays through.
//!
//! Every call here blocks on the network; the app runs them off the main thread. Tokens stay in
//! rp-psn's store: the Keychain item `rp psn login` shares, or on Android the app's own
//! [`PsnTokenStore`]; nothing here signs out or clears it, so the
//! app can never cost `rp` its sign-in. Nothing here logs.

use crate::EngineFailure;
use rp_core::RemoteLink;
use rp_psn::{Account, PsnConsole, TokenStore};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// A console linked to the signed-in account. It need not be on, or anywhere near.
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct PsnLinkedConsole {
    /// Names the console to `EngineStream::start_remote`. Not a credential, but it is the
    /// console's own id: keep it in memory only, out of logs and saved settings. For the
    /// account's main PS4 it is [`MAIN_PS4_ID`]: PSN lists no PS4s and gives one no id.
    pub id: String,
    /// The console's name as set on the console; the same name discovery reports on the LAN.
    /// The name is all that ties the two together, and names are not unique: a friend's
    /// console of the same name that this device paired looks the same as this one. The main
    /// PS4 has no name PSN knows, so it reads simply "PS4".
    pub name: String,
    /// Remote Play is turned on in the console's settings.
    pub remote_play: bool,
    /// The console is a PS5 (not a PS4): gates HDR asks and the failure wording.
    pub is_ps5: bool,
}

/// The `id` of the account's main PS4 in `psn_consoles` and `start_remote`/`pair_console_psn`.
/// PSN lists no PS4s, so there is no device id to hand the app; this says "the primary PS4".
pub(crate) const MAIN_PS4_ID: &str = "ps4-main";

/// The id stays out of logs.
impl std::fmt::Debug for PsnLinkedConsole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PsnLinkedConsole")
            .field("name", &self.name)
            .field("remote_play", &self.remote_play)
            .field("is_ps5", &self.is_ps5)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum PsnError {
    /// No sign-in is kept, or Sony no longer accepts it: the person signs in again.
    #[error("sign in to PlayStation Network again")]
    SignInNeeded,
    /// PSN didn't answer or answered something unexpected: try again later.
    #[error("PlayStation Network didn't answer")]
    Unavailable,
}

/// Where the app keeps the PSN sign-in on a platform without a Keychain (Android: an
/// AES-GCM key in the Android keystore over a file kept out of backups). Holds one opaque
/// blob. Must not log it, and errors must not include it.
#[uniffi::export(foreign)]
pub trait PsnTokenStore: Send + Sync {
    /// The kept blob, or None when nothing is kept.
    fn load(&self) -> Result<Option<Vec<u8>>, PsnStoreError>;
    fn save(&self, blob: Vec<u8>) -> Result<(), PsnStoreError>;
    fn clear(&self) -> Result<(), PsnStoreError>;
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum PsnStoreError {
    /// The store could not be read or written. Words for a person, without the blob.
    #[error("{reason}")]
    Failed { reason: String },
}

static TOKEN_STORE: OnceLock<Arc<dyn PsnTokenStore>> = OnceLock::new();

/// Gives the sign-in a home where there is no Keychain. Call once at app start, before
/// `psn_sign_in`; later calls are ignored. Apple apps don't call it: the Keychain is used.
#[uniffi::export]
pub fn psn_use_token_store(store: Arc<dyn PsnTokenStore>) {
    let _ = TOKEN_STORE.set(store);
}

struct AppStore(Arc<dyn PsnTokenStore>);

impl TokenStore for AppStore {
    fn load(&self) -> Result<Option<Vec<u8>>, rp_psn::Error> {
        self.0.load().map_err(store_error)
    }
    fn save(&self, blob: &[u8]) -> Result<(), rp_psn::Error> {
        self.0.save(blob.to_vec()).map_err(store_error)
    }
    fn clear(&self) -> Result<(), rp_psn::Error> {
        self.0.clear().map_err(store_error)
    }
}

fn store_error(e: PsnStoreError) -> rp_psn::Error {
    rp_psn::Error::Store(e.to_string())
}

/// The signed-in account: in the app's store when it gave one, the Keychain otherwise.
pub(crate) fn account() -> Account {
    match TOKEN_STORE.get() {
        Some(store) => Account::with_store(Box::new(AppStore(store.clone()))),
        None => Account::keychain(),
    }
}

/// The consoles linked to the signed-in account, as PSN lists them, plus the account's main
/// PS4 last: PSN lists no PS4s, so it comes from rp-psn's `PsnConsole::main_ps4` under
/// [`MAIN_PS4_ID`]. Playing it wakes it (rp-psn asks PSN to); it is not checked against a live
/// PS4 yet.
#[uniffi::export]
pub fn psn_consoles() -> Result<Vec<PsnLinkedConsole>, PsnError> {
    let consoles = account().consoles().map_err(|e| match failure(&e, Stage::Account) {
        EngineFailure::SignInNeeded => PsnError::SignInNeeded,
        _ => PsnError::Unavailable,
    })?;
    let mut out: Vec<PsnLinkedConsole> = consoles
        .into_iter()
        .map(|c| PsnLinkedConsole { id: c.duid, name: c.name, remote_play: c.remote_play, is_ps5: c.platform == rp_psn::Platform::Ps5 })
        .collect();
    let ps4 = PsnConsole::main_ps4();
    out.push(PsnLinkedConsole { id: MAIN_PS4_ID.to_owned(), name: ps4.name, remote_play: ps4.remote_play, is_ps5: false });
    Ok(out)
}

/// Who signed in, from the kept sign-in alone (no request): the account to pair with and the
/// PSN name to show. `None` when no sign-in is kept or the store cannot be read; the app shows
/// its signed-out state either way. The sign-in's one owner is the token store, so the app
/// keeps no copy of its own.
#[uniffi::export]
pub fn psn_account() -> Option<crate::pairing::PsnAccount> {
    let who = account().saved_account().ok().flatten()?;
    Some(crate::pairing::PsnAccount { account_id: who.account_id, online_id: who.online_id, kept: true })
}

/// Forgets the kept sign-in in the token store, so play over the internet asks to sign in
/// again. A token refresh still answering for an earlier call is not saved back (rp-psn).
#[uniffi::export]
pub fn psn_sign_out() -> Result<(), PsnError> {
    account().sign_out().map_err(|e| match failure(&e, Stage::Account) {
        EngineFailure::SignInNeeded => PsnError::SignInNeeded,
        _ => PsnError::Unavailable,
    })
}

/// PSN sessions this process has open or is opening. One is counted from before PSN is asked
/// for it until it has been left.
static OPEN: AtomicUsize = AtomicUsize::new(0);

/// Counts one PSN session in [`OPEN`] for as long as it lives.
struct Open;

impl Open {
    fn new() -> Open {
        OPEN.fetch_add(1, Ordering::SeqCst);
        Open
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, Ordering::SeqCst);
    }
}

/// For the app's quit, after it has stopped its streams: waits until every PSN session of this
/// process has been left, `timeout_ms` at most. A session that is not left stays open on
/// Sony's side until PSN times it out. True when none is left open.
#[uniffi::export]
pub fn psn_wait_left(timeout_ms: u32) -> bool {
    wait_left(Duration::from_millis(timeout_ms.into()), &AtomicBool::new(false))
}

/// Waits until no PSN session of this process is open, `limit` at most and no longer than
/// until `stop` is set. True when none is open.
fn wait_left(limit: Duration, stop: &AtomicBool) -> bool {
    let deadline = Instant::now() + limit;
    while OPEN.load(Ordering::SeqCst) > 0 {
        if Instant::now() >= deadline || stop.load(Ordering::SeqCst) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// How long a new attempt waits for the session of a stream that was just stopped to be left
/// (the engine winds the stream down first). After that it goes ahead: the old session may
/// belong to a stream that is still playing in another window.
const LEAVE_WAIT: Duration = Duration::from_secs(3);

/// Where on the way to the console an error came up. rp-psn's `Remote` error only carries
/// words, so what it means for the person is told by the step that failed.
#[derive(Clone, Copy)]
pub(crate) enum Stage {
    /// Asking PSN about the account.
    Account,
    /// The PSN session the console is asked to join.
    Console,
    /// The hole punch.
    Path,
}

pub(crate) fn failure(e: &rp_psn::Error, stage: Stage) -> EngineFailure {
    use rp_psn::Error as E;
    match e {
        // A Keychain that refuses leaves no sign-in to use; signing in again writes a new item.
        e if e.needs_sign_in() => EngineFailure::SignInNeeded,
        E::NotSignedIn | E::SignInExpired | E::Store(_) => unreachable!("rp-psn counts these as needing a sign-in"),
        E::Remote(_) => match stage {
            Stage::Path => EngineFailure::NoPath,
            Stage::Account | Stage::Console => EngineFailure::Unreachable,
        },
        E::Http(_) | E::Status(_) | E::BadResponse(_) | E::NoCode => EngineFailure::PsnUnavailable { detail: detail(e, stage) },
        // The request is named in the detail; what the error means is the inner error's.
        E::At(_, inner) => match failure(inner, stage) {
            EngineFailure::PsnUnavailable { .. } => EngineFailure::PsnUnavailable { detail: detail(e, stage) },
            other => other,
        },
    }
}

/// What PSN did, short enough for a failure screen: the request that failed when rp-psn names
/// it, else the stage. `Http` text is left out: it can carry the request URL, which names the
/// session.
fn detail(e: &rp_psn::Error, stage: Stage) -> String {
    use rp_psn::Error as E;
    let (step, e) = match e {
        E::At(step, inner) => (*step, &**inner),
        e => (
            match stage {
                Stage::Account => "account",
                Stage::Console => "session",
                Stage::Path => "path",
            },
            e,
        ),
    };
    match e {
        E::Status(code) => format!("{step}: HTTP {code}"),
        E::BadResponse(what) => format!("{step}: {what}"),
        E::Http(_) => format!("{step}: no answer"),
        _ => step.to_owned(),
    }
}

/// The console `id` names among the account's, if it can be played. [`MAIN_PS4_ID`] names the
/// account's main PS4, which is not in the account's list: callers that need an owned console
/// check for it first (see `link`).
pub(crate) fn pick<'a>(consoles: &'a [PsnConsole], id: &str) -> Result<&'a PsnConsole, EngineFailure> {
    rp_psn::playable(consoles, rp_psn::ConsoleRef::Duid(id)).map_err(|e| match e {
        rp_psn::NotPlayable::NotLinked => EngineFailure::NotLinked,
        rp_psn::NotPlayable::RemotePlayOff(_) => EngineFailure::RemotePlayOff,
    })
}

/// One attempt at a time opens a PSN session: a second one (a quick Try Again) waits here until
/// the first has handed its session over to play or has left it. Without this, an attempt that
/// was stopped while a request to PSN was on its way could still have a session open when the
/// next one asks for its own.
static OPENING: Mutex<()> = Mutex::new(());

/// Takes [`OPENING`], looking at `stop` while it waits. `None`: stopped.
fn opening(stop: &AtomicBool) -> Option<std::sync::MutexGuard<'static, ()>> {
    loop {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        match OPENING.try_lock() {
            Ok(guard) => return Some(guard),
            // Nothing is kept under the lock, so a panic that poisoned it broke nothing.
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// A PSN session with the console and the first hole punched. Takes a few seconds, up to about
/// two minutes when PSN or the console is slow. `finding_path` is called when the console has
/// joined and the punch begins.
///
/// `Err(None)`: `stop` was set. Waiting for PSN, for the console and for the punch all give up
/// within a fraction of a second; only a request already on its way to PSN is waited for.
/// However this returns, the PSN session is left on Sony's side unless it is handed back inside
/// the link: rp-psn's `Remote` leaves when dropped, and every early return here drops it.
pub(crate) fn link(
    id: &str,
    stop: &AtomicBool,
    finding_path: &dyn Fn(),
    path_found: &dyn Fn(bool),
) -> Result<RemoteLink, Option<EngineFailure>> {
    let consoles = account().consoles().map_err(|e| failure(&e, Stage::Account))?;
    if id == MAIN_PS4_ID {
        let ps4 = PsnConsole::main_ps4();
        return link_to(&ps4, stop, finding_path, path_found);
    }
    link_to(pick(&consoles, id)?, stop, finding_path, path_found)
}

/// [`link`] to a console already picked from the account's list.
pub(crate) fn link_to(
    console: &PsnConsole,
    stop: &AtomicBool,
    finding_path: &dyn Fn(),
    path_found: &dyn Fn(bool),
) -> Result<RemoteLink, Option<EngineFailure>> {
    let stopped = || stop.load(Ordering::SeqCst);
    // Declared before the session so that they outlive it: on an early return the session is
    // left first, then it stops counting as open, then the next attempt may start.
    let _opening = opening(stop).ok_or(None)?;
    // A Try Again right after stopping a stream: let that stream's session be left first.
    wait_left(LEAVE_WAIT, stop);
    if stopped() {
        return Err(None);
    }
    let open = Open::new();
    let mut remote = account().remote(console, stop).map_err(|e| (!stopped()).then(|| failure(&e, Stage::Console)))?;
    if stopped() {
        return Err(None);
    }
    finding_path();
    let punched = remote.punch(stop).map_err(|e| (!stopped()).then(|| failure(&e, Stage::Path)))?;
    path_found(punched.same_network);
    // The play session owns the PSN session from here: it is left when play drops this.
    Ok(RemoteLink::new(Held { remote, _open: open }, punched))
}

/// A PSN session in play. Fields drop in order: the session is left, then stops counting.
struct Held {
    remote: rp_psn::Remote,
    _open: Open,
}

impl rp_core::PsnSession for Held {
    fn regist_secret(&self) -> rp_psn::RegistSecret {
        self.remote.regist_secret()
    }

    fn platform(&self) -> rp_psn::Platform {
        self.remote.platform()
    }

    /// The words are for the person; rp-psn's own may name a server.
    fn punch(&mut self, stop: &AtomicBool) -> Result<std::net::UdpSocket, String> {
        self.remote.punch(stop).map(|p| p.socket).map_err(|_| "Couldn't find a path to your PlayStation from this network.".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rp_psn::Error as E;

    #[test]
    fn a_missing_or_ended_sign_in_asks_to_sign_in_again_at_every_step() {
        for stage in [Stage::Account, Stage::Console, Stage::Path] {
            for e in [E::NotSignedIn, E::SignInExpired, E::Store("denied".into()), E::Status(401)] {
                assert_eq!(failure(&e, stage), EngineFailure::SignInNeeded, "{e:?}");
            }
        }
    }

    /// The same rp-psn error means "the console isn't answering" before the punch and "no way
    /// through this network" during it.
    #[test]
    fn what_went_wrong_reaching_the_console_depends_on_the_step() {
        assert_eq!(failure(&E::Remote("the console did not join"), Stage::Console), EngineFailure::Unreachable);
        assert_eq!(failure(&E::Remote("no direct connection"), Stage::Path), EngineFailure::NoPath);
    }

    #[test]
    fn psn_trouble_is_not_blamed_on_the_sign_in_or_the_console() {
        for e in [E::Http("timeout".into()), E::Status(503), E::BadResponse("no session id")] {
            assert!(matches!(failure(&e, Stage::Console), EngineFailure::PsnUnavailable { .. }), "{e:?}");
        }
    }

    #[test]
    fn psn_trouble_names_the_step_and_status_but_not_the_request() {
        let says = |e: E| match failure(&e, Stage::Console) {
            EngineFailure::PsnUnavailable { detail } => detail,
            f => panic!("{f:?}"),
        };
        assert_eq!(says(E::Status(403)), "session: HTTP 403");
        assert_eq!(says(E::BadResponse("no session id")), "session: no session id");
        assert_eq!(says(E::Http("https://example.invalid/sessions/secret: timeout".into())), "session: no answer");
    }

    fn at(step: &'static str, e: E) -> E {
        E::At(step, Box::new(e))
    }

    /// A refusal names the PSN request that was refused, so a live failure says which one.
    #[test]
    fn psn_trouble_names_the_request_that_failed() {
        for (step, stage) in [
            ("push host", Stage::Console),
            ("push socket", Stage::Console),
            ("create session", Stage::Console),
            ("start", Stage::Console),
            ("message", Stage::Console),
            ("message", Stage::Path),
        ] {
            assert_eq!(failure(&at(step, E::Status(403)), stage), EngineFailure::PsnUnavailable { detail: format!("{step}: HTTP 403") });
        }
        let says = |e: E| match failure(&e, Stage::Console) {
            EngineFailure::PsnUnavailable { detail } => detail,
            f => panic!("{f:?}"),
        };
        assert_eq!(says(at("create session", E::BadResponse("no session id"))), "create session: no session id");
        assert_eq!(says(at("push socket", E::Http("push channel: https://example.invalid/secret".into()))), "push socket: no answer");
    }

    #[test]
    fn a_refused_token_at_a_named_request_still_asks_to_sign_in_again() {
        for stage in [Stage::Console, Stage::Path] {
            for step in ["push host", "push socket", "create session", "start", "message"] {
                assert_eq!(failure(&at(step, E::Status(401)), stage), EngineFailure::SignInNeeded, "{step}");
            }
        }
    }

    fn console(duid: &str, remote_play: bool) -> PsnConsole {
        PsnConsole { name: "PS5".into(), duid: duid.into(), remote_play, platform: rp_psn::Platform::Ps5 }
    }

    #[test]
    fn picks_the_console_by_id_and_refuses_one_that_cannot_play() {
        let list = [console("aa01", true), console("bb02", false)];
        assert_eq!(pick(&list, "AA01").unwrap().duid, "aa01");
        assert_eq!(pick(&list, "bb02"), Err(EngineFailure::RemotePlayOff));
        // Unlinked since the app listed it.
        assert_eq!(pick(&list, "cc03"), Err(EngineFailure::NotLinked));
    }

    #[test]
    fn the_console_id_stays_out_of_debug_output() {
        let c = PsnLinkedConsole { id: "00aa11bb".into(), name: "Den".into(), remote_play: true, is_ps5: true };
        let text = format!("{c:?}");
        assert!(text.contains("Den") && !text.contains("00aa11bb"), "{text}");
    }

    /// One test for both statics, so nothing else in this process moves them meanwhile: a
    /// second attempt waits while one is opening and gives up when stopped, and the quit wait
    /// sees a session until it is dropped.
    #[test]
    fn one_attempt_opens_at_a_time_and_quit_waits_for_open_sessions() {
        let stop = AtomicBool::new(false);
        let first = opening(&stop).expect("free");
        std::thread::scope(|s| {
            let second = s.spawn(|| opening(&stop).is_some());
            std::thread::sleep(Duration::from_millis(120));
            assert!(!second.is_finished(), "the second attempt must wait");
            stop.store(true, Ordering::SeqCst);
            assert!(!second.join().unwrap(), "stopped while waiting");
        });
        drop(first);
        assert!(opening(&AtomicBool::new(false)).is_some());

        assert!(psn_wait_left(0));
        let open = Open::new();
        assert!(!psn_wait_left(30));
        // A retry waits for the old session to be left, and no longer than its own stop.
        let started = Instant::now();
        assert!(!wait_left(Duration::from_secs(3), &AtomicBool::new(true)));
        assert!(started.elapsed() < Duration::from_secs(1));
        std::thread::scope(|s| {
            let retry = s.spawn(|| wait_left(Duration::from_secs(3), &AtomicBool::new(false)));
            std::thread::sleep(Duration::from_millis(60));
            assert!(!retry.is_finished(), "the retry must wait for the leave");
            drop(open);
            assert!(retry.join().unwrap());
        });
        assert!(psn_wait_left(0));
    }
}
