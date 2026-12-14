//! The console's side of reaching it through PSN: the offer/answer messages relayed by PSN
//! and the UDP connectivity check, without any network I/O.
//!
//! Per socket (control first, stream data later): wait for the console's OFFER, answer
//! RESULT, send our own OFFER ([`offer_candidates`]), wait for its RESULT, probe the
//! console's candidates over UDP ([`Check`]), send ACCEPT with the one that answered, wait
//! for the console's ACCEPT and answer RESULT. The PSN requests that carry the messages are in
//! `psn_api`; the notifications that bring them back are in `push`.
//!
//! Only what a PS5 behind a NAT with stable port mapping needs is here. Not yet checked
//! against PSN or a console. Nothing in this module logs; `Debug` output leaves out addresses.

use crate::Platform;
use crate::psn_api::escape;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

/// Probes go out again after this long without an answer, [`PROBE_TRIES`] times.
pub const PROBE_INTERVAL: Duration = Duration::from_millis(500);
pub const PROBE_TRIES: u32 = 20;
/// Addresses the console may probe from that it never announced (`EXTRA_CANDIDATE_ADDRESSES`).
const EXTRA_CANDIDATES: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    Static,
    Local,
    Stun,
    Derived,
}

impl CandidateKind {
    fn name(self) -> &'static str {
        match self {
            CandidateKind::Static => "STATIC",
            CandidateKind::Local => "LOCAL",
            CandidateKind::Stun => "STUN",
            CandidateKind::Derived => "DERIVED",
        }
    }
}

/// One address a peer might be reachable at.
#[derive(Clone, PartialEq, Eq)]
pub struct Candidate {
    pub kind: CandidateKind,
    pub addr: String,
    pub mapped_addr: String,
    pub port: u16,
    pub mapped_port: u16,
}

impl std::fmt::Debug for Candidate {
    /// Addresses stay out of logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Candidate({})", self.kind.name())
    }
}

impl Candidate {
    fn new(kind: CandidateKind, addr: Ipv4Addr, port: u16) -> Candidate {
        Candidate { kind, addr: addr.to_string(), mapped_addr: "0.0.0.0".into(), port, mapped_port: 0 }
    }

    /// Where to send probes. None for anything but IPv4 (IPv6 is not used).
    pub fn target(&self) -> Option<SocketAddrV4> {
        Some(SocketAddrV4::new(self.addr.parse().ok()?, self.port))
    }

    fn json(&self) -> String {
        format!(
            "{{\"type\":\"{}\",\"addr\":\"{}\",\"mappedAddr\":\"{}\",\"port\":{},\"mappedPort\":{}}}",
            self.kind.name(),
            escape(&self.addr),
            escape(&self.mapped_addr),
            self.port,
            self.mapped_port
        )
    }
}

/// Our candidates for an OFFER when the NAT gives a socket the same public port for every
/// destination (2687-2990, the "allocation increment 0" branch): the LAN address, and the
/// public address as STUN reported it. `local` is the socket's own address, `public` what a
/// STUN server saw. The first entry is the one a console outside our LAN will use.
pub fn offer_candidates(local: SocketAddrV4, public: SocketAddrV4) -> Vec<Candidate> {
    let lan = Candidate::new(CandidateKind::Local, *local.ip(), local.port());
    let fixed = Candidate::new(CandidateKind::Static, *public.ip(), local.port());
    if public.port() == local.port() {
        vec![fixed, lan]
    } else {
        vec![Candidate::new(CandidateKind::Stun, *public.ip(), public.port()), fixed, lan]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Offer,
    Result,
    Accept,
    Terminate,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Action::Offer => "OFFER",
            Action::Result => "RESULT",
            Action::Accept => "ACCEPT",
            Action::Terminate => "TERMINATE",
        }
    }
}

/// The connection details an OFFER or ACCEPT carries.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnRequest {
    pub sid: u32,
    pub peer_sid: u32,
    pub nat_type: u32,
    pub candidates: Vec<Candidate>,
    /// 20 bytes that name the sender in probe packets. All zero in an ACCEPT.
    pub hashed_id: [u8; 20],
}

impl std::fmt::Debug for ConnRequest {
    /// Ids and addresses stay out of logs: the hashed id is what lets a probe be accepted.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ConnRequest({} candidates)", self.candidates.len())
    }
}

/// The most candidates read from one OFFER. A console sends a handful (a client that guesses ports
/// can send up to 77, which this one does not do); the cap keeps a
/// forged OFFER from turning the probing into a spray of UDP packets.
pub const CANDIDATES_MAX: usize = 16;

/// A message between this client and the console, relayed by PSN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub action: Action,
    pub req_id: u32,
    pub error: i64,
    /// None in the short form used to acknowledge (RESULT).
    pub conn: Option<ConnRequest>,
}

impl Message {
    /// The acknowledgement of the message with `req_id`.
    pub fn result(req_id: u32) -> Message {
        Message { action: Action::Result, req_id, error: 0, conn: None }
    }

