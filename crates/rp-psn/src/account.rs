//! A PSN sign-in that lasts: access and refresh tokens kept in the Keychain, refreshed when
//! the access token runs out. The flow is exchange, refresh, expiry from
//! `expires_in`, and refresh once the expiry has passed.
//!
//! Tokens stay inside this crate: no public function returns one, and `Tokens` prints redacted.

use crate::devices::{self, PsnConsole};
use crate::store::{Keychain, TokenStore};
use crate::holepunch;
use crate::http::{Request, SessionCall, Transport, Ureq};
use crate::psn_api;
use crate::remote::{Signal, random, uuid_v4};
use crate::{Error, REDIRECT_URL, SCOPE, account_id_from_user_id};
use serde_json::{Value, json};

/// Refresh this long before the access token expires, so no request starts with a token
/// that dies on the way.
const REFRESH_MARGIN_SECS: u64 = 60;

#[derive(Clone, PartialEq)]
pub(crate) struct Tokens {
    access: String,
    refresh: String,
    /// Unix seconds.
    expires_at: u64,
    account_id: String,
    /// The PSN name, kept so the saved account can be shown without asking Sony again.
    /// `None` for sign-ins saved before it was kept; the next sign-in fills it in.
    online_id: Option<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Tokens {{ expires_at: {}, .. }}", self.expires_at)
    }
}

