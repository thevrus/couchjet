//! PSN sign-in. `fetch_account_id` is the one-off form that pairing needs; `Account` keeps
//! the sign-in (for play away from home) and lists the account's consoles.
//!
//! Tokens never leave this crate. They are never logged or returned, and rest only in the
//! macOS Keychain (`Account`); `fetch_account_id` does not store them at all.

mod account;
mod devices;
mod holepunch;
mod http;
mod nat;
mod psn_api;
mod push;
mod remote;
mod store;
mod stun_io;

pub use account::{Account, SignedIn};
pub use devices::{ConsoleRef, NotPlayable, Platform, PsnConsole, playable};
pub use nat::{NatCheck, NatMapping, nat_check, nat_check_default};
pub use remote::{Punched, RegistSecret, Remote};
pub use store::TokenStore;

use base64::{Engine as _, engine::general_purpose::{STANDARD, STANDARD_NO_PAD}};

const CLIENT_ID: &str = "ba495a24-818c-472b-b12d-ff231c1b5745";
const CLIENT_SECRET: &str = "mvaiZkRsAsI1IBkY";
const TOKEN_URL: &str = "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/token";
pub const REDIRECT_URL: &str = "https://remoteplay.dl.playstation.net/remoteplay/redirect";
const SCOPE: &str = "psn:clientapp referenceDataService:countryConfig.read \
pushNotification:webSocket.desktop.connect sessionManager:remotePlaySession.system.update";