    /// Our OFFER: NAT type 2 and our hashed id.
    pub fn offer(req_id: u32, sid: u16, peer_sid: u32, hashed_id: [u8; 20], candidates: Vec<Candidate>) -> Message {
        let conn = ConnRequest { sid: sid.into(), peer_sid, nat_type: 2, candidates, hashed_id };
        Message { action: Action::Offer, req_id, error: 0, conn: Some(conn) }
    }

    /// Our ACCEPT naming the candidate that answered.
    pub fn accept(req_id: u32, sid: u16, peer_sid: u32, selected: Candidate) -> Message {
        let conn = ConnRequest { sid: sid.into(), peer_sid, nat_type: 0, candidates: vec![selected], hashed_id: [0; 20] };
        Message { action: Action::Accept, req_id, error: 0, conn: Some(conn) }
    }

    /// The message as the console expects it. Written by hand: field
    /// order is part of the format.
    fn body(&self, account_id: i64) -> String {
        let conn = match &self.conn {
            None => "{}".to_owned(),
            Some(c) => {
                let candidates: Vec<String> = c.candidates.iter().map(Candidate::json).collect();
                let hashed = if c.hashed_id == [0; 20] { String::new() } else { STANDARD.encode(c.hashed_id) };
                format!(
                    "{{\"sid\":{},\"peerSid\":{},\"skey\":\"{}\",\"natType\":{},\"candidate\":[{}],\
                     \"defaultRouteMacAddr\":\"\",\"localPeerAddr\":{{\"accountId\":\"{account_id}\",\"platform\":\"REMOTE_PLAY\"}},\
                     \"localHashedId\":\"{hashed}\"}}",
                    c.sid,
                    c.peer_sid,
                    STANDARD.encode([0u8; 16]),
                    c.nat_type,
                    candidates.join(","),
                )
            }
        };
        format!(
            "{{\"action\":\"{}\",\"reqId\":{},\"error\":{},\"connRequest\":{conn}}}",
            self.action.name(),
            self.req_id,
            self.error
        )
    }

    /// The request body that sends this message to the console, for
    /// `psn_api::session_message_url`.
    pub fn envelope(&self, account_id: i64, console_duid: &str, platform: Platform) -> String {
        format!(
            "{{\"channel\":\"remote_play:1\",\"payload\":\"ver=1.0, type=text, body={}\",\
             \"to\":[{{\"accountId\":\"{account_id}\",\"deviceUniqueId\":\"{console_duid}\",\"platform\":\"{}\"}}]}}",
            escape(&self.body(account_id)),
            platform.wire_name()
        )
    }

    /// Reads the `payload` string of a session-message notification.
    /// The console leaves `localPeerAddr` without a value, which is not JSON; an empty object is put there first.
    pub fn parse(payload: &str) -> Option<Message> {
        const KEY: &str = "\"localPeerAddr\":";
        let json = &payload[payload.find("body=")? + 5..];
        let fixed;
        let json = match json.find(KEY).map(|at| at + KEY.len()) {
            Some(end) if !json[end..].starts_with('{') => {
                fixed = format!("{}{{}}{}", &json[..end], &json[end..]);
                &fixed
            }
            _ => json,
        };
        let v: Value = serde_json::from_str(json).ok()?;
        let action = match v.get("action")?.as_str()? {
            "OFFER" => Action::Offer,
            "RESULT" => Action::Result,
            "ACCEPT" => Action::Accept,
            "TERMINATE" => Action::Terminate,
            _ => return None,
        };
        let req_id = u32::try_from(v.get("reqId")?.as_i64()?).ok()?;
        let error = v.get("error").and_then(Value::as_i64).unwrap_or(0);
        let conn = v.get("connRequest").and_then(parse_conn_request);
        Some(Message { action, req_id, error, conn })
    }
}

fn parse_conn_request(c: &Value) -> Option<ConnRequest> {
    let number = |key: &str| c.get(key).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
    let sid = number("sid")?;
    let mut hashed_id = [0u8; 20];
    if let Some(raw) = c.get("localHashedId").and_then(Value::as_str).and_then(|s| STANDARD.decode(s).ok())
        && raw.len() == hashed_id.len()
    {
        hashed_id.copy_from_slice(&raw);
    }
    let candidates = c.get("candidate").and_then(Value::as_array).map(|list| list.iter().filter_map(parse_candidate).take(CANDIDATES_MAX).collect());
    Some(ConnRequest {
        sid,
        peer_sid: number("peerSid").unwrap_or(0),
        nat_type: number("natType").unwrap_or(0),
        candidates: candidates.unwrap_or_default(),
        hashed_id,
    })
}

fn parse_candidate(c: &Value) -> Option<Candidate> {
    let kind = match c.get("type")?.as_str()? {
        "STATIC" => CandidateKind::Static,
        "LOCAL" => CandidateKind::Local,
        "STUN" => CandidateKind::Stun,
        "DERIVED" => CandidateKind::Derived,
        _ => return None,
    };
    let port = |key: &str| c.get(key).and_then(Value::as_u64).and_then(|n| u16::try_from(n).ok());
    Some(Candidate {
        kind,
        addr: c.get("addr")?.as_str()?.to_owned(),
        mapped_addr: c.get("mappedAddr").and_then(Value::as_str).unwrap_or("").to_owned(),
        port: port("port")?,
        mapped_port: port("mappedPort").unwrap_or(0),
    })
}

