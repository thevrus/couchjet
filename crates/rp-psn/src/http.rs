//! The PSN requests this crate makes, over HTTPS. The calls are token exchange and refresh, the
//! `user_id` lookup, the console list and the Remote Play session calls. The agent's 20 s
//! timeout applies to all of them.
//!
//! This module defines the port (`Transport`, `Request`) that `account` talks to, and `Ureq`, the
//! adapter that sends the requests.

use crate::psn_api::{COMMAND_URL, COMMAND_USER_AGENT, JSON_CONTENT_TYPE, SESSION_URL, USER_PROFILE_URL, WS_FQDN_URL};
use crate::{CLIENT_ID, CLIENT_SECRET, Error, TOKEN_URL};
use base64::{Engine as _, engine::general_purpose::STANDARD};

pub(crate) enum Request<'a> {
    /// POST the form to the token endpoint (code exchange or refresh).
    Token(&'a [(&'a str, &'a str)]),
    /// Look up who an access token belongs to.
    TokenInfo(&'a str),
    /// List the account's consoles.
    Devices(&'a str),
    /// A call that sets up play through PSN, with the access token as bearer.
    Session(&'a str, SessionCall<'a>),
}

/// The calls of a PSN Remote Play session.
/// Bodies and URLs come from `crate::psn_api`.
#[derive(Clone, Copy)]
pub(crate) enum SessionCall<'a> {
    /// Which host serves our push notifications (`get_websocket_fqdn`).
    PushHost,
    /// `http_create_session`.
    Create(&'a str),
    /// `http_start_session`.
    Start(&'a str),
    /// Where the user profile service is, which wakes a PS4.
    UserProfile,
    /// `http_ps4_session_wakeup`: POST the body to the wake URL.
    WakePs4 { url: &'a str, body: &'a str },
    /// `http_send_session_message`.
    Message { url: &'a str, body: &'a str },
    /// `deleteSession`.
    Leave { url: &'a str },
}

/// Returns the response body, or `Error::Status` for a non-2xx answer.
pub(crate) trait Transport: Send + Sync {
    fn send(&self, req: Request<'_>) -> Result<String, Error>;
}

/// Lists PS5s only.
const DEVICES_URL: &str = "https://web.np.playstation.com/api/cloudAssistedNavigation/v2/users/me/clients\
                           ?platform=PS5&includeFields=device&limit=10&offset=0";

pub(crate) struct Ureq {
    agent: ureq::Agent,
    basic: String,
}

impl Ureq {
    pub(crate) fn new() -> Ureq {
        Ureq { agent: crate::agent(), basic: format!("Basic {}", STANDARD.encode(format!("{CLIENT_ID}:{CLIENT_SECRET}"))) }
    }
}

/// Errors carry a status code or ureq's own description, never a request or response body.
fn err(e: ureq::Error) -> Error {
    match e {
        ureq::Error::StatusCode(code) => Error::Status(code),
        // BadUri's Display prints the full URI, and the token rides in the path: never show it.
        ureq::Error::BadUri(_) => Error::Http("bad uri".into()),
        e => Error::Http(e.to_string()),
    }
}

impl Transport for Ureq {
    fn send(&self, req: Request<'_>) -> Result<String, Error> {
        let mut response = match req {
            Request::Token(form) => self.agent.post(TOKEN_URL).header("Authorization", &self.basic).send_form(form.iter().copied()),
            Request::TokenInfo(access) => {
                self.agent.get(format!("{TOKEN_URL}/{access}")).header("Authorization", &self.basic).call()
            }
            Request::Devices(access) => self
                .agent
                .get(DEVICES_URL)
                .header("Accept-Language", "jp")
                .header("Authorization", format!("Bearer {access}"))
                .call(),
            Request::Session(access, call) => {
                let bearer = format!("Bearer {access}");
                let post = |url: &str| self.agent.post(url).header("Authorization", &bearer).header("Content-Type", JSON_CONTENT_TYPE);
                match call {
                    SessionCall::PushHost => self.agent.get(WS_FQDN_URL).header("Authorization", &bearer).call(),
                    SessionCall::Create(body) => post(SESSION_URL).send(body),
                    SessionCall::Start(body) => post(COMMAND_URL).header("User-Agent", COMMAND_USER_AGENT).send(body),
                    SessionCall::UserProfile => {
                        self.agent.get(USER_PROFILE_URL).header("Authorization", &bearer).header("User-Agent", COMMAND_USER_AGENT).call()
                    }
                    SessionCall::WakePs4 { url, body } => post(url).header("User-Agent", COMMAND_USER_AGENT).send(body),
                    SessionCall::Message { url, body } => post(url).send(body),
                    SessionCall::Leave { url } => {
                        self.agent.delete(url).header("Authorization", &bearer).header("Content-Type", JSON_CONTENT_TYPE).call()
                    }
                }
            }
        }
        .map_err(err)?;
        response.body_mut().read_to_string().map_err(err)
    }
}