#[derive(Debug)]
pub enum Error {
    NoCode,
    Http(String),
    /// PSN answered with this HTTP status.
    Status(u16),
    BadResponse(&'static str),
    /// No sign-in is saved.
    NotSignedIn,
    /// Sony no longer accepts the saved sign-in; the person must sign in again.
    SignInExpired,
    /// The Keychain refused or failed.
    Store(String),
    /// Reaching the console through PSN did not work out; says why in plain words.
    Remote(&'static str),
    /// A `Status`, `Http` or `BadResponse` from one of the requests that set up play through
    /// PSN, with the request named: "push host", "push socket", "create session", "start" or
    /// "message". The name is fixed text, never an id, token or address.
    At(&'static str, Box<Error>),
}

impl Error {
    /// The saved sign-in is missing, ended, or could not be read, or PSN refused it: signing in
    /// again is the way on. Every shell asks for that on exactly these errors.
    pub fn needs_sign_in(&self) -> bool {
        match self {
            Error::NotSignedIn | Error::SignInExpired | Error::Store(_) | Error::Status(401) => true,
            Error::At(_, inner) => inner.needs_sign_in(),
            _ => false,
        }
    }

    /// Names the request a request error came from. Sign-in and Keychain errors are about the
    /// account, not the request, and stay as they are.
    pub(crate) fn at(self, step: &'static str) -> Error {
        match self {
            Error::Status(_) | Error::Http(_) | Error::BadResponse(_) => Error::At(step, Box::new(self)),
            e => e,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoCode => write!(f, "no `code=` found; paste the full redirect URL"),
            Error::Http(e) => write!(f, "PSN request failed: {e}"),
            Error::Status(code) => write!(f, "PSN request failed: http status: {code}"),
            Error::BadResponse(what) => write!(f, "unexpected PSN response: {what}"),
            Error::NotSignedIn => write!(f, "not signed in to PSN"),
            Error::SignInExpired => write!(f, "the PSN sign-in has expired; sign in again"),
            Error::Store(e) => write!(f, "token store: {e}"),
            Error::Remote(why) => f.write_str(why),
            Error::At(step, e) => write!(f, "{step}: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// The URL to open in a browser. After sign-in Sony redirects to
/// `REDIRECT_URL?code=...`; that page may show an error, which is fine,
/// because only the address bar matters.
///
/// It carries a fresh device ID (`duid`): a sign-in without one works for the session API but
/// is refused (403) when the push WebSocket opens, so play over the internet can't start.
pub fn login_url() -> String {
    format!(
        "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/authorize\
         ?service_entity=urn:service-entity:psn&response_type=code&client_id={CLIENT_ID}\
         &redirect_uri={REDIRECT_URL}&scope={}&duid={}&request_locale=en_US&ui=pr&service_logo=ps\
         &layout_type=popup&smcid=remoteplay&prompt=always&PlatformPrivacyWs1=minimal",
        SCOPE.replace(' ', "%20"),
        client_duid(),
    )
}

/// What the device ID of a Remote Play client looks like: this fixed prefix, then 16 random bytes.
const DUID_PREFIX: &str = "0000000700410080";

/// A new client device ID, 48 hex digits. Only the sign-in uses it; nothing keeps it.
fn client_duid() -> String {
    let mut bytes = [0u8; 16];
    // Without random numbers, a fixed ID is still better than none.
    let _ = getrandom::fill(&mut bytes);
    let mut id = String::from(DUID_PREFIX);
    for b in bytes {
        id.push_str(&format!("{b:02x}"));
    }
    id
}

/// Accepts either the full redirect URL or the bare code.
///
/// A URL counts only when it is exactly [`REDIRECT_URL`] with one `code` parameter. A code
/// pasted from any other page, a second `code`, or Sony's `error=` beside a code is refused.
/// `error_code=` is a different parameter and does not count as that error.
pub fn extract_code(input: &str) -> Result<String, Error> {
    let s = input.trim();
    let code = if s.contains(['/', '?', '=', ' ']) {
        let (base, query) = s.split_once('?').ok_or(Error::NoCode)?;
        if base != REDIRECT_URL {
            return Err(Error::NoCode);
        }
        // Only the exact `code` query parameter; `error_code=` and friends don't count.
        let query = query.split('#').next().unwrap_or("");
        let mut codes = query.split('&').filter_map(|kv| kv.strip_prefix("code="));
        let code = codes.next().ok_or(Error::NoCode)?;
        if codes.next().is_some() || query.split('&').any(|kv| kv.starts_with("error=")) {
            return Err(Error::NoCode);
        }
        code
    } else {
        s
    };
    if code.is_empty() || code.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Err(Error::NoCode)
    } else {
        Ok(code.to_owned())
    }
}

/// The account ID pairing wants, from the Base64 form or the decimal PSN user ID.
///
/// The user ID is the same 8 bytes, little-endian, that [`account_id_from_user_id`] encodes.
/// Zero, a blank, and anything that is not those 8 bytes is `None`. Nothing is stored: a
/// typed ID sets up a console on the local network, and play over the internet still needs
/// a sign-in.
pub fn normalize_account_id(input: &str) -> Option<String> {
    let value = input.trim();
    if value.is_empty() {
        return None;
    }
    if value.bytes().all(|b| b.is_ascii_digit()) {
        let number: u64 = value.parse().ok()?;
        if number == 0 {
            return None;
        }
        return Some(account_id_from_user_id(number));
    }
    let bytes = STANDARD.decode(value).or_else(|_| STANDARD_NO_PAD.decode(value)).ok()?;
    if bytes.len() != 8 || bytes.iter().all(|b| *b == 0) {
        return None;
    }
    Some(STANDARD.encode(bytes))
}

/// Remote Play's account ID: the numeric PSN user_id as 8 bytes little-endian, base64.
pub fn account_id_from_user_id(user_id: u64) -> String {
    STANDARD.encode(user_id.to_le_bytes())
}

/// HTTP agent that verifies TLS with the OS trust store. The bundled
/// webpki-roots verifier rejects servers that send only their leaf certificate
/// (`UnknownIssuer`); on macOS, iOS and Windows the OS verifier fetches the missing
/// intermediates. On Linux it falls back to webpki over the system CA bundle, so
/// leaf-only chains still fail there. Like a browser, it also trusts user- or
/// MDM-installed roots, so a local interception CA can see the OAuth exchange.
fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig};
    ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        // The account lookup carries the access token in the URL path: never let a redirect
        // or a typo send it over plain HTTP.
        .https_only(true)
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .new_agent()
}

/// The same trust as [`agent`], for the one connection that is not HTTPS through ureq (the
/// push WebSocket): the OS verifier decides. Kept here so the TLS policy is in one place.
fn tls_config() -> Result<std::sync::Arc<rustls::ClientConfig>, rustls::Error> {
    use rustls_platform_verifier::ConfigVerifierExt as _;
    rustls::ClientConfig::with_platform_verifier().map(std::sync::Arc::new)
}

/// Exchanges the sign-in code for a token, looks up `user_id`, and returns the account ID.
/// Nothing is saved; use `Account::sign_in` to stay signed in.
pub fn fetch_account_id(code: &str) -> Result<String, Error> {
    account::Tokens::exchange(&http::Ureq::new(), code, 0).map(|(_, who)| who.account_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_id_is_le_base64() {
        // 0x0102030405060708 → bytes 08 07 06 05 04 03 02 01
        assert_eq!(account_id_from_user_id(0x0102030405060708), "CAcGBQQDAgE=");
        assert_eq!(STANDARD.decode(account_id_from_user_id(42)).unwrap(), 42u64.to_le_bytes());
    }

    #[test]
    fn extracts_code_from_url_or_bare() {
        assert_eq!(extract_code(&format!("{REDIRECT_URL}?code=AbC123&cid=x")).unwrap(), "AbC123");
        assert_eq!(extract_code("  v3_AbC  ").unwrap(), "v3_AbC");
        assert!(extract_code(REDIRECT_URL).is_err());
        assert!(extract_code("").is_err());
        assert!(extract_code(&format!("{REDIRECT_URL}?error_code=4165&error=access_denied")).is_err());
        assert_eq!(extract_code(&format!("{REDIRECT_URL}?error_code=1&code=Real#frag")).unwrap(), "Real");
        // A code from any other page, a repeated code, or Sony's error beside a code.
        assert!(extract_code("https://example.invalid/?code=AbC123").is_err());
        assert!(extract_code(&format!("{REDIRECT_URL}/unexpected?code=AbC123")).is_err());
        assert!(extract_code(&format!("{REDIRECT_URL}?code=one&code=two")).is_err());
        assert!(extract_code(&format!("{REDIRECT_URL}?code=one&error=access_denied")).is_err());
        assert!(extract_code("code=AbC123").is_err());
        assert!(extract_code("v3_AbC\u{0001}").is_err());
    }

    #[test]
    fn normalize_account_id_accepts_the_decimal_and_the_base64() {
        let id = account_id_from_user_id(42);
        assert_eq!(normalize_account_id("42").as_deref(), Some(id.as_str()));
        assert_eq!(normalize_account_id(" 42 ").as_deref(), Some(id.as_str()));
        assert_eq!(normalize_account_id(&id).as_deref(), Some(id.as_str()));
        let unpadded = id.trim_end_matches('=');
        assert_ne!(unpadded, id.as_str());
        assert_eq!(normalize_account_id(unpadded).as_deref(), Some(id.as_str()));
        assert_eq!(
            normalize_account_id(&account_id_from_user_id(0x0102030405060708)).as_deref(),
            Some("CAcGBQQDAgE=")
        );
        let zeros = STANDARD.encode([0u8; 8]);
        for bad in ["", "  ", "0", "00", "myname", "AQIDBA==", zeros.as_str(), "99999999999999999999"] {
            assert_eq!(normalize_account_id(bad), None, "{bad}");
        }
    }

    /// Network test: `cargo test -p rp-psn -- --ignored`.
    #[test]
    #[ignore]
    fn agent_accepts_leaf_only_chain() {
        let r = agent().get("https://incomplete-chain.badssl.com/").call();
        assert!(r.is_ok(), "OS verifier should fetch the missing intermediate: {r:?}");
    }

    #[test]
    fn login_url_has_no_raw_spaces() {
        let u = login_url();
        assert!(!u.contains(' '));
        assert!(u.contains(CLIENT_ID));
    }

    #[test]
    fn login_url_carries_a_fresh_client_duid() {
        let duid = |u: String| u.split("&duid=").nth(1).and_then(|r| r.split('&').next()).map(str::to_owned);
        let (a, b) = (duid(login_url()).unwrap(), duid(login_url()).unwrap());
        assert_eq!(a.len(), 48);
        assert!(a.starts_with(DUID_PREFIX) && a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b, "each sign-in gets its own ID");
    }
}
