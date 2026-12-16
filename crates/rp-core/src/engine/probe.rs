//! Drives rp-proto's sans-IO Senkusha over a UDP socket: RTT and MTU between ctrl and the stream Takion.

use rp_proto::senkusha::{self, Senkusha, SenkushaConfig, SenkushaResult};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Cap until the first ping answers. Takion alone would retry its handshake for 15 s; a
/// console that doesn't answer here should not hold up the stream that long.
const PROBE_CAP: Duration = Duration::from_secs(8);
/// [`PROBE_CAP`] on the punched PSN socket, where the console answers at once or not at all
/// and the connect is already waiting.
const PSN_FIRST_ANSWER_CAP: Duration = Duration::from_millis(1500);
/// Cap once pings answer: the MTU search on a slow path with a reduced MTU (500 ms step
/// timeout, 3 tries per failing step, both directions) needs more than [`PROBE_CAP`].
const PROBE_CAP_REACHABLE: Duration = Duration::from_secs(20);
/// Longest single recv wait, so `stop` is noticed promptly.
const MAX_WAIT: Duration = Duration::from_millis(100);

/// What one probe run found.
pub(crate) enum Outcome {
    Measured(SenkushaResult),
    /// The console or path failed the probe; [`SenkushaResult::fallback`] stands for the session.
    Failed(String),
    /// Cut short by `abort`: says nothing about the network, so the next attempt measures again.
    Aborted(String),
}

/// The per-session probe state: measured once, kept across reconnect attempts.
#[derive(Clone, Copy, Default)]
pub(crate) enum Probe {
    #[default]
    Pending,
    Measured(SenkushaResult),
    Failed,
}

impl Probe {
    pub(crate) fn result(self) -> Option<SenkushaResult> {
        match self {
            Probe::Measured(r) => Some(r),
            Probe::Pending | Probe::Failed => None,
        }
    }
}

/// Runs the probe; `abort` (ctrl ended) cuts it short as [`Outcome::Aborted`].
pub(crate) fn run(host: IpAddr, stop: impl Fn() -> bool, abort: &AtomicBool, tag: u32, rng: u64) -> Outcome {
    outcome(measure_at(SocketAddr::new(host, senkusha::PORT), stop, abort, tag, rng), abort)
}

/// Runs the probe on a socket the stream will use afterwards: the second hole punched
/// through PSN, connected to the console, which answers there before the switch to the
/// stream connection. A console that does not answer within [`PSN_FIRST_ANSWER_CAP`] is
/// not waited for: the stream has a fallback, and the connect should not stall on it.
pub(crate) fn run_on(sock: &UdpSocket, stop: impl Fn() -> bool, abort: &AtomicBool, tag: u32, rng: u64) -> Outcome {
    outcome(measure_on(sock, PSN_FIRST_ANSWER_CAP, stop, abort, tag, rng), abort)
}

fn outcome(measured: Result<SenkushaResult, String>, abort: &AtomicBool) -> Outcome {
    match measured {
        Ok(r) => Outcome::Measured(r),
        Err(e) if abort.load(Ordering::Acquire) => Outcome::Aborted(e),
        Err(e) => Outcome::Failed(e),
    }
}

/// The probe against an explicit console address (the port is injectable for tests).
fn measure_at(addr: SocketAddr, stop: impl Fn() -> bool, abort: &AtomicBool, tag: u32, rng: u64) -> Result<SenkushaResult, String> {
    let any: IpAddr = if addr.is_ipv6() { Ipv6Addr::UNSPECIFIED.into() } else { Ipv4Addr::UNSPECIFIED.into() };
    let sock = UdpSocket::bind((any, 0)).map_err(|e| format!("bind: {e}"))?;
    // Connected, so ICMP frag-needed reaches us as an error on a later call (see rp-net).
    sock.connect(addr).map_err(|e| format!("connect: {e}"))?;
    measure_on(&sock, PROBE_CAP, stop, abort, tag, rng)
}