/// STUN (RFC 5389) as used here: one binding request, the mapped address
/// out of the reply.
pub mod stun {
    use std::net::{Ipv4Addr, SocketAddrV4};

    const COOKIE: u32 = 0x2112_A442;
    /// The built-in servers. Host names resolve at use.
    pub const SERVERS: [(&str, u16); 6] = [
        ("stun.moonlight-stream.org", 3478),
        ("stun.l.google.com", 19302),
        ("stun1.l.google.com", 19302),
        ("stun2.l.google.com", 19302),
        ("stun3.l.google.com", 19305),
        ("stun4.l.google.com", 19305),
    ];

    /// A binding request with the given random transaction id.
    pub fn binding_request(transaction: [u8; 12]) -> [u8; 20] {
        let mut out = [0u8; 20];
        out[..2].copy_from_slice(&0x0001u16.to_be_bytes());
        out[4..8].copy_from_slice(&COOKIE.to_be_bytes());
        out[8..].copy_from_slice(&transaction);
        out
    }

    /// Our public address from a binding response to the request with `transaction`.
    /// None for anything else, including replies to other requests.
    pub fn parse_binding_response(reply: &[u8], transaction: &[u8; 12]) -> Option<SocketAddrV4> {
        if reply.len() < 20 || reply[..2] != 0x0101u16.to_be_bytes() {
            return None;
        }
        let len = usize::from(u16::from_be_bytes([reply[2], reply[3]]));
        if reply.len() < 20 + len || reply[4..8] != COOKIE.to_be_bytes() || reply[8..20] != *transaction {
            return None;
        }
        let mut attrs = &reply[20..20 + len];
        while attrs.len() >= 4 {
            let kind = u16::from_be_bytes([attrs[0], attrs[1]]);
            let size = usize::from(u16::from_be_bytes([attrs[2], attrs[3]]));
            let value = attrs.get(4..4 + size)?;
            // MAPPED-ADDRESS or XOR-MAPPED-ADDRESS, IPv4: 0, family 1, port, address.
            if matches!(kind, 0x0001 | 0x0020) && size == 8 && value[1] == 0x01 {
                let mut port = u16::from_be_bytes([value[2], value[3]]);
                let mut addr = u32::from_be_bytes([value[4], value[5], value[6], value[7]]);
                if kind == 0x0020 {
                    port ^= (COOKIE >> 16) as u16;
                    addr ^= COOKIE;
                }
                return Some(SocketAddrV4::new(Ipv4Addr::from(addr), port));
            }
            // Attributes are padded to 4 bytes.
            attrs = attrs.get(4 + size.next_multiple_of(4)..).unwrap_or(&[]);
        }
        None
    }
}

/// Size of a probe packet.
pub const PROBE_SIZE: usize = 88;
const PROBE_REQUEST: u32 = 0x0600_0000;
const PROBE_RESPONSE: u32 = 0x0700_0000;

/// Who is probing whom: what both kinds of probe packet carry.
#[derive(Clone, Copy)]
pub struct Probe {
    pub hashed_id_local: [u8; 20],
    pub hashed_id_console: [u8; 20],
    pub sid_local: u16,
    pub sid_console: u16,
}

impl Probe {
    fn packet(&self, kind: u32, id: &[u8]) -> [u8; PROBE_SIZE] {
        let mut p = [0u8; PROBE_SIZE];
        p[..4].copy_from_slice(&kind.to_be_bytes());
        p[0x04..0x18].copy_from_slice(&self.hashed_id_local);
        p[0x24..0x38].copy_from_slice(&self.hashed_id_console);
        p[0x44..0x46].copy_from_slice(&self.sid_local.to_be_bytes());
        p[0x46..0x48].copy_from_slice(&self.sid_console.to_be_bytes());
        p[0x4b..0x50].copy_from_slice(id);
        p
    }

    /// "Are you there?", with 5 random bytes the answer must echo.
    pub fn request(&self, id: [u8; 5]) -> [u8; PROBE_SIZE] {
        self.packet(PROBE_REQUEST, &id)
    }

    /// The answer to `datagram` if it is a probe request (the console asking whether we are
    /// there), seen from `from`.
    pub fn answer(&self, datagram: &[u8], from: SocketAddrV4) -> Option<[u8; PROBE_SIZE]> {
        let packet = <&[u8; PROBE_SIZE]>::try_from(datagram).ok()?;
        (packet[..4] == PROBE_REQUEST.to_be_bytes()).then(|| self.response(packet, from))
    }

