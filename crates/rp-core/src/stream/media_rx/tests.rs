//! MediaRx through its interface: decrypted AV in, `StreamIo` calls and asks out.

use super::*;
use crate::stream::io::InputTx;
use rp_proto::feedback::Rumble;
use rp_proto::mic::MicPacket;

/// MediaRx calls none of these: they are Stream's.
macro_rules! not_media {
    () => {
        fn sample(&mut self, _: &NetSample) {
            unreachable!("Stream takes the samples");
        }
        fn connected(&mut self, _: u64, _: InputTx) {
            unreachable!("Stream announces the connect");
        }
        fn closing(&mut self) {
            unreachable!("Stream runs the teardown");
        }
        fn mic(&mut self, _: &mut Vec<MicPacket>) -> bool {
            unreachable!("Stream polls the mic");
        }
    };
}

/// What a [`StreamIo`] call carried, owned so a test can compare it.
#[derive(Debug, Clone, PartialEq)]
enum Call {
    Frame { index: u16, idr: Option<bool>, data: Vec<u8>, first_unit_us: u64 },
    Audio(u16),
    Haptics,
    Video(Codec, Vec<u8>),
    AudioHeader([u8; 14]),
    Event(SessionEvent),
}

/// Records every call. `actuators`: what `haptics` answers (the pad took the frame).
#[derive(Default)]
struct ScriptIo {
    calls: Vec<Call>,
    actuators: bool,
}

impl ScriptIo {
    fn take(&mut self) -> Vec<Call> {
        std::mem::take(&mut self.calls)
    }

    fn rumbles(&self) -> Vec<Rumble> {
        self.calls.iter().filter_map(|c| if let Call::Event(SessionEvent::Rumble(r)) = c { Some(*r) } else { None }).collect()
    }

    fn count(&self, f: impl Fn(&Call) -> bool) -> usize {
        self.calls.iter().filter(|c| f(c)).count()
    }
}

impl StreamIo for ScriptIo {
    fn transmit(&mut self, _: &[u8]) {}
    fn frame(&mut self, f: &rp_proto::frame::Frame<'_>) {
        self.calls.push(Call::Frame { index: f.frame_index, idr: f.is_idr, data: f.data.to_vec(), first_unit_us: f.first_unit_us });
    }
    fn audio(&mut self, frame_index: u16, _opus: &[u8]) {
        self.calls.push(Call::Audio(frame_index));
    }
    fn haptics(&mut self, _pcm: &[u8]) -> bool {
        if self.actuators {
            self.calls.push(Call::Haptics);
        }
        self.actuators
    }
    fn configure(&mut self, c: Configure<'_>) {
        self.calls.push(match c {
            Configure::Video { codec, header } => Call::Video(codec, header.to_vec()),
            Configure::Audio { header } => Call::AudioHeader(*header),
        });
    }
    fn event(&mut self, ev: SessionEvent) {
        self.calls.push(Call::Event(ev));
    }
    not_media!();
}

const DEADLINE_US: u64 = 33_000;
/// H.264 access units: an IDR slice (NAL type 5) and a P slice (type 1).
const IDR: [u8; 6] = [0, 0, 0, 1, 0x65, 0xaa];
const P: [u8; 6] = [0, 0, 0, 1, 0x41, 0xbb];

fn media() -> MediaRx {
    MediaRx::new(MediaConfig { codec: Codec::H264, fps: 60, deadline_us: DEADLINE_US, start_us: 0, verbose: false, drop_frame_every: None, idr_wait_on_loss: false })
}

fn media_dropping(n: u32) -> MediaRx {
    MediaRx::new(MediaConfig { codec: Codec::H264, fps: 60, deadline_us: DEADLINE_US, start_us: 0, verbose: false, drop_frame_every: Some(n), idr_wait_on_loss: false })
}

fn info() -> StreamInfo {
    StreamInfo {
        video_profiles: vec![
            VideoProfile { width: 1280, height: 720, header: vec![1, 2, 3] },
            VideoProfile { width: 1920, height: 1080, header: vec![4, 5] },
        ],
        audio_header: [9; 14],
    }
}

/// Unit `unit` of a video frame of `units` source units, no FEC: padding 0, then `payload`.
fn video(frame_index: u16, profile: u8, unit: u16, units: u16, payload: &[u8]) -> (AvHeader, Vec<u8>) {
    let h = AvHeader {
        is_video: true,
        frame_index,
        unit_index: unit,
        units_in_frame_total: units,
        adaptive_stream_index: profile,
        ..Default::default()
    };
    (h, [&[0, 0], payload].concat())
}