/// The probe over a connected socket, which is left as it was found: don't-fragment off,
/// no read timeout. `first_answer_cap` is how long to wait for the first ping's answer.
fn measure_on(
    sock: &UdpSocket,
    first_answer_cap: Duration,
    stop: impl Fn() -> bool,
    abort: &AtomicBool,
    tag: u32,
    rng: u64,
) -> Result<SenkushaResult, String> {
    // Without a real don't-fragment bit the MTU search would measure the fragmenter, not the path.
    let measure_mtu = rp_net::set_dont_fragment(sock, true).is_ok();
    let measured = measure_loop(sock, measure_mtu, first_answer_cap, stop, abort, tag, rng);
    if measure_mtu {
        let _ = rp_net::set_dont_fragment(sock, false);
    }
    let _ = sock.set_read_timeout(None);
    measured
}

fn measure_loop(
    sock: &UdpSocket,
    measure_mtu: bool,
    first_answer_cap: Duration,
    stop: impl Fn() -> bool,
    abort: &AtomicBool,
    tag: u32,
    rng: u64,
) -> Result<SenkushaResult, String> {
    let mut cfg = SenkushaConfig::new(tag, rng);
    cfg.measure_mtu = measure_mtu;
    let mut sk = Senkusha::new(cfg);

    let t0 = Instant::now();
    let now_us = || t0.elapsed().as_micros() as u64;
    // A failed send (oversize with DF: EMSGSIZE, or WSAEMSGSIZE on Windows) is a probe that
    // never gets its pong; the step timeout handles it, so the error itself is not inspected.
    let mut send = |d: &[u8]| {
        let _ = sock.send(d);
    };
    let mut buf = [0u8; 2048];
    loop {
        if stop() || abort.load(Ordering::Acquire) {
            // Tell the console we are leaving (a no-op before BANG), so it frees the slot.
            sk.abort(now_us(), &mut send);
            return Err("stopped".into());
        }
        let cap = if sk.pings_ok() > 0 { PROBE_CAP_REACHABLE } else { first_answer_cap };
        if t0.elapsed() >= cap {
            sk.abort(now_us(), &mut send);
            return Err("timed out".into());
        }
        let t = now_us();
        if let Some(o) = sk.poll(t, &mut send) {
            return o.map_err(|e| e.to_string());
        }
        let wait = sk.poll_timeout().map_or(MAX_WAIT, |at| Duration::from_micros(at.saturating_sub(t)));
        sock.set_read_timeout(Some(wait.clamp(Duration::from_millis(1), MAX_WAIT))).map_err(|e| e.to_string())?;
        match sock.recv(&mut buf) {
            // Empty reads would read as a Takion disconnect; the connected socket already
            // drops datagrams from other addresses.
            Ok(0) => {}
            Ok(n) => {
                if let Some(o) = sk.handle_datagram(now_us(), &mut buf[..n], &mut send) {
                    return o.map_err(|e| e.to_string());
                }
            }
            // ICMP port unreachable: ECONNREFUSED on Unix, WSAECONNRESET on Windows.
            Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset) => {
                return Err("console refused the probe port".into());
            }
            // Read timeouts, and deferred ICMP errors (frag-needed, EMSGSIZE) that the step
            // timeout already covers.
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rp_proto::av::{self, AvHeader};
    use rp_proto::packet::{PACKET_TYPE_AUDIO, PACKET_TYPE_CONTROL};
    use rp_proto::takion::{
        A_RWND, CHUNK_TYPE_COOKIE, CHUNK_TYPE_DATA, CHUNK_TYPE_INIT, COOKIE_SIZE, DataChunk, INBOUND_STREAMS, InitPayload,
        OUTBOUND_STREAMS, encode_cookie_ack, encode_data, encode_data_ack,
        encode_init_ack, parse_message,
    };
    use std::sync::Arc;
    use std::thread;

    const CLIENT_TAG: u32 = 0x1122_3344;
    const CONSOLE_TAG: u32 = 0x5566_7788;
    /// Protobuf `TakionMessage.type` values (hand-encoded: rp-core has no prost).
    const T_DISCONNECT: u8 = 8;
    const T_SENKUSHA: u8 = 12;
    const T_PROTOCOL_REQUEST: u8 = 31;
    /// type 32 (protocol request ack), payload { version 9 }.
    const PROTOCOL_ACK: [u8; 7] = [0x08, 0x20, 0x82, 0x02, 0x02, 0x08, 0x09];
    /// type 1 (BANG), payload { server_version 9 }.
    const BANG: [u8; 6] = [0x08, 0x01, 0x1a, 0x02, 0x08, 0x09];

    /// Protobuf fields as (number, varint value, length-delimited bytes); other wire types end the walk.
    fn fields(mut b: &[u8]) -> Vec<(u32, u64, &[u8])> {
        fn varint(b: &[u8]) -> Option<(u64, usize)> {
            let mut v = 0u64;
            for (i, &x) in b.iter().enumerate().take(10) {
                v |= u64::from(x & 0x7f) << (7 * i);
                if x & 0x80 == 0 {
                    return Some((v, i + 1));
                }
            }
            None
        }
        let mut out = vec![];
        while let Some((key, n)) = varint(b) {
            b = &b[n..];
            match key & 7 {
                0 => {
                    let Some((v, n)) = varint(b) else { break };
                    out.push(((key >> 3) as u32, v, &b[..0]));
                    b = &b[n..];
                }
                2 => {
                    let Some((len, n)) = varint(b) else { break };
                    let Some(body) = b.get(n..n + len as usize) else { break };
                    out.push(((key >> 3) as u32, 0, body));
                    b = &b[n + len as usize..];
                }
                _ => break,
            }
        }
        out
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        /// Answers everything, echoes pings.
        Full,
        /// Handshake, BANG and DATA_ACKs, but never a pong.
        NoPong,
    }

    #[derive(Default)]
    struct Seen {
        big: AtomicBool,
        /// First Senkusha command: the client only sends one after taking BANG.
        post_bang: AtomicBool,
        disconnect: AtomicBool,
    }

    struct Console {
        sock: UdpSocket,
        mode: Mode,
        seen: Arc<Seen>,
        seq: u32,
        client_mtu_cmds: u32,
    }

    impl Console {
        fn data(&mut self, pb: &[u8]) -> Vec<u8> {
            let mut b = vec![0u8; 64 + pb.len()];
            let n = encode_data(&mut b, CLIENT_TAG, 0, 1, self.seq, 1, Some(0), pb).unwrap();
            b.truncate(n);
            self.seq = self.seq.wrapping_add(1);
            b
        }

        fn on_datagram(&mut self, d: &[u8]) -> Vec<Vec<u8>> {
            let mut out = vec![];
            if d.is_empty() {
                return out;
            }
            if d[0] == PACKET_TYPE_CONTROL {
                let Ok(m) = parse_message(d) else { return out };
                match m.chunk_type {
                    CHUNK_TYPE_INIT => {
                        let init = InitPayload {
                            tag: CONSOLE_TAG,
                            a_rwnd: A_RWND,
                            outbound_streams: OUTBOUND_STREAMS,
                            inbound_streams: INBOUND_STREAMS,
                            initial_seq_num: CONSOLE_TAG,
                        };
                        out.push(encode_init_ack(CLIENT_TAG, &init, &[7; COOKIE_SIZE]).to_vec());
                    }
                    CHUNK_TYPE_COOKIE => out.push(encode_cookie_ack(CLIENT_TAG).to_vec()),
                    CHUNK_TYPE_DATA => {
                        let c = DataChunk::parse(m.payload).unwrap();
                        out.push(encode_data_ack(CLIENT_TAG, 0, c.seq_num, A_RWND).to_vec());
                        self.on_message(c.data, &mut out);
                    }
                    _ => {}
                }
            } else if d[0] == PACKET_TYPE_AUDIO && self.mode == Mode::Full {
                // RTT pings and padded MTU-out probes: the pong is the same datagram.
                out.push(d.to_vec());
            }
            out
        }

        fn on_message(&mut self, pb: &[u8], out: &mut Vec<Vec<u8>>) {
            match pb.get(1).copied() {
                Some(T_PROTOCOL_REQUEST) => out.push(self.data(&PROTOCOL_ACK)),
                Some(0) => {
                    self.seen.big.store(true, Ordering::Release);
                    out.push(self.data(&BANG));
                }
                Some(T_DISCONNECT) => self.seen.disconnect.store(true, Ordering::Release),
                Some(T_SENKUSHA) if self.mode != Mode::Full => self.seen.post_bang.store(true, Ordering::Release),
                Some(T_SENKUSHA) => {
                    self.seen.post_bang.store(true, Ordering::Release);
                    let Some((_, _, sp)) = fields(pb).into_iter().find(|f| f.0 == 14) else { return };
                    match fields(sp).iter().find(|f| f.0 == 1).map(|f| f.1) {
                        // MTU_COMMAND { id = 1, mtu_req = 2 }: answer with a video packet of that size.
                        Some(1) => {
                            let Some((_, _, mc)) = fields(sp).into_iter().find(|f| f.0 == 3) else { return };
                            let f = fields(mc);
                            let id = f.iter().find(|x| x.0 == 1).map_or(0, |x| x.1);
                            let req = f.iter().find(|x| x.0 == 2).map_or(0, |x| x.1);
                            let mut b = vec![0u8; (req as usize).saturating_sub(28).max(0x20)];
                            let h = AvHeader { is_video: true, frame_index: id as u16, units_in_frame_total: 1, ..Default::default() };
                            av::format_header_v7(&mut b, &h).unwrap();
                            out.push(b);
                        }
                        // CLIENT_MTU_COMMAND: the first (start) is echoed back; the final one only needs its ack.
                        Some(4) => {
                            self.client_mtu_cmds += 1;
                            if self.client_mtu_cmds == 1 {
                                out.push(self.data(pb));
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// Starts a fake console on 127.0.0.1. Stop it with `quit`.
    fn spawn_console(mode: Mode, seen: Arc<Seen>, quit: Arc<AtomicBool>) -> (SocketAddr, thread::JoinHandle<()>) {
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let addr = sock.local_addr().unwrap();
        let mut c = Console { sock, mode, seen, seq: CONSOLE_TAG, client_mtu_cmds: 0 };
        let h = thread::spawn(move || {
            let mut buf = [0u8; 2048];
            while !quit.load(Ordering::Acquire) {
                if let Ok((n, from)) = c.sock.recv_from(&mut buf) {
                    for r in c.on_datagram(&buf[..n]) {
                        let _ = c.sock.send_to(&r, from);
                    }
                }
            }
        });
        (addr, h)
    }

    #[test]
    fn happy_path_measures_rtt() {
        let (seen, quit) = (Arc::new(Seen::default()), Arc::new(AtomicBool::new(false)));
        let (addr, h) = spawn_console(Mode::Full, seen.clone(), quit.clone());
        let t = Instant::now();
        let r = measure_at(addr, || false, &AtomicBool::new(false), CLIENT_TAG, 42);
        quit.store(true, Ordering::Release);
        h.join().unwrap();
        let r = r.expect("probe against the fake console");
        assert_eq!(r.pings_ok, r.pings_sent);
        assert_eq!(r.pings_sent, senkusha::PING_COUNT);
        assert!(r.rtt_us > 0, "rtt {}", r.rtt_us);
        assert!((576..=1454).contains(&r.mtu_in) && (576..=1454).contains(&r.mtu_out), "{r:?}");
        assert!(seen.disconnect.load(Ordering::Acquire), "finish sends DISCONNECT");
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn closed_port_fails_fast() {
        let addr = {
            let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            s.local_addr().unwrap()
        };
        let t = Instant::now();
        let r = measure_at(addr, || false, &AtomicBool::new(false), CLIENT_TAG, 42);
        assert_eq!(r, Err("console refused the probe port".to_string()));
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    }

    #[test]
    fn stop_mid_probe_returns_quickly_and_disconnects() {
        let (seen, quit) = (Arc::new(Seen::default()), Arc::new(AtomicBool::new(false)));
        let (addr, h) = spawn_console(Mode::NoPong, seen.clone(), quit.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let stopper = {
            let (seen, stop) = (seen.clone(), stop.clone());
            thread::spawn(move || {
                let t = Instant::now();
                while !seen.post_bang.load(Ordering::Acquire) {
                    assert!(t.elapsed() < Duration::from_secs(5), "client never got past BANG");
                    thread::sleep(Duration::from_millis(2));
                }
                stop.store(true, Ordering::Release);
                Instant::now()
            })
        };
        let r = measure_at(addr, || stop.load(Ordering::Acquire), &AtomicBool::new(false), CLIENT_TAG, 42);
        let stopped_at = stopper.join().unwrap();
        assert_eq!(r, Err("stopped".to_string()));
        assert!(stopped_at.elapsed() < Duration::from_secs(2), "{:?}", stopped_at.elapsed());
        let t = Instant::now();
        while !seen.disconnect.load(Ordering::Acquire) && t.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(5));
        }
        quit.store(true, Ordering::Release);
        h.join().unwrap();
        assert!(seen.disconnect.load(Ordering::Acquire), "console got no DISCONNECT");
    }
}