impl Tokens {
    /// Parses a token endpoint response. A refresh response may leave out `refresh_token`
    /// (the old one stays valid) and never carries the account ID, so both fall back to `old`.
    fn from_response(body: &str, now: u64, old: Option<&Tokens>) -> Result<Tokens, Error> {
        let json: Value = serde_json::from_str(body).map_err(|_| Error::BadResponse("token response is not JSON"))?;
        let access = json["access_token"].as_str().filter(|s| !s.is_empty()).ok_or(Error::BadResponse("no access_token"))?;
        let refresh = json["refresh_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(old.map(|t| t.refresh.as_str()))
            .ok_or(Error::BadResponse("no refresh_token"))?;
        // A missing `expires_in` counts as 0: refresh before the next use.
        let expires_in = json["expires_in"].as_u64().unwrap_or(0);
        Ok(Tokens {
            access: access.to_owned(),
            refresh: refresh.to_owned(),
            expires_at: now.saturating_add(expires_in),
            account_id: old.map(|t| t.account_id.clone()).unwrap_or_default(),
            online_id: old.and_then(|t| t.online_id.clone()),
        })
    }

    fn to_blob(&self) -> Vec<u8> {
        let mut blob = json!({ "v": 1, "access": self.access, "refresh": self.refresh, "expires_at": self.expires_at, "account_id": self.account_id });
        if let Some(online_id) = &self.online_id {
            blob["online_id"] = json!(online_id);
        }
        blob.to_string().into_bytes()
    }

    fn from_blob(blob: &[u8]) -> Option<Tokens> {
        let json: Value = serde_json::from_slice(blob).ok()?;
        (json["v"] == 1).then_some(())?;
        Some(Tokens {
            access: json["access"].as_str()?.to_owned(),
            refresh: json["refresh"].as_str()?.to_owned(),
            expires_at: json["expires_at"].as_u64()?,
            account_id: json["account_id"].as_str()?.to_owned(),
            online_id: json["online_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
        })
    }

    /// Trades the single-use sign-in code for tokens and looks up who signed in.
    pub(crate) fn exchange(http: &dyn Transport, code: &str, now: u64) -> Result<(Tokens, SignedIn), Error> {
        let form = [("grant_type", "authorization_code"), ("code", code), ("scope", SCOPE), ("redirect_uri", REDIRECT_URL)];
        let mut tokens = Tokens::from_response(&http.send(Request::Token(&form))?, now, None)?;
        let info: Value = serde_json::from_str(&http.send(Request::TokenInfo(&tokens.access))?)
            .map_err(|_| Error::BadResponse("account lookup is not JSON"))?;
        let user_id: u64 =
            info["user_id"].as_str().and_then(|s| s.parse().ok()).ok_or(Error::BadResponse("no numeric user_id"))?;
        tokens.account_id = account_id_from_user_id(user_id);
        let online_id = info["online_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        tokens.online_id = online_id.clone();
        let who = SignedIn { account_id: tokens.account_id.clone(), online_id };
        Ok((tokens, who))
    }

    fn stale(&self, now: u64) -> bool {
        now.saturating_add(REFRESH_MARGIN_SECS) >= self.expires_at
    }
}

/// Who signed in: the ID pairing needs and, when Sony sends it, the PSN name to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedIn {
    /// Base64, as pairing takes it.
    pub account_id: String,
    /// The PSN online ID (the name friends see). Not needed to play, so a missing one is fine.
    pub online_id: Option<String>,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The signed-in PSN account, for play away from home. Sign in once; the sign-in is kept in
/// the Keychain (or the app's own store) and renewed as needed until `sign_out` or until Sony ends it.
pub struct Account {
    store: Box<dyn TokenStore>,
    http: Box<dyn Transport>,
    now: fn() -> u64,
}

impl Account {
    /// The account kept in this Mac's Keychain. Makes no request and reads nothing yet.
    pub fn keychain() -> Account {
        Account::with_store(Box::new(Keychain::new()))
    }

    /// The account kept in a store the app supplies, where there is no Keychain (Android).
    pub fn with_store(store: Box<dyn TokenStore>) -> Account {
        Account { store, http: Box::new(Ureq::new()), now: unix_now }
    }

    /// Finishes a sign-in with the code from the redirect URL (see `login_url`,
    /// `extract_code`) and says who signed in, with whether the sign-in could be kept. Pairing
    /// only needs the account ID, so a store that refuses (or a platform with none) does not
    /// undo the sign-in; play away from home then asks to sign in again.
    pub fn sign_in(&self, code: &str) -> Result<(SignedIn, Result<(), Error>), Error> {
        let (tokens, who) = Tokens::exchange(&*self.http, code, (self.now)())?;
        let kept = self.store.save(&tokens.to_blob());
        Ok((who, kept))
    }

    /// Whether a sign-in is saved. Sony may still have ended it; `consoles` finds out.
    pub fn signed_in(&self) -> Result<bool, Error> {
        Ok(self.store.load()?.is_some_and(|blob| Tokens::from_blob(&blob).is_some()))
    }

    /// Who signed in, from the saved sign-in alone: no request. `None` when no sign-in is saved
    /// (or the save is unreadable). The online ID is `None` for sign-ins saved before it was
    /// kept in the blob, until the next sign-in.
    pub fn saved_account(&self) -> Result<Option<SignedIn>, Error> {
        Ok(self
            .store
            .load()?
            .and_then(|blob| Tokens::from_blob(&blob))
            .map(|t| SignedIn { account_id: t.account_id, online_id: t.online_id }))
    }

    /// Forgets the saved sign-in. Fine to call when not signed in.
    pub fn sign_out(&self) -> Result<(), Error> {
        self.store.clear()
    }

    /// The PS5s linked to the account, as PSN knows them (they need not be on or nearby).
    pub fn consoles(&self) -> Result<Vec<PsnConsole>, Error> {
        devices::parse(&self.authorized(&|access| self.http.send(Request::Devices(access)))?)
    }

    /// Runs `send` with the access token, renewing the token first if
    /// it has run out, and once more if PSN refuses it anyway.
    fn authorized(&self, send: &dyn Fn(&str) -> Result<String, Error>) -> Result<String, Error> {
        let tokens = self.fresh_tokens()?;
        match send(&tokens.access) {
            // The token can die early (password change, sign-out elsewhere): renew once.
            Err(Error::Status(401)) => {
                let tokens = self.refresh(&tokens)?;
                send(&tokens.access)
            }
            other => other,
        }
    }

    fn session(&self, call: SessionCall<'_>) -> Result<String, Error> {
        self.authorized(&|access| self.http.send(Request::Session(access, call)))
    }

    /// The host that will push this account's session notifications.
    pub(crate) fn push_host(&self) -> Result<String, Error> {
        let body = self.session(SessionCall::PushHost).map_err(|e| e.at("push host"))?;
        psn_api::parse_ws_fqdn(&body).ok_or(Error::BadResponse("no push host").at("push host"))
    }

    /// Opens the push channel on which PSN reports what happens in a session. Open it before
    /// `create_session`, so that no notification is missed.
    pub(crate) fn open_push(&self) -> Result<crate::push::Push, Error> {
        self.push_over(&crate::push::Push::connect)
    }

    /// [`Account::open_push`] with `connect(host, access)` making the WebSocket.
    fn push_over<T>(&self, connect: &dyn Fn(&str, &str) -> Result<T, Error>) -> Result<T, Error> {
        let host = self.push_host()?;
        let tokens = self.fresh_tokens()?;
        match connect(&host, &tokens.access) {
            Err(Error::Status(401)) => connect(&host, &self.refresh(&tokens)?.access),
            other => other,
        }
        .map_err(|e| e.at("push socket"))
    }

    /// Opens a PSN Remote Play session. `push_context` is a fresh UUIDv4; notifications
    /// about the session arrive on the push channel.
    pub(crate) fn create_session(&self, push_context: &str) -> Result<psn_api::Created, Error> {
        let body = psn_api::session_create_body(push_context);
        let reply = self.session(SessionCall::Create(&body)).map_err(|e| e.at("create session"))?;
        psn_api::parse_session_create(&reply).ok_or(Error::BadResponse("no session id").at("create session"))
    }

    /// Asks `console` to join the session. `data1` and `data2` are 16 fresh random bytes
    /// each; keep them, registration needs them.
    pub(crate) fn start_session(
        &self,
        session: &psn_api::Created,
        console: &PsnConsole,
        data1: &[u8; 16],
        data2: &[u8; 16],
    ) -> Result<(), Error> {
        let body = psn_api::session_start_body(&console.duid, session, data1, data2);
        self.session(SessionCall::Start(&body)).map(drop).map_err(|e| e.at("start"))
    }

    /// Wakes the account's primary PS4 into the session: asks where the user profile service
    /// is, then posts the wake command there. `online_id` is the account's PSN name.
    pub(crate) fn wake_ps4(
        &self,
        session: &psn_api::Created,
        online_id: &str,
        data1: &[u8; 16],
        data2: &[u8; 16],
    ) -> Result<(), Error> {
        let reply = self.session(SessionCall::UserProfile).map_err(|e| e.at("user profile"))?;
        let base = psn_api::parse_user_profile_url(&reply).ok_or(Error::BadResponse("no user profile url").at("user profile"))?;
        let url = psn_api::ps4_wake_url(&base, online_id).ok_or(Error::BadResponse("not a PSN online id").at("wake PS4"))?;
        let body = psn_api::ps4_wake_body(session, data1, data2);
        self.session(SessionCall::WakePs4 { url: &url, body: &body }).map(drop).map_err(|e| match e {
            Error::Status(404) => Error::Remote("PSN found no PS4 to wake: it must be the account's primary PS4, on or in rest mode"),
            e => e.at("wake PS4"),
        })
    }

    /// Sends `message` to `console` through the session.
    pub(crate) fn send_session_message(
        &self,
        session: &psn_api::Created,
        console: &PsnConsole,
        message: &holepunch::Message,
    ) -> Result<(), Error> {
        let url = psn_api::session_message_url(&session.session_id);
        let body = message.envelope(session.account_id, &console.duid, console.platform);
        self.session(SessionCall::Message { url: &url, body: &body }).map(drop).map_err(|e| e.at("message"))
    }

    /// Leaves the session, which ends it for the console too.
    pub(crate) fn leave_session(&self, session: &psn_api::Created) -> Result<(), Error> {
        let url = psn_api::session_leave_url(&session.session_id);
        self.session(SessionCall::Leave { url: &url }).map(drop)
    }

    /// Starts reaching `console` through PSN: opens the push channel and a session, and
    /// waits for the console to join. Takes the account along; the session ends when the
    /// returned value is dropped. Gives up early when `stop` is set (from another thread):
    /// within a fraction of a second while it waits for PSN or the console, and after the
    /// request when one is on its way. A session already made is left.
    pub fn remote(self, console: &PsnConsole, stop: &std::sync::atomic::AtomicBool) -> Result<crate::Remote, Error> {
        let push = self.open_push()?;
        crate::Remote::open(Box::new(self), Box::new(push), console, None, stop)
    }

    fn fresh_tokens(&self) -> Result<Tokens, Error> {
        let blob = self.store.load()?.ok_or(Error::NotSignedIn)?;
        let tokens = Tokens::from_blob(&blob).ok_or(Error::NotSignedIn)?;
        if tokens.stale((self.now)()) { self.refresh(&tokens) } else { Ok(tokens) }
    }

    /// Sony may rotate the refresh token, so the new pair is saved before it is used.
    ///
    /// Because of that rotation, when two processes (the app and `rp`) renew at once the
    /// slower one is refused. That is not an expired sign-in: the winner's tokens are in the
    /// Keychain, so use those, renewing them once if they are stale.
    fn refresh(&self, old: &Tokens) -> Result<Tokens, Error> {
        match self.refresh_with(old) {
            Err(Error::SignInExpired) => match self.store.load()?.and_then(|blob| Tokens::from_blob(&blob)) {
                Some(stored) if stored.refresh != old.refresh => {
                    if stored.stale((self.now)()) { self.refresh_with(&stored) } else { Ok(stored) }
                }
                _ => Err(Error::SignInExpired),
            },
            other => other,
        }
    }

    fn refresh_with(&self, old: &Tokens) -> Result<Tokens, Error> {
        let form =
            [("grant_type", "refresh_token"), ("refresh_token", old.refresh.as_str()), ("scope", SCOPE), ("redirect_uri", REDIRECT_URL)];
        let body = match self.http.send(Request::Token(&form)) {
            // A 400 here means "sign in again".
            Err(Error::Status(400 | 401)) => return Err(Error::SignInExpired),
            other => other?,
        };
        let tokens = Tokens::from_response(&body, (self.now)(), Some(old))?;
        // A sign-out while Sony answered cleared the store: the refreshed pair still serves
        // this call, but it is not saved back over the sign-out.
        if self.store.load()?.is_some() {
            self.store.save(&tokens.to_blob())?;
        }
        Ok(tokens)
    }
}

impl Signal for Account {
    fn create(&self) -> Result<psn_api::Created, Error> {
        self.create_session(&uuid_v4(random()?))
    }

    fn start(&self, session: &psn_api::Created, console: &PsnConsole, data1: &[u8; 16], data2: &[u8; 16]) -> Result<(), Error> {
        self.start_session(session, console, data1, data2)
    }

    fn wake_ps4(&self, session: &psn_api::Created, online_id: &str, data1: &[u8; 16], data2: &[u8; 16]) -> Result<(), Error> {
        Account::wake_ps4(self, session, online_id, data1, data2)
    }

    fn message(&self, session: &psn_api::Created, console: &PsnConsole, message: &holepunch::Message) -> Result<(), Error> {
        self.send_session_message(session, console, message)
    }

    fn leave(&self, session: &psn_api::Created) -> Result<(), Error> {
        self.leave_session(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::memory::MemoryStore;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    const TOKEN: &str = include_str!("../tests/fixtures/token.json");
    const REFRESHED: &str = include_str!("../tests/fixtures/token_refreshed.json");
    const INFO: &str = include_str!("../tests/fixtures/token_info.json");
    const CLIENTS: &str = include_str!("../tests/fixtures/clients.json");
    const NOW: u64 = 1_800_000_000;

    /// Answers requests from a script and records what was asked, with the credential used.
    #[derive(Clone, Default)]
    struct FakeHttp {
        replies: Arc<Mutex<VecDeque<Result<String, Error>>>>,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl FakeHttp {
        fn new(replies: impl IntoIterator<Item = Result<&'static str, Error>>) -> FakeHttp {
            let http = FakeHttp::default();
            http.replies.lock().unwrap().extend(replies.into_iter().map(|r| r.map(str::to_owned)));
            http
        }

        fn seen(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Transport for FakeHttp {
        fn send(&self, req: Request<'_>) -> Result<String, Error> {
            let field = |form: &[(&str, &str)], key| form.iter().find(|(k, _)| *k == key).map_or("", |(_, v)| v).to_owned();
            self.seen.lock().unwrap().push(match req {
                Request::Token(form) => {
                    let grant = field(form, "grant_type");
                    let secret = field(form, if grant == "refresh_token" { "refresh_token" } else { "code" });
                    assert_eq!(field(form, "scope"), SCOPE);
                    assert_eq!(field(form, "redirect_uri"), REDIRECT_URL);
                    format!("token {grant} {secret}")
                }
                Request::TokenInfo(access) => format!("info {access}"),
                Request::Devices(access) => format!("devices {access}"),
                Request::Session(access, call) => match call {
                    SessionCall::PushHost => format!("push-host {access}"),
                    SessionCall::Create(body) => format!("create {access} {body}"),
                    SessionCall::Start(body) => format!("start {access} {body}"),
                    SessionCall::UserProfile => format!("user-profile {access}"),
                    SessionCall::WakePs4 { url, body } => format!("wake-ps4 {access} {url} {body}"),
                    SessionCall::Message { url, body } => format!("message {access} {url} {body}"),
                    SessionCall::Leave { url } => format!("leave {access} {url}"),
                },
            });
            self.replies.lock().unwrap().pop_front().expect("unexpected request")
        }
    }

    fn at_now() -> u64 {
        NOW
    }

    fn two_hours_later() -> u64 {
        NOW + 7200
    }

    fn account(http: &FakeHttp, store: &MemoryStore, now: fn() -> u64) -> Account {
        Account { store: Box::new(store.clone()), http: Box::new(http.clone()), now }
    }

    fn signed_in_store() -> MemoryStore {
        let store = MemoryStore::default();
        let http = FakeHttp::new([Ok(TOKEN), Ok(INFO)]);
        account(&http, &store, at_now).sign_in("CODE").unwrap().1.unwrap();
        store
    }

    fn saved(store: &MemoryStore) -> Tokens {
        Tokens::from_blob(store.0.lock().unwrap().as_ref().unwrap()).unwrap()
    }

    #[test]
    fn sign_in_saves_tokens_and_returns_the_account_id() {
        let (store, http) = (MemoryStore::default(), FakeHttp::new([Ok(TOKEN), Ok(INFO)]));
        let acct = account(&http, &store, at_now);
        assert!(!acct.signed_in().unwrap());

        let (who, kept) = acct.sign_in("CODE").unwrap();
        let id = who.account_id;

        assert!(kept.is_ok());
        assert_eq!(id, account_id_from_user_id(72623859790382856));
        assert_eq!(http.seen(), ["token authorization_code CODE", "info FIXTURE-ACCESS-1"]);
        assert!(acct.signed_in().unwrap());
        let t = saved(&store);
        assert_eq!((t.access.as_str(), t.refresh.as_str()), ("FIXTURE-ACCESS-1", "FIXTURE-REFRESH-1"));
        assert_eq!(t.expires_at, NOW + 3599);
        assert_eq!(t.account_id, id);
    }

    /// What an app's sign-in must leave behind for play away from home to work later.
    #[test]
    fn an_app_sign_in_is_kept_for_later_calls() {
        let (store, http) = (MemoryStore::default(), FakeHttp::new([Ok(TOKEN), Ok(INFO), Ok(CLIENTS)]));
        let acct = account(&http, &store, at_now);

        let (who, kept) = acct.sign_in("CODE").unwrap();

        assert!(kept.is_ok());
        assert_eq!(who.online_id.as_deref(), Some("fixture_user"));
        assert_eq!(saved(&store).account_id, who.account_id);
        assert_eq!(acct.consoles().unwrap().len(), 2);
    }

    /// `rp` and the app keep the sign-in in one Keychain item. Whichever signs in second must
    /// leave a whole, working sign-in there, never an emptied or a partial one.
    #[test]
    fn a_cli_sign_in_and_an_app_sign_in_replace_each_other_whole() {
        let store = signed_in_store(); // `rp psn login`
        let cli = saved(&store);
        let http = FakeHttp::new([Ok(REFRESHED), Ok(INFO), Ok(CLIENTS)]);
        let app = account(&http, &store, at_now);

        let (_, kept) = app.sign_in("APP-CODE").unwrap();

        assert!(kept.is_ok());
        let now = saved(&store);
        assert_ne!(now.access, cli.access);
        assert!(!now.refresh.is_empty() && now.account_id == cli.account_id && now.expires_at >= cli.expires_at);
        // The CLI, reading the item afterwards, is signed in and can list consoles.
        assert_eq!(account(&http, &store, at_now).consoles().unwrap().len(), 2);

        // The reverse: `rp psn login` after the app.
        let http = FakeHttp::new([Ok(TOKEN), Ok(INFO), Ok(CLIENTS)]);
        account(&http, &store, at_now).sign_in("CLI-CODE").unwrap().1.unwrap();
        assert_eq!(saved(&store).access, cli.access);
        assert_eq!(account(&http, &store, at_now).consoles().unwrap().len(), 2);
    }

    /// An app sign-in that Sony refuses must not cost the CLI its sign-in.
    #[test]
    fn a_failed_app_sign_in_leaves_the_kept_sign_in_alone() {
        let store = signed_in_store();
        let before = store.0.lock().unwrap().clone();
        for replies in [vec![Err(Error::Status(400))], vec![Ok(TOKEN), Err(Error::Http("timeout".into()))], vec![Ok("{}")]] {
            let http = FakeHttp::new(replies);
            assert!(account(&http, &store, at_now).sign_in("BAD").is_err());
            assert_eq!(*store.0.lock().unwrap(), before);
        }
    }

    #[test]
    fn the_exchange_reads_the_online_id_and_tolerates_its_absence() {
        let http = FakeHttp::new([Ok(TOKEN), Ok(INFO)]);
        let (_, who) = Tokens::exchange(&http, "CODE", NOW).unwrap();
        assert_eq!(who.account_id, account_id_from_user_id(72623859790382856));
        assert_eq!(who.online_id.as_deref(), Some("fixture_user"));

        let http = FakeHttp::new([Ok(TOKEN), Ok(r#"{"user_id":"72623859790382856"}"#)]);
        assert_eq!(Tokens::exchange(&http, "CODE", NOW).unwrap().1.online_id, None);
    }

    #[test]
    fn a_failed_exchange_saves_nothing() {
        let (store, http) = (MemoryStore::default(), FakeHttp::new([Err(Error::Status(400))]));
        let acct = account(&http, &store, at_now);
        assert!(matches!(acct.sign_in("USED"), Err(Error::Status(400))));
        assert!(!acct.signed_in().unwrap());
    }

    const SESSION_ID: &str = "01234567-89ab-cdef-0123-456789abcdef";
    const CREATED: &str =
        r#"{"remotePlaySessions":[{"sessionId":"01234567-89ab-cdef-0123-456789abcdef","members":[{"accountId":"42"}]}]}"#;

    fn console() -> PsnConsole {
        PsnConsole { name: "PS5-Fixture".into(), duid: "00aa".repeat(16), remote_play: true, platform: crate::Platform::Ps5 }
    }

    #[test]
    fn a_remote_play_session_is_created_started_messaged_and_left() {
        let store = signed_in_store();
        let http = FakeHttp::new([Ok(r#"{"fqdn":"a1.push.playstation.net"}"#), Ok(CREATED), Ok(""), Ok(""), Ok("")]);
        let account = account(&http, &store, at_now);
        assert_eq!(account.push_host().unwrap(), "a1.push.playstation.net");
        let session = account.create_session("11111111-2222-4333-8444-555555555555").unwrap();
        assert_eq!((session.session_id.as_str(), session.account_id), (SESSION_ID, 42));
        account.start_session(&session, &console(), &[1; 16], &[2; 16]).unwrap();
        account.send_session_message(&session, &console(), &holepunch::Message::result(3)).unwrap();
        account.leave_session(&session).unwrap();

        let seen = http.seen();
        assert_eq!(seen[0], "push-host FIXTURE-ACCESS-1");
        assert_eq!(seen[1], format!("create FIXTURE-ACCESS-1 {}", psn_api::session_create_body("11111111-2222-4333-8444-555555555555")));
        assert_eq!(seen[2], format!("start FIXTURE-ACCESS-1 {}", psn_api::session_start_body(&console().duid, &session, &[1; 16], &[2; 16])));
        assert_eq!(
            seen[3],
            format!(
                "message FIXTURE-ACCESS-1 https://web.np.playstation.com/api/sessionManager/v1/remotePlaySessions/{SESSION_ID}/sessionMessage {}",
                holepunch::Message::result(3).envelope(42, &console().duid, crate::Platform::Ps5)
            )
        );
        assert_eq!(
            seen[4],
            format!("leave FIXTURE-ACCESS-1 https://web.np.playstation.com/api/sessionManager/v1/remotePlaySessions/{SESSION_ID}/members/me")
        );
    }

    #[test]
    fn a_ps4_is_woken_through_the_user_profile_service() {
        let store = signed_in_store();
        let profile = r#"{"url":"https://us-prof.np.community.playstation.net/userProfile"}"#;
        let http = FakeHttp::new([Ok(profile), Ok("{}")]);
        let session = psn_api::Created { session_id: SESSION_ID.into(), account_id: 42 };
        account(&http, &store, at_now).wake_ps4(&session, "some_one", &[1; 16], &[2; 16]).unwrap();
        let seen = http.seen();
        assert_eq!(seen[0], "user-profile FIXTURE-ACCESS-1");
        assert_eq!(
            seen[1],
            format!(
                "wake-ps4 FIXTURE-ACCESS-1 https://us-prof.np.community.playstation.net/userProfile/v1/users/some_one/remoteConsole/wakeUp?platform=PS4 {}",
                psn_api::ps4_wake_body(&session, &[1; 16], &[2; 16])
            )
        );
    }

    #[test]
    fn a_ps4_wake_never_sends_the_token_off_playstation_hosts() {
        let store = signed_in_store();
        let session = psn_api::Created { session_id: SESSION_ID.into(), account_id: 42 };
        let http = FakeHttp::new([Ok(r#"{"url":"https://evil.example.com/userProfile"}"#)]);
        assert!(account(&http, &store, at_now).wake_ps4(&session, "someone", &[1; 16], &[2; 16]).is_err());
        assert_eq!(http.seen().len(), 1);
        let http = FakeHttp::new([Ok(r#"{"url":"https://us-prof.np.community.playstation.net"}"#), Err(Error::Status(404))]);
        let e = account(&http, &store, at_now).wake_ps4(&session, "someone", &[1; 16], &[2; 16]).unwrap_err();
        assert!(matches!(e, Error::Remote(_)), "{e}");
    }

    #[test]
    fn session_calls_renew_a_refused_token_once() {
        let (store, http) = (signed_in_store(), FakeHttp::new([Err(Error::Status(401)), Ok(REFRESHED), Ok(CREATED)]));
        account(&http, &store, at_now).create_session("ctx").unwrap();
        let seen = http.seen();
        assert!(seen[0].starts_with("create FIXTURE-ACCESS-1 "));
        assert!(seen[1].starts_with("token refresh_token "));
        assert!(seen[2].starts_with("create ") && !seen[2].starts_with("create FIXTURE-ACCESS-1 "), "retried with the new token");
    }

    #[test]
    fn unusable_session_answers_are_errors_without_their_content() {
        let store = signed_in_store();
        let http = FakeHttp::new([Ok(r#"{"fqdn":"evil.example.com"}"#), Ok(r#"{"remotePlaySessions":[]}"#), Err(Error::Status(403))]);
        let account = account(&http, &store, at_now);
        let shown = format!("{}", account.push_host().unwrap_err());
        assert!(matches!(account.create_session("ctx"), Err(Error::At("create session", e)) if matches!(*e, Error::BadResponse(_))));
        assert!(!shown.contains("evil"), "{shown}");
        let session = psn_api::Created { session_id: SESSION_ID.into(), account_id: 42 };
        assert!(matches!(account.leave_session(&session), Err(Error::Status(403))));
    }

    /// The step `e` names, and the status inside it.
    fn step_and_status(e: Error) -> (&'static str, u16) {
        match e {
            Error::At(step, inner) => match *inner {
                Error::Status(code) => (step, code),
                other => panic!("{step}: {other:?}"),
            },
            other => panic!("no step: {other:?}"),
        }
    }

    /// A refusal at any step of opening play through PSN says which request it was.
    #[test]
    fn a_refusal_names_the_request_that_was_refused() {
        let store = signed_in_store();
        let session = psn_api::Created { session_id: SESSION_ID.into(), account_id: 42 };
        let refused = || FakeHttp::new([Err(Error::Status(403))]);

        let http = refused();
        assert_eq!(step_and_status(account(&http, &store, at_now).push_host().unwrap_err()), ("push host", 403));
        let http = refused();
        assert_eq!(step_and_status(account(&http, &store, at_now).create_session("ctx").err().unwrap()), ("create session", 403));
        let http = refused();
        let e = account(&http, &store, at_now).start_session(&session, &console(), &[1; 16], &[2; 16]).unwrap_err();
        assert_eq!(step_and_status(e), ("start", 403));
        let http = refused();
        let e = account(&http, &store, at_now).send_session_message(&session, &console(), &holepunch::Message::result(3)).unwrap_err();
        assert_eq!(step_and_status(e), ("message", 403));

        // The push host answers; the WebSocket upgrade is refused.
        let http = FakeHttp::new([Ok(r#"{"fqdn":"a1.push.playstation.net"}"#)]);
        let e = account(&http, &store, at_now).push_over::<()>(&|_, _| Err(Error::Status(403))).unwrap_err();
        assert_eq!(step_and_status(e), ("push socket", 403));
        assert_eq!(http.seen(), ["push-host FIXTURE-ACCESS-1"], "a 403 is not retried");

        // What the person sees names the step and the status, nothing else.
        let http = refused();
        let shown = account(&http, &store, at_now).create_session("ctx").err().unwrap().to_string();
        assert_eq!(shown, "create session: PSN request failed: http status: 403");
    }

    /// Naming the step does not get in the way of renewing a refused token, and a token still
    /// refused after renewal is a 401 at that step.
    #[test]
    fn a_refused_token_is_still_renewed_once_at_every_step() {
        let store = signed_in_store();
        let http = FakeHttp::new([Ok(r#"{"fqdn":"a1.push.playstation.net"}"#), Ok(REFRESHED)]);
        let tried = Mutex::new(Vec::new());
        let opened = account(&http, &store, at_now).push_over(&|_, access| {
            tried.lock().unwrap().push(access.to_owned());
            if access == "FIXTURE-ACCESS-1" { Err(Error::Status(401)) } else { Ok(()) }
        });
        assert!(opened.is_ok());
        assert_eq!(*tried.lock().unwrap(), ["FIXTURE-ACCESS-1", "FIXTURE-ACCESS-2"]);

        let store = signed_in_store();
        let http = FakeHttp::new([Err(Error::Status(401)), Ok(REFRESHED), Err(Error::Status(401))]);
        assert_eq!(step_and_status(account(&http, &store, at_now).create_session("ctx").err().unwrap()), ("create session", 401));
    }

    /// Sign-in errors are about the account, not a request: they stay as they are, so callers
    /// that ask the person to sign in again still see them.
    #[test]
    fn sign_in_errors_name_no_step() {
        let (store, http) = (MemoryStore::default(), FakeHttp::default());
        assert!(matches!(account(&http, &store, at_now).create_session("ctx"), Err(Error::NotSignedIn)));
        let (store, http) = (signed_in_store(), FakeHttp::new([Err(Error::Status(400))]));
        assert!(matches!(account(&http, &store, two_hours_later).push_host(), Err(Error::SignInExpired)));
    }

    #[test]
    fn consoles_uses_a_live_token_without_refreshing() {
        let (store, http) = (signed_in_store(), FakeHttp::new([Ok(CLIENTS)]));
        let list = account(&http, &store, at_now).consoles().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(http.seen(), ["devices FIXTURE-ACCESS-1"]);
    }

    #[test]
    fn consoles_refreshes_an_expired_token_and_saves_the_rotated_pair() {
        let (store, http) = (signed_in_store(), FakeHttp::new([Ok(REFRESHED), Ok(CLIENTS)]));
        let account_id = saved(&store).account_id;

        account(&http, &store, two_hours_later).consoles().unwrap();

        assert_eq!(http.seen(), ["token refresh_token FIXTURE-REFRESH-1", "devices FIXTURE-ACCESS-2"]);
        let t = saved(&store);
        assert_eq!((t.access.as_str(), t.refresh.as_str()), ("FIXTURE-ACCESS-2", "FIXTURE-REFRESH-2"));
        assert_eq!(t.expires_at, NOW + 7200 + 3599);
        assert_eq!(t.account_id, account_id);
    }

    #[test]
    fn a_rejected_token_is_refreshed_once_and_the_request_retried() {
        let (store, http) = (signed_in_store(), FakeHttp::new([Err(Error::Status(401)), Ok(REFRESHED), Ok(CLIENTS)]));
        assert_eq!(account(&http, &store, at_now).consoles().unwrap().len(), 2);
        assert_eq!(
            http.seen(),
            ["devices FIXTURE-ACCESS-1", "token refresh_token FIXTURE-REFRESH-1", "devices FIXTURE-ACCESS-2"]
        );

        // A second rejection is reported, not retried forever.
        let http = FakeHttp::new([Err(Error::Status(401)), Ok(REFRESHED), Err(Error::Status(401))]);
        assert!(matches!(account(&http, &store, at_now).consoles(), Err(Error::Status(401))));
    }

    #[test]
    fn a_refused_refresh_means_sign_in_again() {
        let (store, http) = (signed_in_store(), FakeHttp::new([Err(Error::Status(400))]));
        assert!(matches!(account(&http, &store, two_hours_later).consoles(), Err(Error::SignInExpired)));
        // A network failure is not a verdict on the sign-in.
        let http = FakeHttp::new([Err(Error::Http("timeout".into()))]);
        assert!(matches!(account(&http, &store, two_hours_later).consoles(), Err(Error::Http(_))));
        assert_eq!(saved(&store).refresh, "FIXTURE-REFRESH-1");
    }

    /// Another process renewed first: its tokens are in the store, ours are refused.
    #[test]
    fn a_refresh_lost_to_another_process_uses_the_stored_tokens() {
        use crate::store::TokenStore as _;
        let store = signed_in_store();
        let ours = saved(&store);
        let theirs = Tokens::from_response(REFRESHED, NOW + 7200, Some(&ours)).unwrap();
        store.save(&theirs.to_blob()).unwrap();

        // Theirs is still good: no second request.
        let http = FakeHttp::new([Err(Error::Status(400))]);
        let got = account(&http, &store, two_hours_later).refresh(&ours).unwrap();
        assert_eq!(got, theirs);
        assert_eq!(http.seen(), ["token refresh_token FIXTURE-REFRESH-1"]);

        // Theirs has gone stale too: renew once with it, and stop there if that is refused.
        fn a_day_later() -> u64 {
            NOW + 86_400
        }
        let http = FakeHttp::new([Err(Error::Status(400)), Err(Error::Status(400))]);
        assert!(matches!(account(&http, &store, a_day_later).refresh(&ours), Err(Error::SignInExpired)));
        assert_eq!(http.seen(), ["token refresh_token FIXTURE-REFRESH-1", "token refresh_token FIXTURE-REFRESH-2"]);
    }

    #[test]
    fn consoles_without_a_sign_in_makes_no_request() {
        let (store, http) = (MemoryStore::default(), FakeHttp::default());
        assert!(matches!(account(&http, &store, at_now).consoles(), Err(Error::NotSignedIn)));
        store.0.lock().unwrap().replace(b"not json".to_vec());
        assert!(matches!(account(&http, &store, at_now).consoles(), Err(Error::NotSignedIn)));
        assert!(http.seen().is_empty());
    }

    #[test]
    fn the_saved_account_comes_from_the_store_alone() {
        let store = signed_in_store();
        let acct = account(&FakeHttp::default(), &store, at_now);
        let who = acct.saved_account().unwrap().unwrap();
        assert_eq!(who.account_id, account_id_from_user_id(72623859790382856));
        assert_eq!(who.online_id.as_deref(), Some("fixture_user"));
        // A save from before the online ID was kept reads back without one.
        let old = MemoryStore(Arc::new(Mutex::new(Some(
            br#"{"v":1,"access":"A","refresh":"R","expires_at":1,"account_id":"ACC"}"#.to_vec(),
        ))));
        let who = account(&FakeHttp::default(), &old, at_now).saved_account().unwrap().unwrap();
        assert_eq!(who, SignedIn { account_id: "ACC".into(), online_id: None });
        assert!(account(&FakeHttp::default(), &MemoryStore::default(), at_now).saved_account().unwrap().is_none());
    }

    #[test]
    fn sign_out_forgets_the_tokens() {
        let store = signed_in_store();
        let acct = account(&FakeHttp::default(), &store, at_now);
        acct.sign_out().unwrap();
        assert!(!acct.signed_in().unwrap());
        assert!(store.0.lock().unwrap().is_none());
    }

    #[test]
    fn refresh_response_without_a_refresh_token_keeps_the_old_one() {
        let old = saved(&signed_in_store());
        let t = Tokens::from_response(r#"{"access_token":"A3"}"#, NOW, Some(&old)).unwrap();
        assert_eq!((t.access.as_str(), t.refresh.as_str()), ("A3", "FIXTURE-REFRESH-1"));
        assert!(t.stale(NOW), "no expires_in: refresh before next use");
        assert!(Tokens::from_response(r#"{"access_token":"A3"}"#, NOW, None).is_err());
        assert!(Tokens::from_response(r#"{"error":"invalid_grant"}"#, NOW, Some(&old)).is_err());
    }

    #[test]
    fn tokens_go_stale_a_minute_early() {
        let t = saved(&signed_in_store());
        assert!(!t.stale(t.expires_at - REFRESH_MARGIN_SECS - 1));
        assert!(t.stale(t.expires_at - REFRESH_MARGIN_SECS));
    }

    #[test]
    fn debug_output_shows_no_secret() {
        let shown = format!("{:?}", saved(&signed_in_store()));
        assert!(!shown.contains("FIXTURE"), "{shown}");
    }
}
