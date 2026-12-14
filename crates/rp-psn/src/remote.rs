//! Reaching a console through PSN, end to end: the session, the exchange of offers, and the
//! UDP hole punch, driven over real sockets. The formats
//! and rules are in [`crate::holepunch`], and the PSN requests are in `crate::psn_api`.
//!
//! [`Remote`] is made by `Account::remote`. Call [`Remote::punch`] once for the control
//! connection and, after the console has given a session id over it, once more for the
//! stream. Dropping the `Remote` leaves the PSN session, so keep it for as long as you play.
//!
//! Networks that give a socket the same public port for every destination work best. On
//! others the punch is still tried, and only gets through if the console finds us from a
//! port we did not announce (no port guessing, no UPnP, no IPv6). Nothing here logs. Not
//! yet checked against PSN or a console.
//!
//! A PS4 ([`crate::Platform::Ps4`]) is woken instead of started, and its device id is learned
//! from its join. Not yet checked against a PS4.

use crate::holepunch::{self, Action, Candidate, Check, Message, Probe, Selected, stun};
use crate::psn_api::{self, Created};
use crate::push::{Notification, Push};
use crate::{Error, Platform, PsnConsole};
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// The PSN calls a session needs. `Account` in real use; a script in tests.
pub(crate) trait Signal: Send {
    fn create(&self) -> Result<Created, Error>;
    fn start(&self, session: &Created, console: &PsnConsole, data1: &[u8; 16], data2: &[u8; 16]) -> Result<(), Error>;
    /// Wakes the account's primary PS4 into the session; `online_id` is the account's PSN name.
    fn wake_ps4(&self, session: &Created, online_id: &str, data1: &[u8; 16], data2: &[u8; 16]) -> Result<(), Error>;
    fn message(&self, session: &Created, console: &PsnConsole, message: &Message) -> Result<(), Error>;
    fn leave(&self, session: &Created) -> Result<(), Error>;
}

/// Where notifications come from. `Push` in real use.
pub(crate) trait Notices: Send {
    fn next(&mut self, wait: Duration) -> Result<Option<Notification>, Error>;
}

impl Notices for Push {
    fn next(&mut self, wait: Duration) -> Result<Option<Notification>, Error> {
        Push::next(self, wait)
    }
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|_| Error::Remote("no random numbers available"))?;
    Ok(bytes)
}