/// A whole one-unit frame.
fn frame(frame_index: u16, profile: u8, payload: &[u8]) -> (AvHeader, Vec<u8>) {
    video(frame_index, profile, 0, 1, payload)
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

fn feed(m: &mut MediaRx, now_us: u64, p: &(AvHeader, Vec<u8>), io: &mut ScriptIo) {
    m.av(now_us, &p.0, &p.1, io);
}

fn asks(m: &mut MediaRx) -> Vec<Ask> {
    m.asks().collect()
}

#[test]
fn streaminfo_configures_profile_0_then_audio_and_video_waits_for_it() {
    let (mut m, mut io) = (media(), ScriptIo::default());
    feed(&mut m, 500, &frame(1, 0, &IDR), &mut io);
    assert_eq!(io.take(), vec![], "no STREAMINFO yet: the unit is dropped");
    assert_eq!(m.first_video(), None);

    m.configure(&info(), &mut io);
    assert_eq!(io.take(), vec![Call::Video(Codec::H264, vec![1, 2, 3]), Call::AudioHeader([9; 14])]);

    feed(&mut m, 1_000, &frame(1, 0, &IDR), &mut io);
    assert_eq!(io.take(), vec![Call::Frame { index: 1, idr: Some(true), data: IDR.to_vec(), first_unit_us: 1_000 }]);
    assert_eq!(m.first_video(), Some((1280, 720)));
    assert_eq!(asks(&mut m), vec![]);
}

#[test]
fn a_profile_switch_sends_its_header_before_its_frame_and_only_once() {
    let (mut m, mut io) = (media(), ScriptIo::default());
    m.configure(&info(), &mut io);
    io.take();
    feed(&mut m, 1_000, &frame(1, 0, &IDR), &mut io);
    feed(&mut m, 2_000, &frame(2, 1, &P), &mut io);
    feed(&mut m, 3_000, &frame(3, 1, &P), &mut io);
    let kinds: Vec<_> = io
        .take()
        .into_iter()
        .map(|c| match c {
            Call::Frame { index, .. } => format!("frame {index}"),
            Call::Video(_, h) => format!("header {h:?}"),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(kinds, ["frame 1", "header [4, 5]", "frame 2", "frame 3"]);
    assert_eq!(m.first_video(), Some((1280, 720)), "the first frame's profile");
}

#[test]
fn a_gap_asks_for_a_corrupt_report_then_an_idr_and_skips_until_one_comes() {
    let (mut m, mut io) = (media(), ScriptIo::default());
    m.configure(&info(), &mut io);
    io.take();
    feed(&mut m, 1_000, &frame(1, 0, &IDR), &mut io);
    feed(&mut m, 2_000, &frame(4, 0, &P), &mut io);
    assert_eq!(asks(&mut m), vec![Ask::Corrupt { from: 2, to: 3 }, Ask::Idr]);
    feed(&mut m, 3_000, &frame(5, 0, &IDR), &mut io);
    assert_eq!(asks(&mut m), vec![Ask::Corrupt { from: 4, to: 4 }], "the skipped P frame, once the next one starts");
    let frames: Vec<_> = io.take().into_iter().filter_map(|c| if let Call::Frame { index, .. } = c { Some(index) } else { None }).collect();
    assert_eq!(frames, [1, 5], "the P frame after the gap is not decodable");
    let s = m.sample(4_000, false, LinkFacts::default());
    assert_eq!((s.net.frames, s.net.corrupt, s.asm_skipped), (2, 2, 1));
}

#[test]
fn an_incomplete_frame_is_reported_at_its_deadline() {
    let (mut m, mut io) = (media(), ScriptIo::default());
    m.configure(&info(), &mut io);
    feed(&mut m, 1_000, &frame(1, 0, &IDR), &mut io);
    assert_eq!(m.next_deadline(), None);
    feed(&mut m, 2_000, &video(2, 0, 0, 2, &P), &mut io);
    assert_eq!(m.next_deadline(), Some(2_000 + DEADLINE_US));
    m.poll(2_000 + DEADLINE_US - 1, false, &mut io);
    assert_eq!(asks(&mut m), vec![]);
    m.poll(2_000 + DEADLINE_US, false, &mut io);
    assert_eq!(asks(&mut m), vec![Ask::Corrupt { from: 2, to: 2 }, Ask::Idr]);
}

#[test]
fn one_idr_ask_at_connect_then_at_most_one_per_250_ms_while_needed() {
    let (mut m, mut io) = (media(), ScriptIo::default());
    m.poll(0, true, &mut io);
    assert_eq!(asks(&mut m), vec![], "not connected: no pacing");
    m.connected(1_000);
    assert_eq!(asks(&mut m), vec![Ask::Idr]);
    m.poll(1_000 + 249_999, true, &mut io);
    assert_eq!(asks(&mut m), vec![]);
    m.poll(1_000 + 250_000, true, &mut io);
    assert_eq!(asks(&mut m), vec![Ask::Idr]);
    m.poll(1_000 + 600_000, false, &mut io);
    assert_eq!(asks(&mut m), vec![], "not needed");
    m.poll(1_000 + 600_001, true, &mut io);
    assert_eq!(asks(&mut m), vec![Ask::Idr]);
    assert_eq!(io.take(), vec![]);
}

/// Moved from the engine tests with `AvAudio`.
#[test]
fn audio_and_haptics_indexes_do_not_interfere() {
    let (mut m, mut io) = (media(), ScriptIo::default());
    // Audio far ahead of haptics, then haptics far ahead of audio: both streams get through.
    for i in 0..6u16 {
        feed(&mut m, i as u64 * 10_000, &pkt(5000 + i, false, 0), &mut io);
        feed(&mut m, i as u64 * 10_000 + 5_000, &pkt(10 + i, true, 8000), &mut io);
    }
    for i in 6..9u16 {
        feed(&mut m, i as u64 * 10_000, &pkt(300 + i, true, 8000), &mut io);
        feed(&mut m, i as u64 * 10_000 + 5_000, &pkt(5000 + i, false, 0), &mut io);
    }
    let audio: Vec<_> = io.calls.iter().filter_map(|c| if let Call::Audio(i) = c { Some(*i) } else { None }).collect();
    assert_eq!(audio, (5000..5009).collect::<Vec<_>>(), "every audio frame reached the sink");
    let rumbles = io.rumbles();
    assert_eq!(rumbles.len(), 3, "9 haptics frames make 3 rumbles: {rumbles:?}");
    assert!(rumbles.iter().all(|r| r.left == 62 && r.right == 62), "{rumbles:?}");
}

#[test]
fn haptics_the_pad_takes_never_become_rumble() {
    let (mut m, mut io) = (media(), ScriptIo { actuators: true, ..Default::default() });
    for i in 0..9u16 {
        feed(&mut m, i as u64 * 10_000, &pkt(10 + i, true, 8000), &mut io);
    }
    assert_eq!(io.count(|c| *c == Call::Haptics), 9);
    assert_eq!(io.rumbles(), vec![]);
}

/// A rumble ends on the next packet of any kind once haptics frames stop, video included.
#[test]
fn a_video_unit_ends_a_rumble_after_haptics_stop() {
    let (mut m, mut io) = (media(), ScriptIo::default());
    for i in 0..3u16 {
        feed(&mut m, i as u64 * 10_000, &pkt(10 + i, true, 8000), &mut io);
    }
    assert_eq!(io.rumbles().len(), 1);
    feed(&mut m, 20_000 + rp_proto::feedback::HAPTIC_IDLE_US, &frame(1, 0, &IDR), &mut io);
    assert_eq!(io.rumbles(), vec![io.rumbles()[0], Rumble { left: 0, right: 0 }]);
}

#[test]
fn the_sample_counts_bytes_frames_and_assembly_latency() {
    let (mut m, mut io) = (media(), ScriptIo::default());
    m.configure(&info(), &mut io);
    let (a, b) = (video(1, 0, 0, 2, &IDR[..3]), video(1, 0, 1, 2, &IDR[3..]));
    feed(&mut m, 1_000, &a, &mut io);
    feed(&mut m, 1_400, &b, &mut io);
    feed(&mut m, 2_000, &pkt(1, false, 0), &mut io);
    m.out.net.packets(2, 98);
    // Since PR 5 the link counts IDR requests and untracked sends; the sample carries them.
    let link = LinkFacts { rtt_us: None, idr_requests: 1, untracked: 7 };
    let s = m.sample(500_000, false, link);
    assert_eq!(s.net.frames, 1);
    assert_eq!(s.net.latency_sum_us, 400, "first unit to complete");
    assert_eq!(s.net.av_bytes, (a.1.len() + b.1.len() + 120) as u64);
    assert_eq!((s.net.lost, s.net.received, s.idr_requests, s.untracked), (2, 98, 1, 7));
    assert!(!s.stream_end);
    let s = m.sample(600_000, true, link);
    assert_eq!((s.net.frames, s.net.av_bytes, s.idr_requests), (0, 0, 1), "counters since the last sample; requests so far");
}

fn delivered(io: &mut ScriptIo) -> Vec<u16> {
    io.take().into_iter().filter_map(|c| if let Call::Frame { index, .. } = c { Some(index) } else { None }).collect()
}

#[test]
fn drop_every_3_drops_the_3rd_and_6th_non_idr_frame_with_one_corrupt_ask_each() {
    let (mut m, mut io) = (media_dropping(3), ScriptIo::default());
    m.configure(&info(), &mut io);
    io.take();
    feed(&mut m, 1_000, &frame(1, 0, &IDR), &mut io);
    let mut asked = vec![];
    for i in 2..=8u16 {
        feed(&mut m, i as u64 * 1_000, &frame(i, 0, &P), &mut io);
        asked.push(asks(&mut m));
    }
    // P frames are 2..=8: the 3rd is frame 4, the 6th is frame 7.
    assert_eq!(delivered(&mut io), [1, 2, 3, 5, 6, 8]);
    for (i, a) in asked.iter().enumerate() {
        let idx = i as u16 + 2;
        let want = if idx == 4 || idx == 7 { vec![Ask::Corrupt { from: idx, to: idx }] } else { vec![] };
        assert_eq!(*a, want, "asks after frame {idx}");
    }
    let s = m.sample(10_000, false, LinkFacts::default());
    assert_eq!((s.net.frames, s.net.corrupt), (6, 2));
}

#[test]
fn drop_every_never_drops_an_idr_and_an_idr_does_not_advance_the_count() {
    let (mut m, mut io) = (media_dropping(2), ScriptIo::default());
    m.configure(&info(), &mut io);
    io.take();
    // IDR, P(1st), IDR, IDR, P(2nd: dropped), IDR, P(3rd), P(4th: dropped).
    let script = [(1, &IDR), (2, &P), (3, &IDR), (4, &IDR), (5, &P), (6, &IDR), (7, &P), (8, &P)];
    for (i, p) in script {
        feed(&mut m, i as u64 * 1_000, &frame(i, 0, p), &mut io);
    }
    assert_eq!(delivered(&mut io), [1, 2, 3, 4, 6, 7]);
    assert_eq!(asks(&mut m), vec![Ask::Corrupt { from: 5, to: 5 }, Ask::Corrupt { from: 8, to: 8 }]);
}

#[test]
fn drop_every_none_and_zero_drop_nothing() {
    for mut m in [media(), media_dropping(0)] {
        let mut io = ScriptIo::default();
        m.configure(&info(), &mut io);
        io.take();
        feed(&mut m, 1_000, &frame(1, 0, &IDR), &mut io);
        for i in 2..=10u16 {
            feed(&mut m, i as u64 * 1_000, &frame(i, 0, &P), &mut io);
        }
        assert_eq!(delivered(&mut io), (1..=10).collect::<Vec<_>>());
        assert_eq!(asks(&mut m), vec![]);
    }
}

/// A [`StreamIo`] that counts and keeps nothing, so it allocates nothing itself.
#[derive(Default)]
struct CountIo {
    frames: u64,
    audio: u64,
    events: u64,
}

impl StreamIo for CountIo {
    fn transmit(&mut self, _: &[u8]) {}
    fn frame(&mut self, _: &rp_proto::frame::Frame<'_>) {
        self.frames += 1;
    }
    fn audio(&mut self, _: u16, _: &[u8]) {
        self.audio += 1;
    }
    fn configure(&mut self, _: Configure<'_>) {}
    fn event(&mut self, _: SessionEvent) {
        self.events += 1;
    }
    not_media!();
}

/// After warm-up, `av`, `poll` and draining `asks` allocate nothing: whole frames, a gap with
/// its corrupt report and IDR ask, an abandoned frame, audio, haptics and rumble.
#[test]
fn av_and_poll_allocate_nothing_after_warm_up() {
    let (mut m, mut io) = (media(), CountIo::default());
    m.configure(&info(), &mut io);
    m.connected(0);
    // Built up front: making test packets allocates.
    let mut script = vec![];
    let mut fi = 1u16;
    for round in 0..40u16 {
        script.push(frame(fi, 0, &IDR));
        script.push(frame(fi + 1, (round % 2) as u8, &P));
        // A gap of one, then a frame that never completes.
        script.push(frame(fi + 3, 0, &IDR));
        script.push(video(fi + 4, 0, 0, 2, &P));
        script.push(pkt(round, false, 0));
        script.push(pkt(round, true, 8000));
        fi += 5;
    }
    let mut t = 0;
    let mut run = |m: &mut MediaRx, io: &mut CountIo, packets: &[(AvHeader, Vec<u8>)]| {
        for (h, d) in packets {
            t += 4_000;
            m.av(t, h, d, io);
            m.poll(t, true, io);
            if let Some(d) = m.next_deadline() {
                m.poll(d, true, io);
            }
            for a in m.asks() {
                std::hint::black_box(a);
            }
        }
    };
    let (warm, hot) = script.split_at(60);
    run(&mut m, &mut io, warm);
    assert_eq!(crate::alloc_count::counted(|| drop(std::hint::black_box(vec![1u8]))), 1, "the counter sees allocations");
    let n = crate::alloc_count::counted(|| run(&mut m, &mut io, hot));
    assert_eq!(n, 0, "allocations after warm-up");
    assert!(io.frames > 50 && io.audio > 20 && io.events > 5, "the script exercised the paths: {} frames, {} audio, {} events", io.frames, io.audio, io.events);
}
