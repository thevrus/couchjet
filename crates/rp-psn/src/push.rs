//! The push-notification channel: a WebSocket on which PSN tells us what happens in our
//! Remote Play session (the console joined, its messages, the session ended). It sends the request
//! headers, a ping every 5 s, and giving up when a ping goes unanswered for 5 s.
//!
//! TLS is rustls with the OS verifier, as for the HTTPS calls. The sign-in token goes into
//! the upgrade request and nowhere else; errors name what failed, never what was sent or
//! received. Not yet checked against PSN.

use crate::Error;
use crate::holepunch;
use crate::psn_api::HTTP_TIMEOUT;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};
use tungstenite::client::ClientRequestBuilder;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{HandshakeError, Message, WebSocket};

/// Headers of the WebSocket upgrade request, besides `Authorization: Bearer`.
pub const WS_HEADERS: [(&str, &str); 8] = [
    ("Sec-WebSocket-Protocol", "np-pushpacket"),
    ("User-Agent", "WebSocket++/0.8.2"),
    ("X-PSN-APP-TYPE", "REMOTE_PLAY"),
    ("X-PSN-APP-VER", "RemotePlay/1.0"),
    ("X-PSN-KEEP-ALIVE-STATUS-TYPE", "3"),
    ("X-PSN-OS-VER", "Windows/10.0"),
    ("X-PSN-PROTOCOL-VERSION", "2.1"),
    ("X-PSN-RECONNECTION", "false"),
];

pub const WS_PING_INTERVAL: Duration = Duration::from_secs(5);

/// The WebSocket URL for the host name PSN assigned us.
pub fn ws_url(fqdn: &str) -> String {
    format!("wss://{fqdn}/np/pushNotification")
}

/// What PSN pushed over the WebSocket.
#[derive(Clone, PartialEq, Eq)]
pub enum Notification {
    /// Our session exists. `online_id` is the account's PSN name, which a PS4 wake needs.
    SessionCreated { online_id: Option<String> },
    /// A member joined; `duid` is its device id when the notice names one. The console's
    /// join carries the console's id.
    MemberCreated { duid: Option<String> },
    MemberDeleted,
    /// The console published its registration secret. None if it could not be decoded.
    CustomData1(Option<[u8; 16]>),
    /// A message from the console. None if it could not be read.
    SessionMessage(Option<holepunch::Message>),
    /// A session ended; compare the id with ours before giving up.
    SessionDeleted { session_id: Option<String> },
    Other,
}

impl std::fmt::Debug for Notification {
    /// Only which kind it is: the registration secret, device ids and session ids these
    /// carry must never reach a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Notification::SessionCreated { .. } => "SessionCreated",
            Notification::MemberCreated { .. } => "MemberCreated",
            Notification::MemberDeleted => "MemberDeleted",
            Notification::CustomData1(Some(_)) => "CustomData1",
            Notification::CustomData1(None) => "CustomData1(unreadable)",
            Notification::SessionMessage(Some(_)) => "SessionMessage",
            Notification::SessionMessage(None) => "SessionMessage(unreadable)",
            Notification::SessionDeleted { .. } => "SessionDeleted",
            Notification::Other => "Other",
        })
    }
}

impl Notification {
    /// Reads one WebSocket text or binary frame. None if it is not a notification.
    pub fn parse(text: &str) -> Option<Notification> {
        let v: Value = serde_json::from_str(text).ok()?;
        let text_at = |pointer: &str| v.pointer(pointer).and_then(Value::as_str);
        Some(match v.get("dataType")?.as_str()? {
            "psn:sessionManager:sys:remotePlaySession:created" => {
                Notification::SessionCreated { online_id: text_at("/to/onlineId").map(str::to_owned) }
            }
            "psn:sessionManager:sys:rps:members:created" => {
                Notification::MemberCreated { duid: text_at("/body/data/members/0/deviceUniqueId").map(str::to_owned) }
            }
            "psn:sessionManager:sys:rps:members:deleted" => Notification::MemberDeleted,
            "psn:sessionManager:sys:rps:customData1:updated" => {
                Notification::CustomData1(text_at("/body/data/customData1").and_then(decode_custom_data1))
            }
            "psn:sessionManager:sys:rps:sessionMessage:created" => {
                Notification::SessionMessage(text_at("/body/data/sessionMessage/payload").and_then(holepunch::Message::parse))
            }
            "psn:sessionManager:sys:remotePlaySession:deleted" => {
                Notification::SessionDeleted { session_id: text_at("/body/data/sessionId").map(str::to_owned) }
            }
            _ => Notification::Other,
        })
    }
}

