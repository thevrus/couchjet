//! The control connection to a console reached through PSN: RUDP over the hole-punched UDP
//! socket, in the place the TCP connection has on the LAN.
//!
//! Registration, the session request and the control request each start with
//! [`RudpChannel::handshake`] and send their HTTP request with [`RudpChannel::request`]. After
//! the control request the channel is used like the TCP stream: `write_all` whole control
//! messages, `read` what the console sent. Reading also resends what the console has not
//! acknowledged, and sends heartbeat replies unasked, so keep reading. Not
//! yet checked against a console.

use rp_proto::ctrl::{self, msg};
use rp_proto::rudp::{self, Link, Rudp, Want};
use std::io::{self, Read, Write};
use std::net::UdpSocket;
use std::time::{Duration, Instant};

/// The largest datagram read (1500 bytes).
const DATAGRAM_MAX: usize = 1500;

pub struct RudpChannel {
    sock: UdpSocket,
    link: Link,
    read_timeout: Option<Duration>,
    /// Control bytes received and not yet read.
    pending: Vec<u8>,
    finished: bool,
    /// When the last heartbeat reply went out; None until the first one is written.
    heartbeat_at: Option<Instant>,
    heartbeat_every: Duration,
}

fn too_long(_: rudp::FrameTooLong) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "RUDP frame too long")
}

impl RudpChannel {
    /// `sock` must be connected to the console (the hole punch does that). The two numbers
    /// are random.
    pub fn new(sock: UdpSocket, random_counter: u32, random_tag: u32) -> RudpChannel {
        RudpChannel {
            sock,
            link: Link::new(Rudp::new(random_counter, random_tag)),
            read_timeout: None,
            pending: Vec::new(),
            finished: false,
            heartbeat_at: None,
            heartbeat_every: ctrl::REMOTE_HEARTBEAT_INTERVAL,
        }
    }

    /// Sends what `build` makes and waits for the wanted answer, building and sending again
    /// (with a new counter) after each [`rudp::EXPECT_TIMEOUT`] of silence.
    /// Returns the answer's data.
    fn expect(
        &mut self,
        want: Want,
        mut build: impl FnMut(&mut Link) -> Result<Vec<u8>, rudp::FrameTooLong>,
    ) -> io::Result<Vec<u8>> {
        let mut buf = [0u8; DATAGRAM_MAX];
        for _ in 0..rudp::EXPECT_TRIES {
            let packet = build(&mut self.link).map_err(too_long)?;
            self.sock.send(&packet)?;
            let deadline = Instant::now() + rudp::EXPECT_TIMEOUT;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                self.sock.set_read_timeout(Some(left))?;
                match self.sock.recv(&mut buf) {
                    Ok(n) => {
                        // Anything else (a late hole-punch probe, a stray ack) is skipped.
                        if let Some(data) = self.link.answer(&buf[..n], want) {
                            return Ok(data);
                        }
                    }
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => break,
                    Err(e) => return Err(e),
                }
            }
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "no RUDP answer from the console"))
    }

    /// The INIT and COOKIE exchange that opens each request.
    pub fn handshake(&mut self) -> io::Result<()> {
        let init = self.expect(Want::InitResponse, |l| Ok(l.init()))?;
        self.expect(Want::CookieResponse, |l| l.cookie(&init))?;
        Ok(())
    }

    /// Sends an HTTP request as a session message and returns the response, which the console
    /// sends whole in one datagram.
    pub fn request(&mut self, request: &[u8]) -> io::Result<Vec<u8>> {
        let data = self.expect(Want::CtrlMessage, |l| l.request(request))?;
        let response = data.get(2..).unwrap_or(&[]).to_vec();
        if response.is_empty() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty RUDP response"));
        }
        Ok(response)
    }

    /// Closes a one-shot exchange (registration, the session request): acknowledge the
    /// response and wait for the console's goodbye. If none comes, it carries on.
    pub fn finish(&mut self) {
        let _ = self.expect(Want::Finish, |l| Ok(l.ack()));
    }

    /// After the control request's response: acknowledge it; the channel stays open
    pub fn ack(&mut self) -> io::Result<()> {
        self.sock.send(&self.link.ack()).map(drop)
    }

    /// Tells the console to move to the stream connection; `nonce` is 16 random bytes. The
    /// console confirms with control message 0x34.
    pub fn switch_to_stream(&mut self, nonce: [u8; 16]) -> io::Result<()> {
        let packet = self.link.switch_to_stream(nonce, Instant::now());
        self.sock.send(&packet).map(drop)
    }

    /// Like `TcpStream::set_read_timeout`. None waits until something arrives.
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) {
        self.read_timeout = timeout;
    }

    /// Handles one datagram: acknowledgements out, control bytes into `pending`.
    fn take(&mut self, datagram: &[u8]) -> io::Result<()> {
        let received = self.link.receive(datagram);
        for packet in &received.send {
            self.sock.send(packet)?;
        }
        self.pending.extend_from_slice(&received.ctrl);
        self.finished |= received.finished;
        Ok(())
    }

    /// The console ends the session when no heartbeat reply reaches it for 30 s, and a reply
    /// can be lost for good. So once the first one has gone out, another goes out on this
    /// interval without being asked. It has no payload, so no cipher
    /// counter moves.
    fn heartbeat(&mut self) -> io::Result<()> {
        if self.heartbeat_at.is_none_or(|at| at.elapsed() < self.heartbeat_every) {
            return Ok(());
        }
        let now = Instant::now();
        let [hi, lo] = msg::HEARTBEAT_REP.to_be_bytes();
        let packet = self.link.ctrl(&[0, 0, 0, 0, hi, lo, 0, 0], now).map_err(too_long)?;
        self.heartbeat_at = Some(now);
        self.sock.send(&packet).map(drop)
    }

    fn resend(&mut self) -> io::Result<()> {
        for packet in self.link.resend(Instant::now()) {
            self.sock.send(&packet)?;
        }
        Ok(())
    }
}