    /// The answer to the console's `request`, which came from `from`: its id
    /// echoed, and the session ids mixed with the address it was seen at.
    pub fn response(&self, request: &[u8; PROBE_SIZE], from: SocketAddrV4) -> [u8; PROBE_SIZE] {
        let mut p = self.packet(PROBE_RESPONSE, &request[0x4b..0x50]);
        p[0x50..0x52].copy_from_slice(&self.sid_local.to_be_bytes());
        p[0x52..0x54].copy_from_slice(&self.sid_console.to_be_bytes());
        p[0x54..0x56].copy_from_slice(&self.sid_local.to_be_bytes());
        for (b, a) in p[0x50..0x54].iter_mut().zip(from.ip().octets()) {
            *b ^= a;
        }
        for (b, a) in p[0x54..0x56].iter_mut().zip(from.port().to_be_bytes()) {
            *b ^= a;
        }
        p
    }
}

/// The console answered: where it is, and the candidate to name in our ACCEPT.
#[derive(Clone, PartialEq, Eq)]
pub struct Selected {
    pub peer: SocketAddrV4,
    pub candidate: Candidate,
}

impl std::fmt::Debug for Selected {
    /// The console's address stays out of logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Selected({:?})", self.candidate)
    }
}

/// The probing ran out of tries without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoAnswer;

/// Finds which of the console's candidates is reachable for
/// one socket. The owner sends what [`Check::poll`] and [`Check::receive`] return and feeds
/// every datagram that arrives.
pub struct Check {
    probe: Probe,
    id: [u8; 5],
    /// Where the console might be: its announced candidates, then addresses it probed from.
    peers: Vec<(SocketAddrV4, Candidate)>,
    announced: usize,
    /// Ours: the LAN candidate and the first candidate of our offer (`local_candidates`).
    ours: [Candidate; 2],
    rounds: u32,
    last_round: Option<Instant>,
}

type Datagram = (SocketAddrV4, [u8; PROBE_SIZE]);

impl Check {
    /// `candidates` are the console's, from its OFFER; `ours` what [`offer_candidates`]
    /// returned; `id` is 5 random bytes. Candidates that are not IPv4 are left out.
    pub fn new(probe: Probe, id: [u8; 5], candidates: &[Candidate], ours: &[Candidate]) -> Option<Check> {
        let lan = ours.iter().find(|c| c.kind == CandidateKind::Local)?.clone();
        let peers: Vec<_> = candidates.iter().filter_map(|c| Some((c.target()?, c.clone()))).collect();
        let announced = peers.len();
        Some(Check { probe, id, peers, announced, ours: [lan, ours.first()?.clone()], rounds: 0, last_round: None })
    }

    /// The probes to send now: one to every candidate, at the start and then every
    /// [`PROBE_INTERVAL`], [`PROBE_TRIES`] more times.
    pub fn poll(&mut self, now: Instant) -> Result<Vec<Datagram>, NoAnswer> {
        if self.last_round.is_some_and(|t| now.saturating_duration_since(t) < PROBE_INTERVAL) {
            return Ok(Vec::new());
        }
        if self.rounds > PROBE_TRIES {
            return Err(NoAnswer);
        }
        self.rounds += 1;
        self.last_round = Some(now);
        let request = self.probe.request(self.id);
        Ok(self.peers.iter().map(|(to, _)| (*to, request)).collect())
    }

    /// Whether a probe carries the console's hashed id, in either id field. Not a secret (our
    /// own requests carry it in clear), but it keeps random senders out. Requiring both ids
    /// risked dropping a console behind a NAT that changes its port. A console whose OFFER
    /// had no readable id cannot pass.
    ///
    /// TODO(live run): log which field holds which id on a PS5's probes, then tighten.
    fn names_console(&self, packet: &[u8; PROBE_SIZE]) -> bool {
        let theirs = &self.probe.hashed_id_console;
        *theirs != [0; 20] && (&packet[0x04..0x18] == theirs || &packet[0x24..0x38] == theirs)
    }

