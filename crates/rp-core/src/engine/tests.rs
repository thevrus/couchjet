use std::sync::{Mutex, mpsc};
use std::io::Read;
use super::*;

/// A `Fail` as text, so the table below can compare it.
fn shown(r: Result<(), Fail>) -> String {
    match r {
        Ok(()) => "Ok".into(),
        Err(Fail::Rejected(s)) => format!("Rejected({s})"),
        Err(Fail::NoVideo) => "NoVideo".into(),
        Err(Fail::Stopped) => "Stopped".into(),
        Err(Fail::StepDown) => "StepDown".into(),
        Err(Fail::NewPicture) => "NewPicture".into(),
        Err(Fail::Passcode) => "Passcode".into(),
        Err(Fail::Fatal(s)) => format!("fatal({s})"),
        Err(Fail::Err(SessionError::ConnectionLost)) => "ConnectionLost".into(),
        Err(Fail::Err(SessionError::Other(s))) => format!("other({s})"),
        Err(Fail::Err(e)) => format!("Err({e})"),
    }
}

/// Every way a stream ends, connected and not: the `Fail` each exit of the loop gave before
/// `End` existed (strings as that code built them), and whether the teardown sends a
/// DISCONNECT (`connected && !ended_by_console && !sock_failed`).
#[test]
fn every_end_maps_to_the_fail_and_disconnect_it_had_before() {
    let state = rp_proto::takion::TakionState::InitSent { tries: 2, deadline_us: 7 };
    let bad = TakionError::Disconnected;
    let rows: Vec<(End, bool, &str, bool)> = vec![
        (End::Stopped { connected: true }, true, "Ok", true),
        (End::Stopped { connected: false }, false, "Stopped", false),
        (End::NewPicture, true, "NewPicture", true),
        (End::NewPicture, false, "NewPicture", false),
        (End::StepDown, true, "StepDown", true),
        (End::NoVideo, true, "NoVideo", true),
        (End::HandshakeTimeout(state), false, "Rejected(stream handshake timed out (takion InitSent { tries: 2, deadline_us: 7 }))", false),
        (End::CtrlEnded { connected: true }, true, "ConnectionLost", true),
        (End::CtrlEnded { connected: false }, false, "other(ctrl ended during the stream handshake)", false),
        (End::LinkSilent { quiet_us: 3_000_001 }, true, "ConnectionLost", true),
        (End::TakionClosed { err: bad, connected: true }, true, "ConnectionLost", true),
        (End::TakionClosed { err: bad, connected: false }, false, "Rejected(takion disconnected: disconnected)", false),
        (End::ConsoleClosed { reason: "bye".into(), connected: true }, true, "other(the console ended the stream: bye)", false),
        (End::ConsoleClosed { reason: "bye".into(), connected: false }, false, "Rejected(console disconnected: bye)", false),
        (End::Handshake(StreamError::BadSignature), false, "Rejected(stream: BadSignature)", false),
        (End::Handshake(StreamError::Decode), true, "Rejected(stream: Decode)", true),
        (End::BigBuild(StreamError::LaunchSpecTooLong), false, "fatal(stream: LaunchSpecTooLong)", false),
        (End::Send { what: "send BIG", err: bad }, false, "other(send BIG: disconnected)", false),
        (End::Send { what: "takion send", err: TakionError::InvalidMac }, true, "other(takion send: MAC mismatch)", true),
        (End::Send { what: "takion send", err: bad }, false, "other(takion send: disconnected)", false),
        (End::RecvFailed { msg: "refused".into(), connected: true }, true, "ConnectionLost", false),
        (End::RecvFailed { msg: "refused".into(), connected: false }, false, "other(udp receive: refused)", false),
        (End::Shell("bad timeout".into()), true, "other(bad timeout)", true),
        (End::Shell("bad timeout".into()), false, "other(bad timeout)", false),
        (End::Setup("takion: invalid data".into()), false, "fatal(takion: invalid data)", false),
    ];
    for (end, connected, fail, disconnect) in rows {
        let row = format!("{end:?} connected={connected}");
        assert_eq!(end.owes_disconnect(connected), disconnect, "{row}");
        assert_eq!(shown(end.into_result()), fail, "{row}");
    }
}

