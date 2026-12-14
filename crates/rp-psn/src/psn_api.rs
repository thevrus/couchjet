//! The PSN REST API: the URLs, request bodies and response parsers of the Remote Play session
//! calls, and the timeouts around them. Wire formats only; no network I/O. `account` decides
//! when to call, `http` sends the requests.
//!
//! The order of a connection: create a PSN session ([`session_create_body`]), ask the console
//! to join ([`session_start_body`]), and later leave it ([`session_leave_url`]). The console's
//! side of the exchange is in `holepunch`; what PSN pushes back is in `push`.
//!
//! A PS4 is asked to join differently: PSN gives it no device id beforehand, so instead of the
//! start command the account's primary PS4 is woken through the user profile service
//! ([`USER_PROFILE_URL`], [`ps4_wake_url`], [`ps4_wake_body`]). Not yet checked against PSN.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::time::Duration;

pub const WS_FQDN_URL: &str = "https://mobile-pushcl.np.communication.playstation.net/np/serveraddr?version=2.1&fields=keepAliveStatus&keepAliveStatusType=3";
pub const SESSION_URL: &str = "https://web.np.playstation.com/api/sessionManager/v1/remotePlaySessions";
pub const COMMAND_URL: &str = "https://web.np.playstation.com/api/cloudAssistedNavigation/v2/users/me/commands";
/// `User-Agent` of the start command.
pub const COMMAND_USER_AGENT: &str = "RpNetHttpUtilImpl";
pub const JSON_CONTENT_TYPE: &str = "application/json; charset=utf-8";
/// Answers with the base URL of the account's user profile service, which wakes a PS4.
pub const USER_PROFILE_URL: &str = "https://asm.np.community.playstation.net/asm/v1/apps/me/baseUrls/userProfile";

/// How long an HTTP call may take.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
pub const SESSION_CREATION_TIMEOUT: Duration = Duration::from_secs(30);
pub const SESSION_START_TIMEOUT: Duration = Duration::from_secs(30);

pub fn session_message_url(session_id: &str) -> String {
    format!("{SESSION_URL}/{session_id}/sessionMessage")
}

/// DELETE this to leave the session.
pub fn session_leave_url(session_id: &str) -> String {
    format!("{SESSION_URL}/{session_id}/members/me")
}

/// The push server's host name from the answer to [`WS_FQDN_URL`]. The sign-in
/// token is sent to that host next, so anything that is not a plain host
/// name under playstation.net is refused.
pub fn parse_ws_fqdn(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let fqdn = v.get("fqdn")?.as_str()?;
    playstation_host(fqdn).then(|| fqdn.to_owned())
}

/// A plain host name under playstation.net: the only hosts the sign-in token may go to.
fn playstation_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() < 254
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && !host.starts_with(['.', '-'])
        && host.ends_with(".playstation.net")
}

/// The user profile service's base URL from the answer to [`USER_PROFILE_URL`]. The sign-in
/// token is sent there next, so it must be `https://` and a playstation.net host, with at most a
/// plain path after it (no query, fragment, port or user info). A trailing `/` is dropped.
pub fn parse_user_profile_url(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let url = v.get("url")?.as_str()?;
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
    let plain_path = path.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
        && !path.split('/').any(|seg| seg == "..");
    (playstation_host(host) && plain_path).then(|| url.trim_end_matches('/').to_owned())
}

/// POST [`ps4_wake_body`] here to wake the account's primary PS4 into the session.
/// `online_id` is the account's PSN name, as the session's creation notice gives it; anything
/// that is not a PSN name (3 to 16 letters, digits, `-` or `_`) is refused, since it goes into
/// the path.
pub fn ps4_wake_url(profile_url: &str, online_id: &str) -> Option<String> {
    let valid = (3..=16).contains(&online_id.len())
        && online_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    valid.then(|| format!("{profile_url}/v1/users/{online_id}/remoteConsole/wakeUp?platform=PS4"))
}

/// Body that wakes a PS4 into the session; `data1` and `data2` as for [`session_start_body`].
pub fn ps4_wake_body(created: &Created, data1: &[u8; 16], data2: &[u8; 16]) -> String {
    format!(
        "{{\"data\":{{\"clientType\":\"Windows\",\"data1\":\"{}\",\"data2\":\"{}\",\"roomId\": 0,\
         \"protocolVer\":\"10.0\",\"sessionId\":\"{}\"}},\"dataTypeSuffix\":\"remotePlay\"}}",
        STANDARD.encode(data1),
        STANDARD.encode(data2),
        created.session_id
    )
}