/// Decodes the custom data: base64 twice over; 16 bytes, with up to 4 extra ignored.
pub fn decode_custom_data1(text: &str) -> Option<[u8; 16]> {
    let once = STANDARD.decode(text).ok()?;
    let twice = STANDARD.decode(once).ok()?;
    if !(16..=20).contains(&twice.len()) {
        return None;
    }
    twice[..16].try_into().ok()
}

/// The largest message or frame accepted from the push server.
const MESSAGE_MAX: usize = 64 * 1024;

/// What the WebSocket runs over: TLS to PSN, or plain TCP to a test server.
pub(crate) trait Wire: Read + Write + Send {
    fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()>;
}

impl Wire for TcpStream {
    fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        TcpStream::set_read_timeout(self, Some(timeout))
    }
}

impl Wire for rustls::StreamOwned<rustls::ClientConnection, TcpStream> {
    fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.sock.set_read_timeout(Some(timeout))
    }
}

fn failed(what: &'static str) -> Error {
    Error::Http(format!("push channel: {what}"))
}

/// An open push channel. Call [`Push::next`] often: it also keeps the channel alive.
pub struct Push {
    ws: WebSocket<Box<dyn Wire>>,
    ping_every: Duration,
    last_ping: Instant,
    awaiting_pong: bool,
}