impl Read for RudpChannel {
    /// Control bytes from the console. `Ok(0)` means the console closed the channel; a
    /// timeout is `WouldBlock`, as on a TCP stream.
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let deadline = self.read_timeout.map(|t| Instant::now() + t);
        let mut buf = [0u8; DATAGRAM_MAX];
        self.heartbeat()?;
        while self.pending.is_empty() && !self.finished {
            self.heartbeat()?;
            self.resend()?;
            let mut wait = rudp::RESEND_POLL;
            if let Some(deadline) = deadline {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                wait = wait.min(left);
            }
            self.sock.set_read_timeout(Some(wait))?;
            match self.sock.recv(&mut buf) {
                Ok(n) => self.take(&buf[..n])?,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                Err(e) => return Err(e),
            }
        }
        let n = out.len().min(self.pending.len());
        out[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
}

impl Write for RudpChannel {
    /// Takes whole control messages (what `Ctrl::take_outgoing` returns) and sends each as
    /// its own RUDP message. Bytes that do not form whole messages are
    /// refused.
    fn write(&mut self, messages: &[u8]) -> io::Result<usize> {
        let mut rest = messages;
        let mut packets = Vec::new();
        while !rest.is_empty() {
            let size = rest.get(..4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
            let Some(message) = size.and_then(|size| rest.get(..8 + size)) else {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "not whole control messages"));
            };
            packets.push(message);
            rest = &rest[message.len()..];
        }
        for message in packets {
            if message[4..6] == msg::HEARTBEAT_REP.to_be_bytes() {
                self.heartbeat_at = Some(Instant::now());
            }
            let packet = self.link.ctrl(message, Instant::now()).map_err(too_long)?;
            self.sock.send(&packet)?;
        }
        Ok(messages.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    const MAGIC: [u8; 4] = [0x24, 0x4F, 0x24, 0x4F];
    const COOKIE: [u8; 4] = [0xAA, 0xBB, 0xCC, 0xDD];

    fn frame(kind: u16, data: &[u8]) -> Vec<u8> {
        let mut out = (0xC000 | (8 + data.len()) as u16).to_be_bytes().to_vec();
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(data);
        out
    }

    fn ctrl_msg(msg_type: u16, payload: &[u8]) -> Vec<u8> {
        let mut m = (payload.len() as u32).to_be_bytes().to_vec();
        m.extend_from_slice(&msg_type.to_be_bytes());
        m.extend_from_slice(&[0, 0]);
        m.extend_from_slice(payload);
        m
    }

    /// What the fake console saw, in order.
    #[derive(Debug, PartialEq)]
    enum Saw {
        Init,
        Cookie(Vec<u8>),
        Session { acked: u16, request: Vec<u8> },
        Ack(u16),
        Ctrl(Vec<u8>),
    }

    /// A console on loopback that answers the way a client expects one to. It ignores the
    /// first `deaf_to` datagrams, to make the client resend.
    fn console(deaf_to: usize) -> (RudpChannel, mpsc::Receiver<Saw>, UdpSocket) {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.connect(server.local_addr().unwrap()).unwrap();
        server.connect(client.local_addr().unwrap()).unwrap();
        server.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let (tx, rx) = mpsc::channel();
        let sock = server.try_clone().unwrap();
        thread::spawn(move || {
            let mut buf = [0u8; 2048];
            let mut ignored = 0;
            let mut counter = 0x4000u16;
            while let Ok(n) = sock.recv(&mut buf) {
                if ignored < deaf_to {
                    ignored += 1;
                    continue;
                }
                let frames = rudp::frames(&buf[..n]);
                let Some(first) = frames.first() else { continue };
                let mine = counter.to_be_bytes();
                counter += 1;
                let (saw, reply) = match first.kind {
                    rudp::kind::INIT_REQUEST => (Saw::Init, Some(frame(rudp::kind::INIT_RESPONSE, &[&[mine[0], mine[1], 0, 0, 0, 0, 0, 0][..], &COOKIE].concat()))),
                    rudp::kind::COOKIE_REQUEST => (Saw::Cookie(first.data[14..].to_vec()), Some(frame(rudp::kind::COOKIE_RESPONSE, &mine))),
                    rudp::kind::SESSION_MESSAGE => {
                        let request = frames[1].data[2..].to_vec();
                        let response = [&mine[..], b"HTTP/1.1 200 OK\r\n\r\n"].concat();
                        (Saw::Session { acked: first.acked_counter().unwrap(), request }, Some(frame(rudp::kind::CTRL_MESSAGE, &response)))
                    }
                    rudp::kind::ACK => (Saw::Ack(first.acked_counter().unwrap()), Some(frame(rudp::kind::FINISH, &mine))),
                    rudp::kind::CTRL_MESSAGE => {
                        // Acknowledge it (the ack names the client's counter + 1).
                        let acked = first.next_counter().unwrap().to_be_bytes();
                        (Saw::Ctrl(first.data[2..].to_vec()), Some(frame(rudp::kind::ACK, &[mine[0], mine[1], acked[0], acked[1], 0, 0x92])))
                    }
                    _ => continue,
                };
                if tx.send(saw).is_err() {
                    break;
                }
                if let Some(reply) = reply {
                    let _ = sock.send(&reply);
                }
            }
        });
        (RudpChannel::new(client, 1, 0), rx, server)
    }

    #[test]
    fn a_request_runs_handshake_session_message_and_goodbye() {
        let (mut channel, saw, _server) = console(0);
        channel.handshake().unwrap();
        let response = channel.request(b"GET /sie/ps5/rp/sess/init HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(response, b"HTTP/1.1 200 OK\r\n\r\n");
        channel.finish();
        let seen: Vec<Saw> = saw.try_iter().collect();
        assert_eq!(
            seen,
            [
                Saw::Init,
                Saw::Cookie(COOKIE.to_vec()),
                // The console's cookie response had counter 0x4001; its response 0x4002.
                Saw::Session { acked: 0x4002, request: b"GET /sie/ps5/rp/sess/init HTTP/1.1\r\n\r\n".to_vec() },
                Saw::Ack(0x4003),
            ]
        );
    }

    #[test]
    fn a_lost_handshake_packet_is_sent_again() {
        let (mut channel, saw, _server) = console(1);
        let started = Instant::now();
        channel.handshake().unwrap();
        assert!(started.elapsed() >= rudp::EXPECT_TIMEOUT, "waited the reference timeout before resending");
        assert_eq!(saw.try_iter().collect::<Vec<_>>(), [Saw::Init, Saw::Cookie(COOKIE.to_vec())]);
    }

    #[test]
    fn a_silent_console_is_an_error_after_three_tries() {
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.connect(silent.local_addr().unwrap()).unwrap();
        let mut channel = RudpChannel::new(client, 1, 0);
        let error = channel.handshake().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        silent.set_nonblocking(true).unwrap();
        let mut buf = [0u8; 64];
        let sent = std::iter::from_fn(|| silent.recv(&mut buf).ok()).count();
        assert_eq!(sent, rudp::EXPECT_TRIES);
    }

    #[test]
    fn control_messages_go_out_one_per_packet_and_are_resent_until_acknowledged() {
        let (mut channel, saw, _server) = console(1);
        let (a, b) = (ctrl_msg(0x01fe, &[]), ctrl_msg(0x0030, &[0, 0]));
        // The first packet is lost. Reading keeps the channel going: it is sent again.
        channel.write_all(&a).unwrap();
        channel.set_read_timeout(Some(Duration::from_millis(1500)));
        let mut buf = [0u8; 64];
        assert_eq!(channel.read(&mut buf).unwrap_err().kind(), io::ErrorKind::WouldBlock, "the console sent no control bytes");
        assert_eq!(saw.try_iter().collect::<Vec<_>>(), [Saw::Ctrl(a.clone())], "the lost one arrived on the resend");
        assert_eq!(channel.link.unacked(), 0);
        // Two messages in one write are two packets, each acknowledged.
        channel.write_all(&[&b[..], &a].concat()).unwrap();
        assert_eq!(channel.read(&mut buf).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(saw.try_iter().collect::<Vec<_>>(), [Saw::Ctrl(b), Saw::Ctrl(a)]);
        assert_eq!(channel.link.unacked(), 0);
        assert_eq!(channel.write(&[0, 0, 0, 9, 0, 1, 0, 0]).unwrap_err().kind(), io::ErrorKind::InvalidInput, "half a message");
    }

    #[test]
    fn control_bytes_from_the_console_are_read_and_acknowledged() {
        let (mut channel, saw, server) = console(0);
        let (a, b) = (ctrl_msg(0x0033, b"session"), ctrl_msg(0x00fe, &[]));
        server.send(&frame(rudp::kind::CTRL_MESSAGE, &[&[0x50, 0x00][..], &a].concat())).unwrap();
        server.send(&frame(rudp::kind::CTRL_MESSAGE, &[&[0x50, 0x01][..], &b].concat())).unwrap();
        channel.set_read_timeout(Some(Duration::from_secs(5)));
        let mut got = Vec::new();
        let mut buf = [0u8; 10];
        while got.len() < a.len() + b.len() {
            let n = channel.read(&mut buf).unwrap();
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got, [a, b].concat());
        // Each was acknowledged with the console's counter + 1.
        let acks: Vec<Saw> = (0..2).map(|_| saw.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        assert_eq!(acks, [Saw::Ack(0x5001), Saw::Ack(0x5002)]);

        // A hole-punch probe on the same socket is ignored; FINISH ends the stream.
        let mut probe = [0u8; 88];
        probe[0] = 0x06;
        server.send(&probe).unwrap();
        server.send(&frame(rudp::kind::FINISH, &[0x50, 0x02])).unwrap();
        assert_eq!(channel.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn heartbeat_replies_keep_going_once_the_first_was_written() {
        let (mut channel, saw, _server) = console(0);
        channel.heartbeat_every = Duration::from_millis(150);
        channel.set_read_timeout(Some(Duration::from_millis(400)));
        let mut buf = [0u8; 64];
        // Nothing unasked before the console's first heartbeat was answered.
        assert_eq!(channel.read(&mut buf).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(saw.try_iter().count(), 0);
        let reply = ctrl_msg(0x01fe, &[]);
        channel.write_all(&reply).unwrap();
        assert_eq!(channel.read(&mut buf).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        // The written reply and two unasked ones.
        for _ in 0..3 {
            assert_eq!(saw.recv_timeout(Duration::from_secs(5)).unwrap(), Saw::Ctrl(reply.clone()));
        }
    }

    #[test]
    fn switch_to_stream_is_kept_for_resending() {
        let (mut channel, saw, _server) = console(0);
        channel.switch_to_stream([7; 16]).unwrap();
        let seen = saw.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(seen, Saw::Ctrl([&[0x00, 0x00, 0x00, 0x10, 0x00, 0x0D, 0x00, 0x00][..], &[7; 16]].concat()));
    }
}