/// Body that creates the session; `push_context` is a fresh UUIDv4.
pub fn session_create_body(push_context: &str) -> String {
    format!(
        "{{\"remotePlaySessions\":[{{\"members\":[{{\"accountId\":\"me\",\"deviceUniqueId\":\"me\",\
         \"platform\":\"me\",\"pushContexts\":[{{\"pushContextId\":\"{}\"}}]}}]}}]}}",
        escape(push_context)
    )
}

/// The created session: its id and the numeric account id PSN knows us by.
#[derive(Clone, PartialEq, Eq)]
pub struct Created {
    pub(crate) session_id: String,
    pub(crate) account_id: i64,
}

/// Reads the answer to the session creation. The session id goes into URLs and
/// headers afterwards, so it must look like the UUID it is.
pub fn parse_session_create(body: &str) -> Option<Created> {
    let v: Value = serde_json::from_str(body).ok()?;
    let session = v.pointer("/remotePlaySessions/0")?;
    let session_id = session.get("sessionId")?.as_str()?;
    if session_id.len() != 36 || !session_id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return None;
    }
    let account = session.pointer("/members/0/accountId")?;
    let account_id = match account {
        Value::String(s) => s.parse().ok()?,
        other => other.as_i64()?,
    };
    Some(Created { session_id: session_id.to_owned(), account_id })
}