impl Push {
    /// Connects to `host` (from `Account::push_host`, already checked to be a PlayStation
    /// host name) over TLS and upgrades to a WebSocket.
    pub(crate) fn connect(host: &str, access: &str) -> Result<Push, Error> {
        let addrs = (host, 443).to_socket_addrs().map_err(|_| failed("host not found"))?;
        let tcp = addrs
            .into_iter()
            .find_map(|addr| TcpStream::connect_timeout(&addr, HTTP_TIMEOUT).ok())
            .ok_or(failed("could not connect"))?;
        tcp.set_write_timeout(Some(HTTP_TIMEOUT)).map_err(|_| failed("socket"))?;
        let config = crate::tls_config().map_err(|_| failed("TLS setup"))?;
        let name = rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| failed("bad host name"))?;
        let tls = rustls::ClientConnection::new(config, name).map_err(|_| failed("TLS setup"))?;
        Push::over(Box::new(rustls::StreamOwned::new(tls, tcp)), host, access)
    }

    /// The WebSocket upgrade on an established stream.
    pub(crate) fn over(mut stream: Box<dyn Wire>, host: &str, access: &str) -> Result<Push, Error> {
        stream.set_read_timeout(HTTP_TIMEOUT).map_err(|_| failed("socket"))?;
        let uri = ws_url(host).parse().map_err(|_| failed("bad host name"))?;
        let mut request = ClientRequestBuilder::new(uri).with_header("Authorization", format!("Bearer {access}"));
        for (name, value) in WS_HEADERS {
            request = request.with_header(name, value);
        }
        // Notifications are a few hundred bytes of JSON; nothing PSN sends needs more.
        let limits = WebSocketConfig::default().max_message_size(Some(MESSAGE_MAX)).max_frame_size(Some(MESSAGE_MAX));
        let (ws, _) = tungstenite::client::client_with_config(request, stream, Some(limits)).map_err(|e| match e {
            // A refused token shows up here; the caller renews it and tries once more.
            HandshakeError::Failure(tungstenite::Error::Http(response)) => Error::Status(response.status().as_u16()),
            HandshakeError::Failure(tungstenite::Error::Io(_)) | HandshakeError::Interrupted(_) => failed("no answer"),
            HandshakeError::Failure(_) => failed("upgrade refused"),
        })?;
        Ok(Push { ws, ping_every: WS_PING_INTERVAL, last_ping: Instant::now(), awaiting_pong: false })
    }

    /// The next notification, waiting up to `wait` for one. `Ok(None)` when none came.
    /// An error means the channel is gone.
    pub fn next(&mut self, wait: Duration) -> Result<Option<Notification>, Error> {
        let deadline = Instant::now() + wait;
        loop {
            let now = Instant::now();
            let since_ping = now.saturating_duration_since(self.last_ping);
            if since_ping >= self.ping_every {
                if self.awaiting_pong {
                    return Err(failed("PSN stopped answering"));
                }
                self.ws.send(Message::Ping(Vec::new().into())).map_err(|_| failed("send failed"))?;
                self.last_ping = now;
                self.awaiting_pong = true;
                continue;
            }
            let left = deadline.saturating_duration_since(now);
            if left.is_zero() {
                return Ok(None);
            }
            let timeout = left.min(self.ping_every - since_ping).max(Duration::from_millis(1));
            self.ws.get_mut().set_read_timeout(timeout).map_err(|_| failed("socket"))?;
            let text = match self.ws.read() {
                Ok(Message::Text(text)) => text.as_str().to_owned(),
                Ok(Message::Binary(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
                Ok(Message::Pong(_)) => {
                    self.awaiting_pong = false;
                    continue;
                }
                // tungstenite queued the pong; make sure it leaves now.
                Ok(Message::Ping(_)) => {
                    let _ = self.ws.flush();
                    continue;
                }
                Ok(Message::Frame(_)) => continue,
                Ok(Message::Close(_)) | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    return Err(failed("closed by PSN"));
                }
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
                Err(_) => return Err(failed("connection lost")),
            };
            if let Some(notification) = Notification::parse(&text) {
                return Ok(Some(notification));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use tungstenite::handshake::server::{Request, Response};

    const DUID: &str = "00000007000a00c00001028700140023aabbccddeeff00112233445566778899";
    const SESSION: &str = "01234567-89ab-cdef-0123-456789abcdef";

    /// A console OFFER the way it arrives: `localPeerAddr` has no value.
    const CONSOLE_OFFER: &str = "ver=1.0, type=text, body={\"action\":\"OFFER\",\"reqId\":3,\"error\":0,\"connRequest\":{\"sid\":777,\"peerSid\":0,\
        \"skey\":\"AAAAAAAAAAAAAAAAAAAAAA==\",\"natType\":2,\"candidate\":[\
        {\"type\":\"STATIC\",\"addr\":\"198.51.100.9\",\"mappedAddr\":\"0.0.0.0\",\"port\":9303,\"mappedPort\":0},\
        {\"type\":\"LOCAL\",\"addr\":\"192.168.1.50\",\"mappedAddr\":\"0.0.0.0\",\"port\":9303,\"mappedPort\":0},\
        {\"type\":\"LOCAL\",\"addr\":\"fe80::1\",\"mappedAddr\":\"\",\"port\":9303,\"mappedPort\":0}],\
        \"defaultRouteMacAddr\":\"aa:bb:cc:dd:ee:ff\",\"localPeerAddr\":,\"localHashedId\":\"AQEBAQEBAQEBAQEBAQEBAQEBAQE=\"}}";

    #[test]
    fn the_push_url_names_the_host() {
        assert_eq!(ws_url("ps5.np.playstation.net"), "wss://ps5.np.playstation.net/np/pushNotification");
    }

    fn notice(data_type: &str, data: &str) -> String {
        format!(r#"{{"dataType":"{data_type}","to":{{"onlineId":"someone"}},"body":{{"data":{data}}}}}"#)
    }

    #[test]
    fn notifications_are_told_apart() {
        let parse = |t: &str, d: &str| Notification::parse(&notice(t, d)).unwrap();
        assert_eq!(
            parse("psn:sessionManager:sys:remotePlaySession:created", "{}"),
            Notification::SessionCreated { online_id: Some("someone".into()) }
        );
        assert_eq!(
            parse("psn:sessionManager:sys:rps:members:created", &format!(r#"{{"members":[{{"deviceUniqueId":"{DUID}"}}]}}"#)),
            Notification::MemberCreated { duid: Some(DUID.into()) }
        );
        assert_eq!(parse("psn:sessionManager:sys:rps:members:created", "{}"), Notification::MemberCreated { duid: None });
        assert_eq!(parse("psn:sessionManager:sys:rps:members:deleted", "{}"), Notification::MemberDeleted);
        assert_eq!(
            parse("psn:sessionManager:sys:remotePlaySession:deleted", &format!(r#"{{"sessionId":"{SESSION}"}}"#)),
            Notification::SessionDeleted { session_id: Some(SESSION.into()) }
        );
        assert_eq!(parse("psn:something:else", "{}"), Notification::Other);
        assert_eq!(Notification::parse(r#"{"no":"type"}"#), None);
        assert_eq!(Notification::parse("pong"), None);

        let payload = serde_json::to_string(CONSOLE_OFFER).unwrap();
        let n = parse("psn:sessionManager:sys:rps:sessionMessage:created", &format!(r#"{{"sessionMessage":{{"payload":{payload}}}}}"#));
        assert_eq!(n, Notification::SessionMessage(holepunch::Message::parse(CONSOLE_OFFER)));
        assert!(matches!(n, Notification::SessionMessage(Some(_))));
        let n = parse("psn:sessionManager:sys:rps:sessionMessage:created", r#"{"sessionMessage":{"payload":"junk"}}"#);
        assert_eq!(n, Notification::SessionMessage(None));
    }

    #[test]
    fn custom_data1_is_base64_twice() {
        let secret: [u8; 16] = std::array::from_fn(|i| i as u8 + 1);
        let wrap = |bytes: &[u8]| STANDARD.encode(STANDARD.encode(bytes));
        assert_eq!(decode_custom_data1(&wrap(&secret)), Some(secret));
        assert_eq!(wrap(&secret).len(), 32);
        // Up to four extra bytes are ignored; fewer than 16, or more than 20, is refused.
        assert_eq!(decode_custom_data1(&wrap(&[&secret[..], &[9; 4]].concat())), Some(secret));
        assert_eq!(decode_custom_data1(&wrap(&[&secret[..], &[9; 5]].concat())), None);
        assert_eq!(decode_custom_data1(&wrap(&secret[..15])), None);
        assert_eq!(decode_custom_data1(&STANDARD.encode(secret)), None, "only once encoded");
        assert_eq!(decode_custom_data1("***"), None);
        let n = Notification::parse(&notice("psn:sessionManager:sys:rps:customData1:updated", &format!(r#"{{"customData1":"{}"}}"#, wrap(&secret))));
        assert_eq!(n, Some(Notification::CustomData1(Some(secret))));
    }

    #[test]
    fn secrets_and_ids_do_not_show_when_printed() {
        let secret = format!("{:?}", Notification::CustomData1(Some([0x11; 16])));
        assert!(!secret.contains("17") && !secret.contains("11"), "{secret}");
        let member = format!("{:?}", Notification::MemberCreated { duid: Some(DUID.into()) });
        assert!(!member.contains("0000") && !member.contains("aabb"), "{member}");
        let deleted = format!("{:?}", Notification::SessionDeleted { session_id: Some(SESSION.into()) });
        assert!(!deleted.contains("0123"), "{deleted}");
        let message = format!("{:?}", Notification::SessionMessage(holepunch::Message::parse(CONSOLE_OFFER)));
        assert!(!message.contains("198.51") && !message.contains("777"), "{message}");
    }

    type Server = WebSocket<TcpStream>;
    type Headers = Vec<(String, String)>;

    /// A push server on loopback (plain TCP). `status` 101 upgrades, anything else refuses.
    /// Hands back the request headers it saw, then runs `script` on the open socket.
    // The callback's error type is tungstenite's choice.
    #[allow(clippy::result_large_err)]
    fn server(status: u16, script: impl FnOnce(&mut Server) + Send + 'static) -> (Box<dyn Wire>, mpsc::Receiver<Headers>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let on_request = |request: &Request, mut response: Response| {
                let headers = request.headers().iter().map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap().to_owned()));
                tx.send(headers.chain([("path".to_owned(), request.uri().path().to_owned())]).collect()).unwrap();
                if status != 101 {
                    return Err(tungstenite::http::Response::builder().status(status).body(None).unwrap());
                }
                response.headers_mut().insert("Sec-WebSocket-Protocol", "np-pushpacket".parse().unwrap());
                Ok(response)
            };
            if let Ok(mut ws) = tungstenite::accept_hdr(stream, on_request) {
                script(&mut ws);
            }
        });
        (Box::new(TcpStream::connect(addr).unwrap()), rx)
    }

    const CREATED: &str = r#"{"dataType":"psn:sessionManager:sys:remotePlaySession:created","body":{"data":{}}}"#;

    #[test]
    fn the_upgrade_request_carries_the_reference_headers_and_the_token() {
        let (stream, seen) = server(101, |_| {});
        Push::over(stream, "push.playstation.net", "ACCESS").unwrap();
        let seen = seen.recv().unwrap();
        let header = |name: &str| seen.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        assert_eq!(header("path"), Some("/np/pushNotification"));
        assert_eq!(header("host"), Some("push.playstation.net"));
        assert_eq!(header("authorization"), Some("Bearer ACCESS"));
        for (name, value) in WS_HEADERS {
            assert_eq!(header(&name.to_ascii_lowercase()), Some(value), "{name}");
        }
    }

    #[test]
    fn a_refused_token_is_a_status_and_shows_nothing_else() {
        let (stream, _seen) = server(401, |_| {});
        let error = Push::over(stream, "push.playstation.net", "ACCESS").err().unwrap();
        assert!(matches!(error, Error::Status(401)));
        assert!(!format!("{error} {error:?}").contains("ACCESS"));
    }

    #[test]
    fn notifications_arrive_and_other_frames_are_skipped() {
        let (stream, _seen) = server(101, |ws| {
            ws.send(Message::Text("not a notification".into())).unwrap();
            ws.send(Message::Binary(CREATED.as_bytes().to_vec().into())).unwrap();
            ws.send(Message::Ping(vec![1].into())).unwrap();
            // The client's pong comes back.
            assert!(matches!(ws.read(), Ok(Message::Pong(_))));
            ws.send(Message::Text(CREATED.into())).unwrap();
            thread::sleep(Duration::from_millis(300));
        });
        let mut push = Push::over(stream, "push.playstation.net", "ACCESS").unwrap();
        let created = Some(Notification::SessionCreated { online_id: None });
        assert_eq!(push.next(Duration::from_secs(5)).unwrap(), created);
        assert_eq!(push.next(Duration::from_secs(5)).unwrap(), created);
        assert_eq!(push.next(Duration::from_millis(50)).unwrap(), None, "nothing more within the wait");
    }

    #[test]
    fn the_channel_pings_and_gives_up_when_no_pong_comes() {
        // This server answers the first ping (tungstenite does that on read) and then stops
        // reading, so the second ping goes unanswered.
        let (tx, pinged) = mpsc::channel();
        let (stream, _seen) = server(101, move |ws| {
            tx.send(matches!(ws.read(), Ok(Message::Ping(_)))).unwrap();
            let _ = ws.flush();
            thread::sleep(Duration::from_secs(2));
        });
        let mut push = Push::over(stream, "push.playstation.net", "ACCESS").unwrap();
        push.ping_every = Duration::from_millis(100);
        let started = Instant::now();
        let error = loop {
            match push.next(Duration::from_millis(50)) {
                Ok(None) => assert!(started.elapsed() < Duration::from_secs(2), "should have given up"),
                Ok(Some(n)) => panic!("unexpected {n:?}"),
                Err(e) => break e,
            }
        };
        assert!(pinged.recv().unwrap(), "the server saw our ping");
        assert!(started.elapsed() >= Duration::from_millis(300), "one answered ping, one unanswered");
        assert!(format!("{error}").contains("stopped answering"));
    }

    #[test]
    fn an_oversized_message_ends_the_channel_instead_of_being_buffered() {
        let (stream, _seen) = server(101, |ws| {
            let _ = ws.send(Message::Text("x".repeat(MESSAGE_MAX + 1).into()));
            thread::sleep(Duration::from_millis(300));
        });
        let mut push = Push::over(stream, "push.playstation.net", "ACCESS").unwrap();
        assert!(push.next(Duration::from_secs(5)).is_err());
    }

    #[test]
    fn a_closed_channel_is_an_error() {
        let (stream, _seen) = server(101, |ws| {
            let _ = ws.close(None);
            let _ = ws.flush();
        });
        let mut push = Push::over(stream, "push.playstation.net", "ACCESS").unwrap();
        assert!(push.next(Duration::from_secs(5)).is_err());
    }
}