pub(crate) fn uuid_v4(mut b: [u8; 16]) -> String {
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// What registration with the console is keyed with. Secret: never log it.
#[derive(Clone, Copy)]
pub struct RegistSecret {
    /// Published by the console to the session.
    pub custom_data1: [u8; 16],
    /// The two random values sent with the start command.
    pub data1: [u8; 16],
    pub data2: [u8; 16],
    /// The account, as the 8 bytes registration sends.
    pub account_id: [u8; 8],
}

/// A UDP socket with a way through to the console, connected to it.
pub struct Punched {
    pub socket: UdpSocket,
    /// The console's address as seen from here.
    pub peer: SocketAddrV4,
    /// The console answered on its home-network address: it sits behind the same router as
    /// this device (LAN candidates are only probed then), so the game doesn't cross the internet.
    pub same_network: bool,
}

const NO_ANSWER: &str = "the console did not answer through PSN";
const STOPPED: &str = "stopped";
/// How often a wait looks at its stop flag.
const STOP_POLL: Duration = Duration::from_millis(200);
const UNREACHABLE: &str = "no direct connection to the console could be made from this network";
/// The console's probes are answered until this long passes without one (`WAIT_RESPONSE_TIMEOUT_SEC`).
const LATE_PROBES: Duration = Duration::from_secs(1);
/// Longest that answering probes may hold up a punch after the accept, however often the console asks.
const PROBES_MAX: Duration = Duration::from_secs(3);
/// Per STUN server and try. One 5 s wait is the alternative; two shorter tries get past a lost packet.
const STUN_WAIT: Duration = Duration::from_secs(1);
/// Notifications that may wait unread.
const NOTICES_MAX: usize = 256;
/// Offers kept for a later punch. A console sends one per socket, twice at most.
const OFFERS_MAX: usize = 8;

pub struct Remote {
    signal: Box<dyn Signal>,
    notices: mpsc::Receiver<Result<Notification, Error>>,
    stop: Arc<AtomicBool>,
    console: PsnConsole,
    created: Created,
    secret: RegistSecret,
    sid_local: u16,
    sid_console: u32,
    hashed_id: [u8; 20],
    req_id: u32,
    /// OFFERs that arrived while something else was awaited.
    offers: VecDeque<Message>,
    /// Request ids of OFFERs already answered; the console repeats itself.
    handled: Vec<u32>,
    stun_servers: Vec<(String, u16)>,
}

impl Remote {
    /// Creates the session and waits for the console to join it. `stun_servers` replaces the
    /// built-in list (tests).
    pub(crate) fn open(
        signal: Box<dyn Signal>,
        notices: Box<dyn Notices>,
        console: &PsnConsole,
        stun_servers: Option<Vec<(String, u16)>>,
    ) -> Result<Remote, Error> {
        Remote::open_until(signal, notices, console, stun_servers, &AtomicBool::new(false))
    }

    /// [`Remote::open`], given up early when `give_up` is set: the waits for PSN and for the
    /// console end within [`STOP_POLL`], and the session, if one was made, is left. A PSN
    /// request already on its way is not interrupted.
    pub(crate) fn open_until(
        signal: Box<dyn Signal>,
        mut notices: Box<dyn Notices>,
        console: &PsnConsole,
        stun_servers: Option<Vec<(String, u16)>>,
        give_up: &AtomicBool,
    ) -> Result<Remote, Error> {
        // Everything that can fail without PSN comes first, so that a failure leaves no
        // thread, socket or PSN session behind.
        let (data1, data2) = (random()?, random()?);
        let sid_local = u16::from_le_bytes(random()?);
        let hashed_id = random()?;

        // The channel must be read all the while, or PSN's pings go unanswered: a thread
        // does that and queues what arrives. The queue is bounded: whoever can push to this
        // account must not be able to fill memory while nothing is waiting.
        let (tx, rx) = mpsc::sync_channel(NOTICES_MAX);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                let sent = match notices.next(Duration::from_millis(200)) {
                    Ok(None | Some(Notification::Other)) => continue,
                    Ok(Some(n)) => tx.try_send(Ok(n)),
                    Err(e) => {
                        let _ = tx.try_send(Err(e));
                        break;
                    }
                };
                // A full queue drops the notification; a gone receiver ends the thread.
                if let Err(mpsc::TrySendError::Disconnected(_)) = sent {
                    break;
                }
            }
        });

        let created = match signal.create() {
            Ok(created) => created,
            Err(e) => {
                stop.store(true, Ordering::Relaxed);
                return Err(e);
            }
        };
        let account_id = created.account_id.to_le_bytes();
        // From here on, dropping `remote` leaves the session.
        let mut remote = Remote {
            signal,
            notices: rx,
            stop,
            console: console.clone(),
            created,
            secret: RegistSecret { custom_data1: [0; 16], data1, data2, account_id },
            sid_local,
            sid_console: 0,
            hashed_id,
            req_id: 1,
            offers: VecDeque::new(),
            handled: Vec::new(),
            stun_servers: stun_servers
                .unwrap_or_else(|| stun::SERVERS.iter().map(|(host, port)| ((*host).to_owned(), *port)).collect()),
        };

        let (mut session, mut member, mut online_id) = (false, false, None);
        // An error from here on drops `remote`, which leaves the session.
        remote.wait(psn_api::SESSION_CREATION_TIMEOUT, "PSN did not open a session", give_up, |_, n| {
            match n {
                Notification::SessionCreated { online_id: id } => {
                    session = true;
                    online_id = id;
                }
                Notification::MemberCreated { .. } => member = true,
                _ => {}
            }
            Ok((session && member).then_some(()))
        })?;

        match remote.console.platform {
            Platform::Ps5 => remote.signal.start(&remote.created, &remote.console, &data1, &data2)?,
            Platform::Ps4 => {
                let online_id = online_id.ok_or(Error::Remote("PSN did not name the account that opened the session"))?;
                remote.signal.wake_ps4(&remote.created, &online_id, &data1, &data2)?;
            }
        }
        let (mut joined, mut secret) = (false, None);
        let custom_data1 = remote.wait(
            psn_api::SESSION_START_TIMEOUT,
            "the console did not join; it must be on or in rest mode, with Remote Play enabled",
            give_up,
            |me, n| {
                match n {
                    Notification::MemberCreated { duid: Some(duid) } if duid.eq_ignore_ascii_case(&me.console.duid) => joined = true,
                    // PSN gives a PS4 no device id before it joins: the first member that
                    // brings a well-formed one is the console.
                    Notification::MemberCreated { duid: Some(duid) }
                        if me.console.platform == Platform::Ps4
                            && me.console.duid.is_empty()
                            && duid.len() == 64
                            && duid.bytes().all(|b| b.is_ascii_hexdigit()) =>
                    {
                        me.console.duid = duid.to_ascii_lowercase();
                        joined = true;
                    }
                    Notification::CustomData1(Some(s)) => secret = Some(s),
                    Notification::SessionMessage(Some(m)) if m.action == Action::Offer => me.keep_offer(m),
                    _ => {}
                }
                Ok(if joined { secret } else { None })
            },
        )?;
        remote.secret.custom_data1 = custom_data1;
        Ok(remote)
    }

    /// What registration with the console needs.
    pub fn regist_secret(&self) -> RegistSecret {
        self.secret
    }

    /// Waits for a notification `pick` accepts. Fails with `what` when `limit` runs out, and
    /// at once when PSN ends our session or the push channel is lost. Setting `stop` ends
    /// the wait within [`STOP_POLL`].
    fn wait<T>(
        &mut self,
        limit: Duration,
        what: &'static str,
        stop: &AtomicBool,
        mut pick: impl FnMut(&mut Remote, Notification) -> Result<Option<T>, Error>,
    ) -> Result<T, Error> {
        let deadline = Instant::now() + limit;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(Error::Remote(STOPPED));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.notices.recv_timeout(left.min(STOP_POLL)) {
                Ok(Ok(Notification::SessionDeleted { session_id })) if session_id.as_deref() == Some(&self.created.session_id) => {
                    return Err(Error::Remote("PSN ended the session"));
                }
                Ok(Ok(n)) => {
                    if let Some(found) = pick(self, n)? {
                        return Ok(found);
                    }
                }
                Ok(Err(e)) => return Err(e),
                Err(mpsc::RecvTimeoutError::Timeout) if left > STOP_POLL => {}
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(Error::Remote(what)),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::Remote("the connection to PSN was lost")),
            }
        }
    }

    fn send(&self, message: &Message) -> Result<(), Error> {
        self.signal.message(&self.created, &self.console, message)
    }

    /// Waits for the console's message of this kind (and request id, if given). An OFFER
    /// already answered is acknowledged again; a
    /// new one that is not awaited is kept for the next punch.
    fn wait_message(&mut self, action: Action, req_id: Option<u32>, stop: &AtomicBool) -> Result<Message, Error> {
        self.wait(psn_api::SESSION_START_TIMEOUT, NO_ANSWER, stop, |me, n| {
            let Notification::SessionMessage(Some(m)) = n else { return Ok(None) };
            match m.action {
                Action::Terminate => Err(Error::Remote("the console ended the session")),
                Action::Offer if me.handled.contains(&m.req_id) => me.send(&Message::result(m.req_id)).map(|()| None),
                a if a == action && req_id.is_none_or(|id| id == m.req_id) => Ok(Some(m)),
                Action::Offer => {
                    me.keep_offer(m);
                    Ok(None)
                }
                _ => Ok(None),
            }
        })
    }

    fn keep_offer(&mut self, offer: Message) {
        if self.offers.len() < OFFERS_MAX {
            self.offers.push_back(offer);
        }
    }

    fn next_req_id(&mut self) -> u32 {
        let id = self.req_id;
        self.req_id += 1;
        id
    }

    /// Opens a UDP path to the console: exchanges offers through PSN, finds which of the
    /// console's addresses answers, and settles on it. Takes up to about a minute when the
    /// console is slow, a few seconds normally. Setting `stop` (from another thread) ends it
    /// early with an error; the session can then only be dropped.
    pub fn punch(&mut self, stop: &AtomicBool) -> Result<Punched, Error> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|_| Error::Remote("could not open a UDP socket"))?;
        let port = socket.local_addr().map_err(|_| Error::Remote("could not open a UDP socket"))?.port();
        let (public, local_ip) = self.public_address(&socket)?;
        let ours = holepunch::offer_candidates(SocketAddrV4::new(local_ip, port), public);
        // Our offer names the console's session id as known before its offer for this
        // socket: the offer is built first.
        let peer_sid = self.sid_console;

        let offer = loop {
            let offer = match self.offers.pop_front() {
                Some(offer) => offer,
                None => self.wait_message(Action::Offer, None, stop)?,
            };
            if !self.handled.contains(&offer.req_id) {
                break offer;
            }
        };
        let conn = offer.conn.ok_or(Error::Remote("the console's offer could not be read"))?;
        let sid_console = u16::try_from(conn.sid).map_err(|_| Error::Remote("the console's offer could not be read"))?;
        self.handled.push(offer.req_id);
        self.sid_console = conn.sid;
        self.send(&Message::result(offer.req_id))?;

        let offer_id = self.next_req_id();
        self.send(&Message::offer(offer_id, self.sid_local, peer_sid, self.hashed_id, ours.clone()))?;
        if self.wait_message(Action::Result, Some(offer_id), stop)?.error != 0 {
            return Err(Error::Remote("the console refused the connection"));
        }

        let probe = Probe { hashed_id_local: self.hashed_id, hashed_id_console: conn.hashed_id, sid_local: self.sid_local, sid_console };
        let selected = check(&socket, probe, &probe_targets(&conn.candidates, *public.ip()), &ours, stop)?;
        socket.connect(selected.peer).map_err(|_| Error::Remote(UNREACHABLE))?;
        let same_network = same_network(&selected.candidate);

        // From here the console probes the chosen path from its side and wants answers, before
        // and a little after the accept. They are answered alongside the accept exchange, so
        // the punch waits for neither in turn.
        let accepted = AtomicBool::new(false);
        let exchanged = std::thread::scope(|scope| {
            scope.spawn(|| answer_probes(&socket, &probe, selected.peer, stop, &accepted));
            let exchanged = (|| {
                let accept_id = self.next_req_id();
                self.send(&Message::accept(accept_id, self.sid_local, conn.sid, selected.candidate))?;
                let accept = self.wait_message(Action::Accept, None, stop)?;
                self.send(&Message::result(accept.req_id))
            })();
            accepted.store(true, Ordering::Relaxed);
            exchanged
        });
        exchanged?;
        Ok(Punched { socket, peer: selected.peer, same_network })
    }

    /// This socket's public address, from the first STUN server that answers, and the address
    /// this machine uses towards the internet. One answer is enough: on a network that maps
    /// each destination to its own port, a second server would only tell us the punch may
    /// need the console to find us from a port we did not announce (a DERIVED candidate),
    /// which it tries anyway.
    fn public_address(&self, socket: &UdpSocket) -> Result<(SocketAddrV4, Ipv4Addr), Error> {
        for (host, port) in &self.stun_servers {
            let server = (host.as_str(), *port).to_socket_addrs().ok().and_then(|mut all| all.find(SocketAddr::is_ipv4));
            let Some(server) = server else { continue };
            let Some(public) = stun_query(socket, server) else { continue };
            // No packet is sent: connecting a UDP socket only picks the route.
            let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|s| s.connect(server).and_then(|()| s.local_addr()));
            if let Ok(SocketAddr::V4(local)) = route {
                return Ok((public, *local.ip()));
            }
        }
        Err(Error::Remote("could not find this network's public address (no STUN server answered)"))
    }
}