/// Escapes text for embedding in a JSON string.
pub(crate) fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Body of the command that makes the console join the session.
/// `duid` is the console's device id (64 lowercase hex characters); `data1` and `data2` are
/// 16 fresh random bytes each, kept for registration.
pub fn session_start_body(duid: &str, created: &Created, data1: &[u8; 16], data2: &[u8; 16]) -> String {
    let params = format!(
        "{{\"accountId\":{},\"roomId\":0,\"sessionId\":\"{}\",\"clientType\":\"Windows\",\"data1\":\"{}\",\"data2\":\"{}\"}}",
        created.account_id,
        created.session_id,
        STANDARD.encode(data1),
        STANDARD.encode(data2)
    );
    format!(
        "{{\"commandDetail\":{{\"commandType\":\"remotePlay\",\"duid\":\"{duid}\",\"messageDestination\":\"SQS\",\
         \"parameters\":{{\"initialParams\":\"{}\"}},\"platform\":\"PS5\"}}}}",
        escape(&params)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUID: &str = "00000007000a00c00001028700140023aabbccddeeff00112233445566778899";
    const SESSION: &str = "01234567-89ab-cdef-0123-456789abcdef";

    fn created() -> Created {
        Created { session_id: SESSION.into(), account_id: 1234567890123456789 }
    }

    #[test]
    fn session_urls() {
        assert_eq!(
            session_message_url(SESSION),
            "https://web.np.playstation.com/api/sessionManager/v1/remotePlaySessions/01234567-89ab-cdef-0123-456789abcdef/sessionMessage"
        );
        assert!(session_leave_url(SESSION).ends_with("/01234567-89ab-cdef-0123-456789abcdef/members/me"));
    }

    #[test]
    fn the_user_profile_url_must_be_a_plain_playstation_https_url() {
        assert_eq!(
            parse_user_profile_url(r#"{"url":"https://us-prof.np.community.playstation.net/userProfile/"}"#).as_deref(),
            Some("https://us-prof.np.community.playstation.net/userProfile")
        );
        for bad in [
            r#"{"url":"http://us-prof.np.community.playstation.net"}"#,
            r#"{"url":"https://evil.example.com/x.playstation.net"}"#,
            r#"{"url":"https://user@evil.example.com#.playstation.net"}"#,
            r#"{"url":"https://evil.example.com:443.playstation.net"}"#,
            r#"{"url":"https://a.playstation.net/x?y=1"}"#,
            r#"{"url":"https://a.playstation.net/../x"}"#,
            r#"{}"#,
        ] {
            assert_eq!(parse_user_profile_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_ps4_wake_url_takes_only_a_psn_online_id() {
        assert_eq!(
            ps4_wake_url("https://a.playstation.net/p", "Some-one_1").as_deref(),
            Some("https://a.playstation.net/p/v1/users/Some-one_1/remoteConsole/wakeUp?platform=PS4")
        );
        for bad in ["", "ab", "a/../b", "some one", "seventeen-chars-x", "a?b=c"] {
            assert_eq!(ps4_wake_url("https://a.playstation.net/p", bad), None, "{bad}");
        }
    }

    #[test]
    fn ps4_wake_body_matches_the_reference_template() {
        let body = ps4_wake_body(&created(), &[1; 16], &[2; 16]);
        assert_eq!(
            body,
            format!(
                "{{\"data\":{{\"clientType\":\"Windows\",\"data1\":\"{}\",\"data2\":\"{}\",\"roomId\": 0,\"protocolVer\":\"10.0\",\
                 \"sessionId\":\"{}\"}},\"dataTypeSuffix\":\"remotePlay\"}}",
                STANDARD.encode([1; 16]),
                STANDARD.encode([2; 16]),
                created().session_id
            )
        );
        serde_json::from_str::<Value>(&body).unwrap();
    }

    #[test]
    fn the_push_host_must_be_a_playstation_host_name() {
        assert_eq!(
            parse_ws_fqdn(r#"{"fqdn":"sgp1.push.np.communication.playstation.net","keepAliveStatus":3}"#).as_deref(),
            Some("sgp1.push.np.communication.playstation.net")
        );
        for bad in [
            r#"{"fqdn":"evil.example.com"}"#,
            r#"{"fqdn":"evil.example.com/x.playstation.net"}"#,
            r#"{"fqdn":"user@evil.example.com#.playstation.net"}"#,
            r#"{"fqdn":".playstation.net"}"#,
            r#"{"fqdn":7}"#,
            r#"{}"#,
            "not json",
        ] {
            assert_eq!(parse_ws_fqdn(bad), None, "{bad}");
        }
    }

    #[test]
    fn session_create_body_matches_the_reference_template() {
        assert_eq!(
            session_create_body("11111111-2222-4333-8444-555555555555"),
            r#"{"remotePlaySessions":[{"members":[{"accountId":"me","deviceUniqueId":"me","platform":"me","pushContexts":[{"pushContextId":"11111111-2222-4333-8444-555555555555"}]}]}]}"#
        );
    }

    #[test]
    fn session_create_response_gives_the_session_and_account() {
        let body = format!(r#"{{"remotePlaySessions":[{{"sessionId":"{SESSION}","members":[{{"accountId":"1234567890123456789"}}]}}]}}"#);
        assert!(parse_session_create(&body) == Some(created()));
        // The account id may also come as a number.
        let body = format!(r#"{{"remotePlaySessions":[{{"sessionId":"{SESSION}","members":[{{"accountId":42}}]}}]}}"#);
        assert_eq!(parse_session_create(&body).map(|c| c.account_id), Some(42));
        // A session id that would not be safe in a URL is refused.
        let body = r#"{"remotePlaySessions":[{"sessionId":"../../../../users/me/x?aaaaaaaaaaaaaaaaaa","members":[{"accountId":42}]}]}"#;
        assert!(parse_session_create(body).is_none());
        assert!(parse_session_create(r#"{"remotePlaySessions":[]}"#).is_none());
        assert!(parse_session_create("").is_none());
    }

    #[test]
    fn session_start_body_matches_the_reference_template() {
        let body = session_start_body(DUID, &created(), &[0; 16], &[0xff; 16]);
        assert_eq!(
            body,
            format!(
                "{{\"commandDetail\":{{\"commandType\":\"remotePlay\",\"duid\":\"{DUID}\",\"messageDestination\":\"SQS\",\
                 \"parameters\":{{\"initialParams\":\"{{\\\"accountId\\\":1234567890123456789,\\\"roomId\\\":0,\
                 \\\"sessionId\\\":\\\"{SESSION}\\\",\\\"clientType\\\":\\\"Windows\\\",\
                 \\\"data1\\\":\\\"AAAAAAAAAAAAAAAAAAAAAA==\\\",\\\"data2\\\":\\\"/////////////////////w==\\\"}}\"}},\
                 \"platform\":\"PS5\"}}}}"
            )
        );
        // It is valid JSON, and the inner parameters are too once unescaped.
        let v: Value = serde_json::from_str(&body).unwrap();
        let inner = v.pointer("/commandDetail/parameters/initialParams").unwrap().as_str().unwrap();
        let inner: Value = serde_json::from_str(inner).unwrap();
        assert_eq!(inner["accountId"], 1234567890123456789i64);
    }
}