/// What `fatal` marks hangs on the target alone, not on the nonce or tag. The target can come
/// from the console's version answer, but only as a known target, so a retry meets the same result.
#[test]
fn fatal_encoding_and_takion_failures_hang_on_the_target_alone() {
    for nonce in [[0u8; 16], [0x5a; 16], [0xff; 16]] {
        assert!(session::init_rpcrypt(Target::Ps4Unknown, &nonce, &[1; 16]).is_err());
        assert!(session::init_rpcrypt(Target::Ps5_1, &nonce, &[1; 16]).is_ok());
    }
    assert!(session::init_request(Target::Ps5Unknown, "10.0.0.2", &[0; 16]).is_err());
    for t in [Target::Ps4_8, Target::Ps4_9, Target::Ps4_10, Target::Ps5_1] {
        assert!(session::init_request(t, "10.0.0.2", &[0; 16]).is_ok(), "{t:?}");
        for tag in [1, 0xdead_beef] {
            assert!(Takion::<GkCrypt>::new(TakionConfig::new(tag, stream::takion_version(t) as u8)).is_ok(), "{t:?}");
        }
    }
}

#[test]
fn untracked_sends_add_up_across_streams() {
    let mut m = Meter::default();
    m.stream_started();
    m.stream_untracked(2);
    m.stream_untracked(3);
    m.stream_started();
    m.stream_untracked(4);
    assert_eq!(m.send_overflows, 7);
}

/// Stats and report intervals run on the session clock, so they stay right across a
/// reconnect and for the final report, which `run` takes after the last stream ended.
#[test]
fn meter_intervals_span_streams_on_the_session_clock() {
    let p = PipeStats { sink: SinkStats::default(), dropped_pool: 0, dropped_gated: 0, first_presented_ms: None, first_decoded_ms: None };
    let a = AudioStats::default();
    let mut m = Meter::default();
    // First stream: the first report has no start yet, so it says 1 s.
    m.stream_started();
    assert_eq!(m.report(&p, 2_000_000, false, a).interval, Duration::from_secs(1));
    assert_eq!(m.report(&p, 3_000_000, false, a).interval, Duration::from_secs(1));
    m.frame(0, 0);
    assert_eq!(m.stats(&p, 3_000_000).fps_net, 2.0, "no sample yet: a 0.5 s window");
    // The link drops; the second stream comes up 4.5 s later.
    m.stream_started();
    for _ in 0..9 {
        m.frame(0, 0);
    }
    assert_eq!(m.stats(&p, 7_500_000).fps_net, 2.0, "9 frames over the 4.5 s since the last sample");
    assert_eq!(m.report(&p, 7_500_000, false, a).interval, Duration::from_millis(4_500));
    // The final report, after the stream.
    assert_eq!(m.report(&p, 7_750_250, true, a).interval, Duration::from_micros(250_250));
}

#[test]
fn send_errors_keep_the_count_and_the_latest_errno() {
    let e = SendErrors::default();
    assert_eq!((e.count.load(Ordering::Relaxed), e.last_errno()), (0, None));
    e.record(&io::Error::from_raw_os_error(55));
    e.record(&io::Error::from_raw_os_error(51));
    assert_eq!((e.count.load(Ordering::Relaxed), e.last_errno()), (2, Some(51)));
    // Not an OS error: counted, errno unknown.
    e.record(&io::Error::other("x"));
    assert_eq!((e.count.load(Ordering::Relaxed), e.last_errno()), (3, None));
}

/// One audio or haptics packet: a single 120-byte unit, no FEC.
fn pkt(frame_index: u16, haptics: bool, amp: i16) -> (AvHeader, Vec<u8>) {
    let h = AvHeader {
        frame_index,
        units_in_frame_total: 1,
        units_in_frame_fec: (120 << 8) | 1,
        codec: rp_proto::av::AUDIO_CODEC,
        is_haptics: haptics,
        ..Default::default()
    };
    let d = (0..30).flat_map(|_| [amp.to_le_bytes(), amp.to_le_bytes()].concat()).collect();
    (h, d)
}

#[test]
fn audio_and_haptics_indexes_do_not_interfere() {
    let mut a = AvAudio::new(HapticsOut::off());
    let mut stats = PacketStats::new();
    let mut sink = rp_audio::NullAudioSink::new();
    let mut rumbles = vec![];
    // Audio far ahead of haptics, then haptics far ahead of audio: both streams get through.
    for i in 0..6u16 {
        let (h, d) = pkt(5000 + i, false, 0);
        rumbles.extend(a.push(i as u64 * 10_000, &h, &d, &mut stats, &mut sink));
        let (h, d) = pkt(10 + i, true, 8000);
        rumbles.extend(a.push(i as u64 * 10_000 + 5_000, &h, &d, &mut stats, &mut sink));
    }
    for i in 6..9u16 {
        let (h, d) = pkt(300 + i, true, 8000);
        rumbles.extend(a.push(i as u64 * 10_000, &h, &d, &mut stats, &mut sink));
        let (h, d) = pkt(5000 + i, false, 0);
        rumbles.extend(a.push(i as u64 * 10_000 + 5_000, &h, &d, &mut stats, &mut sink));
    }
    // Unconfigured, the null sink counts pushes as push_dropped: that still proves delivery.
    let st = sink.stats();
    assert_eq!(st.frames_in + st.push_dropped, 9, "every audio frame reached the sink");
    assert_eq!(rumbles.len(), 3, "9 haptics frames make 3 rumbles: {rumbles:?}");
    assert!(rumbles.iter().all(|r| r.left == 62 && r.right == 62), "{rumbles:?}");
}