    /// Handles a datagram from `from`. Returns what to send back and, once the console has
    /// answered our probe, the result. Anything that is not a probe is ignored, and so is a
    /// probe from an address the console did not announce unless it carries the console's id.
    pub fn receive(&mut self, from: SocketAddrV4, datagram: &[u8]) -> (Vec<Datagram>, Option<Selected>) {
        let Ok(packet) = <&[u8; PROBE_SIZE]>::try_from(datagram) else {
            return (Vec::new(), None);
        };
        let kind = u32::from_be_bytes([packet[0], packet[1], packet[2], packet[3]]);
        if kind != PROBE_REQUEST && kind != PROBE_RESPONSE {
            return (Vec::new(), None);
        }
        let index = match self.peers.iter().position(|(addr, _)| *addr == from) {
            Some(i) => i,
            // The console can show up at an address it did not announce (its NAT's choice).
            // Anyone can send to this socket, so such a packet must prove it belongs to this
            // session before it is answered or remembered.
            None if self.peers.len() - self.announced < EXTRA_CANDIDATES && self.names_console(packet) => {
                self.peers.push((from, Candidate::new(CandidateKind::Derived, *from.ip(), from.port())));
                self.peers.len() - 1
            }
            None => return (Vec::new(), None),
        };
        if kind == PROBE_REQUEST {
            let mut send = vec![(from, self.probe.response(packet, from))];
            if index >= self.announced {
                // It has not been probed yet: do so right away.
                send.push((from, self.probe.request(self.id)));
            }
            return (send, None);
        }
        if packet[0x4b..0x50] != self.id {
            return (Vec::new(), None);
        }
        // What the console should use to reach us: our LAN address if it is on our LAN, the
        // public one otherwise. A private unannounced address is
        // not treated as LAN.
        let mut candidate = self.peers[index].1.clone();
        let ours = if candidate.kind == CandidateKind::Local { &self.ours[0] } else { &self.ours[1] };
        candidate.mapped_addr = ours.addr.clone();
        candidate.mapped_port = ours.port;
        (Vec::new(), Some(Selected { peer: from, candidate }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUID: &str = "00000007000a00c00001028700140023aabbccddeeff00112233445566778899";

    fn v4(a: [u8; 4], port: u16) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::from(a), port)
    }

    fn our_candidates() -> Vec<Candidate> {
        offer_candidates(v4([192, 168, 1, 20], 50000), v4([203, 0, 113, 7], 61000))
    }

    #[test]
    fn offer_candidates_lead_with_the_public_address() {
        let c = our_candidates();
        let brief: Vec<_> = c.iter().map(|c| (c.kind, c.addr.as_str(), c.port)).collect();
        assert_eq!(
            brief,
            [
                (CandidateKind::Stun, "203.0.113.7", 61000),
                (CandidateKind::Static, "203.0.113.7", 50000),
                (CandidateKind::Local, "192.168.1.20", 50000),
            ]
        );
        assert!(c.iter().all(|c| c.mapped_addr == "0.0.0.0" && c.mapped_port == 0));
        // The NAT kept the port: STUN would say nothing STATIC does not.
        let same = offer_candidates(v4([192, 168, 1, 20], 50000), v4([203, 0, 113, 7], 50000));
        assert_eq!(same.iter().map(|c| c.kind).collect::<Vec<_>>(), [CandidateKind::Static, CandidateKind::Local]);
    }

    #[test]
    fn offer_envelope_matches_the_reference_templates() {
        let mut hashed = [0u8; 20];
        hashed[19] = 1;
        let lan = Candidate::new(CandidateKind::Local, Ipv4Addr::new(192, 168, 1, 20), 50000);
        let msg = Message::offer(1, 0x1234, 0, hashed, vec![lan]);
        let envelope = msg.envelope(77, DUID, Platform::Ps5);
        assert!(msg.envelope(77, DUID, Platform::Ps4).ends_with(&format!("\"deviceUniqueId\":\"{DUID}\",\"platform\":\"PS4\"}}]}}")));
        let expected_body = "{\"action\":\"OFFER\",\"reqId\":1,\"error\":0,\"connRequest\":{\"sid\":4660,\"peerSid\":0,\
            \"skey\":\"AAAAAAAAAAAAAAAAAAAAAA==\",\"natType\":2,\"candidate\":[{\"type\":\"LOCAL\",\"addr\":\"192.168.1.20\",\
            \"mappedAddr\":\"0.0.0.0\",\"port\":50000,\"mappedPort\":0}],\"defaultRouteMacAddr\":\"\",\
            \"localPeerAddr\":{\"accountId\":\"77\",\"platform\":\"REMOTE_PLAY\"},\"localHashedId\":\"AAAAAAAAAAAAAAAAAAAAAAAAAAE=\"}}";
        assert_eq!(
            envelope,
            format!(
                "{{\"channel\":\"remote_play:1\",\"payload\":\"ver=1.0, type=text, body={}\",\
                 \"to\":[{{\"accountId\":\"77\",\"deviceUniqueId\":\"{DUID}\",\"platform\":\"PS5\"}}]}}",
                expected_body.replace('"', "\\\"")
            )
        );
        // What we send, the parser reads back.
        let v: Value = serde_json::from_str(&envelope).unwrap();
        assert_eq!(Message::parse(v["payload"].as_str().unwrap()), Some(msg));
    }

    #[test]
    fn result_and_accept_forms() {
        assert_eq!(Message::result(9).body(77), r#"{"action":"RESULT","reqId":9,"error":0,"connRequest":{}}"#);
        let selected = Candidate { mapped_addr: "203.0.113.7".into(), mapped_port: 61000, ..Candidate::new(CandidateKind::Static, Ipv4Addr::new(198, 51, 100, 9), 9303) };
        let body = Message::accept(2, 5, 6, selected).body(77);
        assert!(body.starts_with(r#"{"action":"ACCEPT","reqId":2,"error":0,"connRequest":{"sid":5,"peerSid":6,"#));
        assert!(body.contains(r#""natType":0,"candidate":[{"type":"STATIC","addr":"198.51.100.9","mappedAddr":"203.0.113.7","port":9303,"mappedPort":61000}],"#));
        assert!(body.ends_with(r#""localHashedId":""}}"#), "an all-zero hashed id is sent empty");
    }

    /// A console OFFER the way it arrives: `localPeerAddr` has no value.
    const CONSOLE_OFFER: &str = "ver=1.0, type=text, body={\"action\":\"OFFER\",\"reqId\":3,\"error\":0,\"connRequest\":{\"sid\":777,\"peerSid\":0,\
        \"skey\":\"AAAAAAAAAAAAAAAAAAAAAA==\",\"natType\":2,\"candidate\":[\
        {\"type\":\"STATIC\",\"addr\":\"198.51.100.9\",\"mappedAddr\":\"0.0.0.0\",\"port\":9303,\"mappedPort\":0},\
        {\"type\":\"LOCAL\",\"addr\":\"192.168.1.50\",\"mappedAddr\":\"0.0.0.0\",\"port\":9303,\"mappedPort\":0},\
        {\"type\":\"LOCAL\",\"addr\":\"fe80::1\",\"mappedAddr\":\"\",\"port\":9303,\"mappedPort\":0}],\
        \"defaultRouteMacAddr\":\"aa:bb:cc:dd:ee:ff\",\"localPeerAddr\":,\"localHashedId\":\"AQEBAQEBAQEBAQEBAQEBAQEBAQE=\"}}";

    #[test]
    fn a_console_offer_with_its_broken_json_is_read() {
        let msg = Message::parse(CONSOLE_OFFER).unwrap();
        assert_eq!((msg.action, msg.req_id, msg.error), (Action::Offer, 3, 0));
        let conn = msg.conn.unwrap();
        assert_eq!((conn.sid, conn.peer_sid, conn.nat_type), (777, 0, 2));
        assert_eq!(conn.hashed_id, [1; 20]);
        assert_eq!(conn.candidates.len(), 3);
        assert_eq!(conn.candidates[0].target(), Some(v4([198, 51, 100, 9], 9303)));
        assert_eq!(conn.candidates[2].target(), None, "IPv6 is not probed");
    }

    #[test]
    fn other_messages_and_garbage() {
        let ack = Message::parse(r#"ver=1.0, type=text, body={"action":"RESULT","reqId":1,"error":0,"connRequest":{}}"#).unwrap();
        assert_eq!(ack, Message::result(1));
        assert!(Message::parse("ver=1.0, type=text").is_none());
        assert!(Message::parse("body={").is_none());
        assert!(Message::parse(r#"body={"action":"DANCE","reqId":1}"#).is_none());
        assert!(Message::parse(r#"body={"action":"OFFER","reqId":-1}"#).is_none());
        assert!(Message::parse(r#"body={"action":"OFFER"}"#).is_none());
    }

    #[test]
    fn candidates_do_not_show_addresses_when_printed() {
        let msg = Message::parse(CONSOLE_OFFER).unwrap();
        let printed = format!("{msg:?}");
        assert!(!printed.contains("198.51") && !printed.contains("192.168"), "{printed}");
        // Nor the hashed id ([1; 20] in the fixture) or the session ids.
        assert!(!printed.contains("1, 1") && !printed.contains("777"), "{printed}");
    }

    #[test]
    fn an_offer_with_a_flood_of_candidates_is_cut_short() {
        let one = r#"{"type":"STATIC","addr":"198.51.100.9","mappedAddr":"0.0.0.0","port":9303,"mappedPort":0}"#;
        let payload = format!(r#"body={{"action":"OFFER","reqId":1,"error":0,"connRequest":{{"sid":1,"candidate":[{}]}}}}"#, vec![one; 500].join(","));
        let conn = Message::parse(&payload).unwrap().conn.unwrap();
        assert_eq!(conn.candidates.len(), CANDIDATES_MAX);
        let mut check = Check::new(probe(), [0; 5], &conn.candidates, &our_candidates()).unwrap();
        assert_eq!(check.poll(Instant::now()).unwrap().len(), CANDIDATES_MAX);
    }

    #[test]
    fn stun_request_and_both_kinds_of_reply() {
        let id = [7u8; 12];
        let request = stun::binding_request(id);
        assert_eq!(request[..8], [0x00, 0x01, 0x00, 0x00, 0x21, 0x12, 0xA4, 0x42]);
        assert_eq!(request[8..], id);

        let reply = |attrs: &[u8]| {
            let mut r = vec![0x01, 0x01, 0x00, attrs.len() as u8, 0x21, 0x12, 0xA4, 0x42];
            r.extend_from_slice(&id);
            r.extend_from_slice(attrs);
            r
        };
        let public = v4([203, 0, 113, 7], 61000);
        // MAPPED-ADDRESS: plain.
        let plain = [0x00, 0x01, 0x00, 0x08, 0x00, 0x01, 0xEE, 0x48, 203, 0, 113, 7];
        assert_eq!(stun::parse_binding_response(&reply(&plain), &id), Some(public));
        // XOR-MAPPED-ADDRESS behind a SOFTWARE attribute of odd length (padded to 4).
        let xored = [
            0x80, 0x22, 0x00, 0x03, b'a', b'b', b'c', 0x00, // SOFTWARE
            0x00, 0x20, 0x00, 0x08, 0x00, 0x01, 0xEE ^ 0x21, 0x48 ^ 0x12, 203 ^ 0x21, 0x12, 113 ^ 0xA4, 7 ^ 0x42,
        ];
        assert_eq!(stun::parse_binding_response(&reply(&xored), &id), Some(public));

        assert_eq!(stun::parse_binding_response(&reply(&plain), &[8; 12]), None, "someone else's reply");
        assert_eq!(stun::parse_binding_response(&reply(&plain)[..25], &id), None, "cut short");
        assert_eq!(stun::parse_binding_response(&reply(&[]), &id), None, "no address");
        let mut error = reply(&plain);
        error[0] = 0x01;
        error[1] = 0x11;
        assert_eq!(stun::parse_binding_response(&error, &id), None, "an error response");
        // An attribute that claims more than is there.
        assert_eq!(stun::parse_binding_response(&reply(&[0x00, 0x20, 0x00, 0x40, 0, 1]), &id), None);
    }

    fn probe() -> Probe {
        Probe { hashed_id_local: [0xAA; 20], hashed_id_console: [0xBB; 20], sid_local: 0x1234, sid_console: 0x0309 }
    }

    #[test]
    fn probe_packets_follow_the_reference_layout() {
        let request = probe().request([1, 2, 3, 4, 5]);
        assert_eq!(request.len(), 88);
        assert_eq!(request[..4], [0x06, 0, 0, 0]);
        assert_eq!(request[0x04..0x18], [0xAA; 20]);
        assert_eq!(request[0x18..0x24], [0; 12]);
        assert_eq!(request[0x24..0x38], [0xBB; 20]);
        assert_eq!(request[0x44..0x48], [0x12, 0x34, 0x03, 0x09]);
        assert_eq!(request[0x48..0x4b], [0; 3]);
        assert_eq!(request[0x4b..0x50], [1, 2, 3, 4, 5]);
        assert_eq!(request[0x50..], [0; 8]);

        let mut theirs = [0u8; 88];
        theirs[0x4b..0x50].copy_from_slice(&[9, 8, 7, 6, 5]);
        let response = probe().response(&theirs, v4([198, 51, 100, 9], 9303));
        assert_eq!(response[..4], [0x07, 0, 0, 0]);
        assert_eq!(response[0x04..0x50], [&request[0x04..0x4b], &[9, 8, 7, 6, 5][..]].concat()[..]);
        assert_eq!(response[0x50..0x54], [0x12 ^ 198, 0x34 ^ 51, 0x03 ^ 100, 0x09 ^ 9]);
        assert_eq!(response[0x54..0x56], (0x1234u16 ^ 9303).to_be_bytes());
        assert_eq!(response[0x56..], [0; 2]);
    }

    fn check() -> (Check, Instant) {
        let console = Message::parse(CONSOLE_OFFER).unwrap().conn.unwrap();
        (Check::new(probe(), [1, 2, 3, 4, 5], &console.candidates, &our_candidates()).unwrap(), Instant::now())
    }

    fn console_response(id: [u8; 5]) -> [u8; 88] {
        let mut p = [0u8; 88];
        p[0] = 0x07;
        p[0x4b..0x50].copy_from_slice(&id);
        p
    }

    #[test]
    fn probes_go_to_every_ipv4_candidate_and_repeat_until_the_tries_run_out() {
        let (mut c, t0) = check();
        let first = c.poll(t0).unwrap();
        assert_eq!(first.iter().map(|(to, _)| *to).collect::<Vec<_>>(), [v4([198, 51, 100, 9], 9303), v4([192, 168, 1, 50], 9303)]);
        assert!(first.iter().all(|(_, p)| *p == probe().request([1, 2, 3, 4, 5])));
        assert!(c.poll(t0 + Duration::from_millis(499)).unwrap().is_empty());
        let mut now = t0;
        for _ in 0..PROBE_TRIES {
            now += PROBE_INTERVAL;
            assert_eq!(c.poll(now).unwrap().len(), 2);
        }
        assert_eq!(c.poll(now + PROBE_INTERVAL), Err(NoAnswer));
    }

    #[test]
    fn an_answer_from_the_public_candidate_selects_it_with_our_public_address() {
        let (mut c, t0) = check();
        c.poll(t0).unwrap();
        let from = v4([198, 51, 100, 9], 9303);
        assert_eq!(c.receive(from, &console_response([5, 5, 5, 5, 5])), (vec![], None), "not our probe's id");
        let (send, selected) = c.receive(from, &console_response([1, 2, 3, 4, 5]));
        assert!(send.is_empty());
        let selected = selected.unwrap();
        assert_eq!(selected.peer, from);
        let s = selected.candidate;
        assert_eq!((s.kind, s.addr.as_str(), s.port), (CandidateKind::Static, "198.51.100.9", 9303));
        assert_eq!((s.mapped_addr.as_str(), s.mapped_port), ("203.0.113.7", 61000), "our first offer candidate");
    }

    #[test]
    fn an_answer_from_the_lan_candidate_maps_to_our_lan_address() {
        let (mut c, _) = check();
        let (_, selected) = c.receive(v4([192, 168, 1, 50], 9303), &console_response([1, 2, 3, 4, 5]));
        let s = selected.unwrap().candidate;
        assert_eq!((s.kind, s.mapped_addr.as_str(), s.mapped_port), (CandidateKind::Local, "192.168.1.20", 50000));
    }

    #[test]
    fn the_consoles_probe_is_answered_and_an_unannounced_address_is_probed_back() {
        let (mut c, _) = check();
        let theirs = console_request();

        let known = v4([198, 51, 100, 9], 9303);
        assert_eq!(c.receive(known, &theirs), (vec![(known, probe().response(&theirs, known))], None));

        // The console's NAT picked another port: answer, and probe that address too.
        let new = v4([198, 51, 100, 9], 40000);
        let (send, selected) = c.receive(new, &theirs);
        assert_eq!(send, [(new, probe().response(&theirs, new)), (new, probe().request([1, 2, 3, 4, 5]))]);
        assert!(selected.is_none());
        let mut answer = console_response([1, 2, 3, 4, 5]);
        answer[0x04..0x48].copy_from_slice(&theirs[0x04..0x48]);
        let s = c.receive(new, &answer).1.unwrap();
        assert_eq!(s.peer, new);
        assert_eq!((s.candidate.kind, s.candidate.port, s.candidate.mapped_port), (CandidateKind::Derived, 40000, 61000));
    }

    #[test]
    fn the_console_id_alone_vouches_for_an_unannounced_address() {
        let (mut c, _) = check();
        let mut half = console_request();
        half[0x24..0x38].fill(0);
        let stranger = v4([10, 0, 0, 1], 9);
        assert_eq!(c.receive(stranger, &half).0.len(), 2, "answered and probed back");
        assert_eq!(c.peers.len(), c.announced + 1);
    }

    #[test]
    fn strangers_and_non_probes_are_ignored() {
        let (mut c, _) = check();
        let stranger = v4([10, 0, 0, 1], 9);
        // Probes from an unannounced address without the console's id: nothing is sent back
        // and nothing remembered, whether a request or a "response" with a guessed id.
        let mut blank = [0u8; 88];
        blank[0] = 0x06;
        assert_eq!(c.receive(stranger, &blank), (vec![], None));
        let mut ours_only = console_request();
        ours_only[0x04..0x18].fill(0);
        assert_eq!(c.receive(stranger, &ours_only), (vec![], None), "our id alone does not vouch");
        assert_eq!(c.receive(stranger, &console_response([1, 2, 3, 4, 5])), (vec![], None));
        assert_eq!(c.peers.len(), c.announced);
        // Either field order is taken (the reference does not say which a console uses).
        let mut swapped = console_request();
        swapped[0x04..0x18].fill(0xAA);
        swapped[0x24..0x38].fill(0xBB);
        assert_eq!(c.receive(stranger, &swapped).0.len(), 2);

        let mut theirs = console_request();
        for port in 1..=2 {
            assert_eq!(c.receive(v4([10, 0, 0, 1], port), &theirs).0.len(), 2);
        }
        assert_eq!(c.receive(v4([10, 0, 0, 1], 4), &theirs), (vec![], None), "only three unannounced addresses");

        // A console whose offer carried no id cannot vouch for an unannounced address.
        let console = Message::parse(CONSOLE_OFFER).unwrap().conn.unwrap();
        let anonymous = Probe { hashed_id_console: [0; 20], ..probe() };
        let mut c2 = Check::new(anonymous, [1, 2, 3, 4, 5], &console.candidates, &our_candidates()).unwrap();
        let mut zeros = console_request();
        zeros[0x04..0x18].fill(0);
        assert_eq!(c2.receive(stranger, &zeros), (vec![], None));

        let known = v4([198, 51, 100, 9], 9303);
        assert_eq!(c.receive(known, &theirs[..87]), (vec![], None), "wrong size");
        theirs[0] = 0x08;
        assert_eq!(c.receive(known, &theirs), (vec![], None), "wrong type");
        // An RUDP packet on the same socket is not a probe.
        assert_eq!(c.receive(known, &[0xC0, 0x16, 0x24, 0x4F, 0x24, 0x4F, 0x80, 0x30]), (vec![], None));
    }

    /// A request as the console would send it: its id first, ours second.
    fn console_request() -> [u8; 88] {
        let mut p = [0u8; 88];
        p[0] = 0x06;
        p[0x04..0x18].fill(0xBB);
        p[0x24..0x38].fill(0xAA);
        p[0x44..0x48].copy_from_slice(&[0x03, 0x09, 0x12, 0x34]);
        p[0x4b..0x50].copy_from_slice(&[9, 9, 9, 9, 9]);
        p
    }

    #[test]
    fn a_check_needs_our_lan_candidate() {
        let console = Message::parse(CONSOLE_OFFER).unwrap().conn.unwrap();
        assert!(Check::new(probe(), [0; 5], &console.candidates, &[]).is_none());
    }

    #[test]
    fn the_selected_candidate_does_not_show_when_printed() {
        let (mut c, _) = check();
        let selected = c.receive(v4([198, 51, 100, 9], 9303), &console_response([1, 2, 3, 4, 5])).1.unwrap();
        let printed = format!("{selected:?}");
        assert!(!printed.contains("198") && !printed.contains("9303") && !printed.contains("203"), "{printed}");
    }
}