impl Drop for Remote {
    /// Leaves the session, which ends it. Best effort.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.signal.leave(&self.created);
    }
}

pub(crate) fn stun_query(socket: &UdpSocket, server: SocketAddr) -> Option<SocketAddrV4> {
    let transaction = random().ok()?;
    let mut buf = [0u8; 1500];
    for _ in 0..2 {
        socket.send_to(&stun::binding_request(transaction), server).ok()?;
        let until = Instant::now() + STUN_WAIT;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            socket.set_read_timeout(Some(left)).ok()?;
            match socket.recv_from(&mut buf) {
                Ok((n, from)) if from == server => {
                    if let Some(public) = stun::parse_binding_response(&buf[..n], &transaction) {
                        return Some(public);
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    None
}

/// Answers the console's probes on a socket connected to it. Once `accepted` is set, it
/// goes on until [`LATE_PROBES`] pass without a request, [`PROBES_MAX`] at most; the stop
/// flag ends it at any time.
fn answer_probes(socket: &UdpSocket, probe: &Probe, peer: SocketAddrV4, stop: &AtomicBool, accepted: &AtomicBool) {
    if socket.set_read_timeout(Some(STOP_POLL)).is_err() {
        return;
    }
    let mut last_request = Instant::now();
    let mut accepted_at = None;
    let mut buf = [0u8; 1500];
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if accepted_at.is_none() && accepted.load(Ordering::Relaxed) {
            accepted_at = Some(now);
        }
        if let Some(at) = accepted_at
            && (now >= at.max(last_request) + LATE_PROBES || now >= at + PROBES_MAX)
        {
            return;
        }
        if let Ok(n) = socket.recv(&mut buf)
            && let Some(answer) = probe.answer(&buf[..n], peer)
        {
            let _ = socket.send(&answer);
            last_request = Instant::now();
        }
    }
}

/// The console answered on its LAN address, which only a console on this network can do (its
/// hashed id must match). An answer on a public address that equals ours is not counted: behind
/// carrier-grade NAT many homes share one public address, so it doesn't prove the same home.
fn same_network(answered: &Candidate) -> bool {
    answered.kind == holepunch::CandidateKind::Local
}

/// The console's candidates worth probing. Its LAN addresses only mean something when it
/// sits behind the same public address as we do (the same home network); from anywhere else
/// they would point probes at whatever happens to have those addresses on our own network.
fn probe_targets(candidates: &[Candidate], our_public: Ipv4Addr) -> Vec<Candidate> {
    let ours = our_public.to_string();
    let same_network = candidates.iter().any(|c| c.kind != holepunch::CandidateKind::Local && c.addr == ours);
    candidates.iter().filter(|c| same_network || c.kind != holepunch::CandidateKind::Local).cloned().collect()
}

/// Probes the console's candidates until one answers (`check_candidates`).
fn check(socket: &UdpSocket, probe: Probe, candidates: &[Candidate], ours: &[Candidate], stop: &AtomicBool) -> Result<Selected, Error> {
    let mut check = Check::new(probe, random()?, candidates, ours).ok_or(Error::Remote(UNREACHABLE))?;
    socket.set_read_timeout(Some(Duration::from_millis(50))).map_err(|_| Error::Remote(UNREACHABLE))?;
    let mut buf = [0u8; 1500];
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Remote(STOPPED));
        }
        // A candidate may be unroutable from here (the console's LAN address): not an error.
        for (to, packet) in check.poll(Instant::now()).map_err(|_| Error::Remote(UNREACHABLE))? {
            let _ = socket.send_to(&packet, to);
        }
        match socket.recv_from(&mut buf) {
            Ok((n, SocketAddr::V4(from))) => {
                let (send, selected) = check.receive(from, &buf[..n]);
                for (to, packet) in send {
                    let _ = socket.send_to(&packet, to);
                }
                if let Some(selected) = selected {
                    return Ok(selected);
                }
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::holepunch::CandidateKind;
    use std::sync::Mutex;

    const DUID: &str = "00000007000a00c00001028700140023aabbccddeeff00112233445566778899";
    const SESSION: &str = "01234567-89ab-cdef-0123-456789abcdef";
    const CONSOLE_HASH: [u8; 20] = [0xBB; 20];
    const SECRET: [u8; 16] = [7; 16];

    struct Channel(mpsc::Receiver<Notification>);

    impl Notices for Channel {
        fn next(&mut self, wait: Duration) -> Result<Option<Notification>, Error> {
            match self.0.recv_timeout(wait) {
                Ok(n) => Ok(Some(n)),
                Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => Err(Error::Remote("test channel closed")),
            }
        }
    }

    /// PSN and the console's signalling side, scripted: answers each call with the
    /// notifications a console would cause, and records what the client sent.
    #[derive(Clone)]
    struct Psn {
        push: mpsc::Sender<Notification>,
        sent: Arc<Mutex<Vec<String>>>,
        /// Where the fake console listens for probes; None: it never joins.
        console: Option<SocketAddrV4>,
        offers: Arc<Mutex<u32>>,
    }

    impl Psn {
        fn note(&self, what: String) {
            self.sent.lock().unwrap().push(what);
        }

        fn console_says(&self, message: Message) {
            let _ = self.push.send(Notification::SessionMessage(Some(message)));
        }

        fn console_offer(&self) {
            let Some(at) = self.console else { return };
            let mut n = self.offers.lock().unwrap();
            *n += 1;
            let candidate = Candidate { kind: CandidateKind::Static, addr: at.ip().to_string(), mapped_addr: "0.0.0.0".into(), port: at.port(), mapped_port: 0 };
            let offer = Message::offer(100 + *n, 0x0309, 0, CONSOLE_HASH, vec![candidate]);
            // The console repeats its offer; the copy must be acknowledged, not acted on.
            self.console_says(offer.clone());
            self.console_says(offer);
        }
    }

    impl Signal for Psn {
        fn create(&self) -> Result<Created, Error> {
            self.note("create".into());
            let _ = self.push.send(Notification::SessionCreated { online_id: Some("someone".into()) });
            let _ = self.push.send(Notification::MemberCreated { duid: None });
            Ok(Created { session_id: SESSION.into(), account_id: 42 })
        }

        fn start(&self, _: &Created, console: &PsnConsole, _: &[u8; 16], _: &[u8; 16]) -> Result<(), Error> {
            self.note("start".into());
            if self.console.is_some() {
                let _ = self.push.send(Notification::Other);
                let _ = self.push.send(Notification::MemberCreated { duid: Some(console.duid.to_ascii_uppercase()) });
                let _ = self.push.send(Notification::CustomData1(Some(SECRET)));
                self.console_offer();
            }
            Ok(())
        }

        fn wake_ps4(&self, _: &Created, online_id: &str, _: &[u8; 16], _: &[u8; 16]) -> Result<(), Error> {
            self.note(format!("wake {online_id}"));
            if self.console.is_some() {
                let _ = self.push.send(Notification::MemberCreated { duid: Some(DUID.to_ascii_uppercase()) });
                let _ = self.push.send(Notification::CustomData1(Some(SECRET)));
                self.console_offer();
            }
            Ok(())
        }

        fn message(&self, _: &Created, _: &PsnConsole, message: &Message) -> Result<(), Error> {
            self.note(format!("{:?} {}", message.action, message.req_id));
            match message.action {
                Action::Offer => self.console_says(Message::result(message.req_id)),
                Action::Accept => {
                    let selected = message.conn.as_ref().unwrap().candidates[0].clone();
                    self.console_says(Message::accept(200, 0x0309, 0, selected));
                }
                _ => {}
            }
            Ok(())
        }

        fn leave(&self, _: &Created) -> Result<(), Error> {
            self.note("leave".into());
            Ok(())
        }
    }

    /// A STUN server on loopback that reports the address it was asked from.
    fn stun_server() -> (String, u16) {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            while let Ok((n, SocketAddr::V4(from))) = sock.recv_from(&mut buf) {
                if n != 20 {
                    continue;
                }
                let mut reply = vec![0x01, 0x01, 0x00, 0x0c];
                reply.extend_from_slice(&buf[4..20]);
                reply.extend_from_slice(&[0x00, 0x01, 0x00, 0x08, 0x00, 0x01]);
                reply.extend_from_slice(&from.port().to_be_bytes());
                reply.extend_from_slice(&from.ip().octets());
                let _ = sock.send_to(&reply, from);
            }
        });
        ("127.0.0.1".into(), port)
    }

    /// The console's UDP side: answers probes that name both parties, and probes back.
    fn console_udp() -> SocketAddrV4 {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(addr) = sock.local_addr().unwrap() else { unreachable!() };
        std::thread::spawn(move || {
            let mut buf = [0u8; 128];
            while let Ok((n, from)) = sock.recv_from(&mut buf) {
                if n != 88 || buf[0] != 0x06 || buf[0x24..0x38] != CONSOLE_HASH {
                    continue;
                }
                let mut reply = [0u8; 88];
                reply[0] = 0x07;
                reply[0x04..0x18].copy_from_slice(&CONSOLE_HASH);
                reply[0x24..0x38].copy_from_slice(&buf[0x04..0x18]);
                reply[0x4b..0x50].copy_from_slice(&buf[0x4b..0x50]);
                let _ = sock.send_to(&reply, from);
            }
        });
        addr
    }

    fn console() -> PsnConsole {
        PsnConsole { name: "PS5-Fixture".into(), duid: DUID.into(), remote_play: true, platform: crate::Platform::Ps5 }
    }

    fn psn(console: Option<SocketAddrV4>) -> (Psn, Box<Channel>) {
        let (tx, rx) = mpsc::channel();
        (Psn { push: tx, sent: Arc::default(), console, offers: Arc::default() }, Box::new(Channel(rx)))
    }

    /// Stopped before PSN has opened the session, or while the console is awaited (which
    /// would otherwise take the full 30 s): the open gives up at once and leaves the session.
    #[test]
    fn a_stopped_open_gives_up_within_the_poll_and_leaves_the_session() {
        let (psn, channel) = psn(None);
        let started = Instant::now();
        let stopped = Remote::open_until(Box::new(psn.clone()), channel, &console(), None, &AtomicBool::new(true));
        assert!(matches!(stopped, Err(Error::Remote(STOPPED))));
        assert!(started.elapsed() <= Duration::from_secs(2), "took {:?}", started.elapsed());
        assert_eq!(*psn.sent.lock().unwrap(), ["create", "leave"]);

        // The console never joins; the flag goes up while it is awaited.
        let (psn, channel) = self::psn(None);
        let give_up = AtomicBool::new(false);
        let (stopped, took) = std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                give_up.store(true, Ordering::Relaxed);
            });
            let started = Instant::now();
            let stopped = Remote::open_until(Box::new(psn.clone()), channel, &console(), None, &give_up);
            (stopped, started.elapsed())
        });
        assert!(matches!(stopped, Err(Error::Remote(STOPPED))));
        assert!(took <= Duration::from_secs(2), "took {took:?}");
        assert_eq!(*psn.sent.lock().unwrap(), ["create", "start", "leave"]);
    }

    #[test]
    fn a_console_is_reached_for_control_and_then_for_the_stream() {
        let console_at = console_udp();
        let (psn, channel) = psn(Some(console_at));
        let mut remote = Remote::open(Box::new(psn.clone()), channel, &console(), Some(vec![stun_server(), stun_server()])).unwrap();
        let secret = remote.regist_secret();
        assert_eq!(secret.custom_data1, SECRET);
        assert_eq!(secret.account_id, 42u64.to_le_bytes());
        assert_ne!(secret.data1, secret.data2);

        let ctrl = remote.punch(&AtomicBool::new(false)).unwrap();
        assert_eq!(ctrl.peer, console_at);
        assert_eq!(ctrl.socket.peer_addr().unwrap(), SocketAddr::V4(console_at), "connected to the console");
        // The fake console answers on its STATIC candidate: a shared public address isn't home.
        assert!(!ctrl.same_network, "only a LAN answer counts as this network");

        // The console offers again for the stream socket.
        psn.console_offer();
        let data = remote.punch(&AtomicBool::new(false)).unwrap();
        assert_eq!(data.peer, console_at);
        assert_ne!(data.socket.local_addr().unwrap(), ctrl.socket.local_addr().unwrap());

        drop(remote);
        let sent = psn.sent.lock().unwrap().clone();
        assert_eq!(
            sent,
            [
                "create", "start",
                // Control: acknowledge the console's offer, offer (the console's repeated offer
                // is only acknowledged again), accept, acknowledge its accept.
                "Result 101", "Offer 1", "Result 101", "Accept 2", "Result 200",
                "Result 102", "Offer 3", "Result 102", "Accept 4", "Result 200",
                "leave",
            ]
        );
    }

    #[test]
    fn a_ps4_is_woken_and_known_by_the_device_id_it_joins_with() {
        let console_at = console_udp();
        let (psn, channel) = psn(Some(console_at));
        let mut remote =
            Remote::open(Box::new(psn.clone()), channel, &PsnConsole::main_ps4(), Some(vec![stun_server(), stun_server()])).unwrap();
        assert_eq!(remote.console.duid, DUID.to_ascii_lowercase());
        assert_eq!(remote.regist_secret().custom_data1, SECRET);
        assert_eq!(remote.punch(&AtomicBool::new(false)).unwrap().peer, console_at);
        drop(remote);
        assert_eq!(psn.sent.lock().unwrap()[..2], ["create", "wake someone"]);
    }

    #[test]
    fn a_console_that_never_joins_is_reported_and_the_session_left() {
        let (psn, channel) = psn(None);
        // Shorten the wait by ending the session from PSN's side.
        let push = psn.push.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let _ = push.send(Notification::SessionDeleted { session_id: Some("another-session".into()) });
            let _ = push.send(Notification::SessionDeleted { session_id: Some(SESSION.into()) });
        });
        let error = Remote::open(Box::new(psn.clone()), channel, &console(), Some(vec![])).err().unwrap();
        assert_eq!(error.to_string(), "PSN ended the session");
        assert_eq!(psn.sent.lock().unwrap().clone(), ["create", "start", "leave"]);
    }

    #[test]
    fn only_a_lan_answer_means_the_same_network() {
        let at = |kind, addr: &str| Candidate { kind, addr: addr.into(), mapped_addr: "0.0.0.0".into(), port: 9303, mapped_port: 0 };
        assert!(same_network(&at(CandidateKind::Local, "192.168.1.20")), "its LAN address answered");
        // Equal to our public address, which a whole carrier-grade NAT may share.
        assert!(!same_network(&at(CandidateKind::Static, "203.0.113.7")));
        assert!(!same_network(&at(CandidateKind::Stun, "198.51.100.4")));
        assert!(!same_network(&at(CandidateKind::Derived, "198.51.100.4")));
    }

    #[test]
    fn without_a_stun_answer_the_punch_fails_before_any_offer() {
        let (psn, channel) = psn(Some(console_udp()));
        let mut remote = Remote::open(Box::new(psn.clone()), channel, &console(), Some(vec![])).unwrap();
        assert!(remote.punch(&AtomicBool::new(false)).err().unwrap().to_string().contains("public address"));
        assert_eq!(psn.sent.lock().unwrap().clone(), ["create", "start"]);
    }

    #[test]
    fn an_unreachable_console_fails_the_punch() {
        // The console announces an address where nobody answers.
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(nowhere) = silent.local_addr().unwrap() else { unreachable!() };
        let probe = Probe { hashed_id_local: [1; 20], hashed_id_console: [2; 20], sid_local: 1, sid_console: 2 };
        let ours = holepunch::offer_candidates(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5), SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5));
        let theirs = [Candidate { kind: CandidateKind::Static, addr: "127.0.0.1".into(), mapped_addr: "0.0.0.0".into(), port: nowhere.port(), mapped_port: 0 }];
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let started = Instant::now();
        let error = check(&socket, probe, &theirs, &ours, &AtomicBool::new(false)).err().unwrap();
        assert_eq!(error.to_string(), UNREACHABLE);
        assert!(started.elapsed() >= holepunch::PROBE_INTERVAL * holepunch::PROBE_TRIES, "all tries were made");
    }

    #[test]
    fn stop_ends_a_punch_that_waits_for_the_console() {
        let (psn, channel) = psn(Some(console_udp()));
        let mut remote = Remote::open(Box::new(psn.clone()), channel, &console(), Some(vec![stun_server(), stun_server()])).unwrap();
        remote.punch(&AtomicBool::new(false)).unwrap();
        // No second offer comes: without the stop this waits for the console's full limit.
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        let error = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                stop.store(true, Ordering::Relaxed);
            });
            remote.punch(&stop).err().unwrap()
        });
        assert_eq!(error.to_string(), STOPPED);
        assert!(started.elapsed() < Duration::from_secs(5), "stopped within the poll, not the console's limit");
    }

    #[test]
    fn stop_ends_the_candidate_check() {
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(nowhere) = silent.local_addr().unwrap() else { unreachable!() };
        let probe = Probe { hashed_id_local: [1; 20], hashed_id_console: [2; 20], sid_local: 1, sid_console: 2 };
        let ours = holepunch::offer_candidates(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5), SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5));
        let theirs = [Candidate { kind: CandidateKind::Static, addr: "127.0.0.1".into(), mapped_addr: "0.0.0.0".into(), port: nowhere.port(), mapped_port: 0 }];
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let error = check(&socket, probe, &theirs, &ours, &AtomicBool::new(true)).err().unwrap();
        assert_eq!(error.to_string(), STOPPED);
    }

    #[test]
    fn the_consoles_lan_addresses_are_probed_only_from_its_own_network() {
        let candidate = |kind, addr: &str| Candidate { kind, addr: addr.into(), mapped_addr: "0.0.0.0".into(), port: 9303, mapped_port: 0 };
        let theirs = [candidate(CandidateKind::Static, "198.51.100.9"), candidate(CandidateKind::Local, "192.168.1.50")];
        let kinds = |public: [u8; 4]| probe_targets(&theirs, Ipv4Addr::from(public)).iter().map(|c| c.kind).collect::<Vec<_>>();
        assert_eq!(kinds([203, 0, 113, 7]), [CandidateKind::Static], "away from home");
        assert_eq!(kinds([198, 51, 100, 9]), [CandidateKind::Static, CandidateKind::Local], "behind the same router");
    }

    #[test]
    fn uuids_are_version_4() {
        assert_eq!(uuid_v4([0xff; 16]), "ffffffff-ffff-4fff-bfff-ffffffffffff");
        assert_eq!(uuid_v4([0; 16]), "00000000-0000-4000-8000-000000000000");
    }
}