// Ctrl login against a fake console on a local TCP socket.

use rp_proto::ctrl::msg;
use std::net::TcpListener;

struct ChanSink(Mutex<mpsc::Sender<SessionEvent>>);

impl crate::EventSink for ChanSink {
    fn on_event(&self, e: SessionEvent) {
        let _ = self.0.lock().unwrap().send(e);
    }
}

fn test_inner() -> (Arc<Inner>, Receiver<SessionEvent>) {
    let (tx, rx) = mpsc::channel();
    let q = crate::events::spawn(Arc::new(ChanSink(Mutex::new(tx))), None);
    let (cmd_tx, _) = mpsc::channel();
    let (mic, _) = crate::mic::MicState::new(false);
    let audio = rp_audio::NullAudioSink::new();
    (Arc::new(Inner::new(q, cmd_tx, mic, audio.control())), rx)
}

fn login_crypt() -> RpCrypt {
    RpCrypt::init_auth(Target::Ps5_1, &[3; 16], &[5; 16]).unwrap()
}

/// The console's end: its own counters, frames from `ctrl::encode_message`.
struct FakeConsole {
    s: TcpStream,
    rp: RpCrypt,
    tx_ctr: u64,
    rx_ctr: u64,
    buf: Vec<u8>,
}

impl FakeConsole {
    fn send(&mut self, t: u16, p: &[u8]) {
        let f = ctrl::encode_message(&self.rp, &mut self.tx_ctr, t, p);
        self.s.write_all(&f).unwrap();
    }

    fn recv(&mut self) -> (u16, Vec<u8>) {
        let mut chunk = [0u8; 1024];
        loop {
            if self.buf.len() >= 8 {
                let size = u32::from_be_bytes(self.buf[..4].try_into().unwrap()) as usize;
                if self.buf.len() >= 8 + size {
                    let t = u16::from_be_bytes([self.buf[4], self.buf[5]]);
                    let mut p = self.buf[8..8 + size].to_vec();
                    self.buf.drain(..8 + size);
                    if size > 0 {
                        self.rp.decrypt(self.rx_ctr, &mut p);
                        self.rx_ctr += 1;
                    }
                    return (t, p);
                }
            }
            let n = self.s.read(&mut chunk).expect("client message within 5 s");
            assert!(n > 0, "client closed the ctrl connection");
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    fn recv_until(&mut self, t: u16) -> Vec<u8> {
        loop {
            let (mt, p) = self.recv();
            if mt == t {
                return p;
            }
        }
    }

    fn session_id(&mut self) {
        let mut sid = vec![0x4a];
        sid.extend_from_slice(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123");
        self.send(msg::SESSION_ID, &sid);
    }
}

type LoginResult = Result<(), String>;

/// Starts `ctrl_login` on its own thread against a fake console that has answered the ctrl
/// request with HTTP 200 and then asks for the passcode.
fn login_with_passcode_request(inner: &Arc<Inner>, limits: LoginLimits) -> (FakeConsole, JoinHandle<LoginResult>) {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = l.local_addr().unwrap();
    let i = inner.clone();
    let client = thread::spawn(move || {
        let cfg = CtrlConfig {
            target: Target::Ps5_1,
            host: "127.0.0.1".into(),
            regist_key: *b"12345678\0\0\0\0\0\0\0\0",
            did: session::make_did(&[9; 16]),
            codec: ProtoCodec::H265,
            enable_dualsense: true,
            enable_keyboard: false,
        };
        let mut ctrl = Ctrl::new(cfg, login_crypt());
        ctrl.connect_request().unwrap();
        let mut tcp = TcpStream::connect(addr).unwrap();
        match ctrl_login(&mut ctrl, &mut tcp, &i, false, limits) {
            Ok(true) if ctrl.session_id().is_some() => Ok(()),
            Ok(_) if ctrl.session_id().is_some() => Err("passcode asked but not reported".into()),
            Ok(_) => Err("no session id".into()),
            Err(Fail::Stopped) => Err("stopped".into()),
            Err(Fail::Passcode) => Err("passcode on restart".into()),
            Err(Fail::Err(e)) => Err(e.to_string()),
            Err(_) => Err("other failure".into()),
        }
    });
    let (s, _) = l.accept().unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    // The PS5 request consumed local counters 0..=4.
    let mut c = FakeConsole { s, rp: login_crypt(), tx_ctr: 0, rx_ctr: 5, buf: Vec::new() };
    c.s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").unwrap();
    c.send(msg::LOGIN_PIN_REQ, &[]);
    (c, client)
}

fn next_passcode_event(rx: &Receiver<SessionEvent>) -> bool {
    loop {
        match rx.recv_timeout(Duration::from_secs(3)).expect("an event") {
            SessionEvent::PasscodeNeeded { wrong } => return wrong,
            SessionEvent::Ended { .. } => panic!("ended"),
            _ => {}
        }
    }
}

const LONG: LoginLimits = LoginLimits { session_id: Duration::from_millis(300), passcode: Duration::from_secs(10), ask_passcode: true };

#[test]
fn passcode_request_then_submit_starts_the_session() {
    let (inner, rx) = test_inner();
    let (mut console, client) = login_with_passcode_request(&inner, LONG);
    assert!(!next_passcode_event(&rx), "first request is not 'wrong'");
    // Longer than the session-id limit: that timeout must not run while the person types.
    thread::sleep(Duration::from_millis(600));
    console.send(msg::HEARTBEAT_REQ, &[]);
    console.recv_until(msg::HEARTBEAT_REP);
    assert!(inner.passcode.submit("12x4").is_err());
    inner.passcode.submit("0429").unwrap();
    assert_eq!(console.recv_until(msg::LOGIN_PIN_REP), b"0429");
    console.send(msg::LOGIN, &[0]);
    console.session_id();
    assert_eq!(client.join().unwrap(), Ok(()));
    assert!(inner.passcode.submit("0429").is_err(), "nothing pending after login");
}

#[test]
fn wrong_passcode_asks_again_once() {
    let (inner, rx) = test_inner();
    let (mut console, client) = login_with_passcode_request(&inner, LONG);
    assert!(!next_passcode_event(&rx));
    inner.passcode.submit("1111").unwrap();
    assert_eq!(console.recv_until(msg::LOGIN_PIN_REP), b"1111");
    // The console re-asks on LOGIN = 1; a console may also repeat the request. One prompt only.
    console.send(msg::LOGIN, &[1]);
    console.send(msg::LOGIN_PIN_REQ, &[]);
    assert!(next_passcode_event(&rx), "second request says the last one was wrong");
    inner.passcode.submit("2222").unwrap();
    assert_eq!(console.recv_until(msg::LOGIN_PIN_REP), b"2222");
    console.send(msg::LOGIN, &[0]);
    console.session_id();
    assert_eq!(client.join().unwrap(), Ok(()));
    let extra: Vec<_> = rx.try_iter().filter(|e| matches!(e, SessionEvent::PasscodeNeeded { .. })).collect();
    assert!(extra.is_empty(), "{extra:?}");
}

#[test]
fn stop_cancels_the_passcode_wait() {
    let (inner, rx) = test_inner();
    let (_console, client) = login_with_passcode_request(&inner, LONG);
    next_passcode_event(&rx);
    let t = Instant::now();
    inner.stop.store(true, Ordering::SeqCst);
    assert_eq!(client.join().unwrap(), Err("stopped".into()));
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert!(inner.passcode.submit("1234").is_err());
}

#[test]
fn passcode_request_on_a_reconnect_ends_at_once() {
    let (inner, rx) = test_inner();
    let limits = LoginLimits { ask_passcode: false, ..LONG };
    let (_console, client) = login_with_passcode_request(&inner, limits);
    let t = Instant::now();
    assert_eq!(client.join().unwrap(), Err("passcode on restart".into()));
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    assert!(rx.try_iter().all(|e| !matches!(e, SessionEvent::PasscodeNeeded { .. })), "no prompt");
    assert!(inner.passcode.submit("1234").is_err());
}

#[test]
fn passcode_wait_expires_with_a_plain_error() {
    let (inner, rx) = test_inner();
    let limits = LoginLimits { session_id: Duration::from_millis(100), passcode: Duration::from_millis(500), ask_passcode: true };
    let (_console, client) = login_with_passcode_request(&inner, limits);
    next_passcode_event(&rx);
    let t = Instant::now();
    let e = client.join().unwrap().unwrap_err();
    assert!(t.elapsed() >= Duration::from_millis(350), "{:?}", t.elapsed());
    assert!(e.contains("passcode") && !e.contains("PIN"), "{e}");
    assert!(inner.passcode.submit("1234").is_err(), "nothing pending after the wait ended");
}
