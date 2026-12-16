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
    MediaRx::new(Media { codec: Codec::H264, fps: 60, knobs: MediaKnobs { deadline_us: Some(DEADLINE_US), drop_frame_every: None, idr_wait_on_loss: false } }.config())
}

fn media_dropping(n: u32) -> MediaRx {
    MediaRx::new(Media { codec: Codec::H264, fps: 60, knobs: MediaKnobs { deadline_us: Some(DEADLINE_US), drop_frame_every: Some(n), idr_wait_on_loss: false } }.config())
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
        codec: rp_proto::packet::AUDIO_CODEC,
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

// ---------------------------------------------------------------------------------------------
// H.265 loss concealment, on the cut live capture (`ref_gate::phase0_cut`)

const FRAME_US: u64 = 16_667;
/// The capture's real drops: the frame before each of these AUs never reached the dump.
const DROPPED_BEFORE: [usize; 2] = [121, 240];

fn media_h265(idr_wait_on_loss: bool, drop_frame_every: Option<u32>) -> MediaRx {
    MediaRx::new(Media { codec: Codec::H265, fps: 60, knobs: MediaKnobs { deadline_us: Some(DEADLINE_US), drop_frame_every, idr_wait_on_loss } }.config())
}

/// A connected MediaRx configured with the capture's profile header, its connect-time IDR ask
/// drained, and the capture's AUs.
fn h265_setup(m: &mut MediaRx, io: &mut impl StreamIo) -> Vec<Vec<u8>> {
    let (header, aus) = crate::stream::ref_gate::phase0_cut();
    m.configure(&StreamInfo { video_profiles: vec![VideoProfile { width: 1920, height: 1080, header }], audio_header: [9; 14] }, io);
    m.connected(0);
    m.asks().for_each(drop);
    aus
}

/// `order` (indexes into `aus`) as one-unit frames: consecutive frame indexes, except that one
/// index is left out wherever `gap_before` names the AU (a frame that never arrived).
fn h265_frames(aus: &[Vec<u8>], order: &[usize], gap_before: &[usize]) -> Vec<(AvHeader, Vec<u8>)> {
    let mut fi = 0u16;
    order
        .iter()
        .map(|&i| {
            fi += 1 + gap_before.contains(&i) as u16;
            frame(fi, 0, &aus[i])
        })
        .collect()
}

/// Feeds `frames` one frame interval apart from `t0`, polling after each; the asks, in order.
fn play(m: &mut MediaRx, io: &mut ScriptIo, t0: u64, frames: &[(AvHeader, Vec<u8>)]) -> Vec<Ask> {
    let mut asked = vec![];
    for (k, f) in frames.iter().enumerate() {
        let t = t0 + k as u64 * FRAME_US;
        feed(m, t, f, io);
        m.poll(t, false, io);
        asked.extend(m.asks());
    }
    asked
}

#[test]
fn h265_after_each_real_drop_only_the_frame_that_uses_the_lost_picture_is_skipped() {
    let (mut m, mut io) = (media_h265(false, None), ScriptIo::default());
    let aus = h265_setup(&mut m, &mut io);
    io.take();
    let order: Vec<usize> = (0..aus.len()).collect();
    let frames = h265_frames(&aus, &order, &DROPPED_BEFORE);
    let asked = play(&mut m, &mut io, 1_000_000, &frames);
    // AU 121 sits at frame index 123 (one gap before it), AU 240 at 243.
    assert_eq!(asked, [Ask::Corrupt { from: 122, to: 122 }, Ask::Corrupt { from: 242, to: 242 }], "no IDR ask");
    let want: Vec<u16> = frames.iter().map(|f| f.0.frame_index).filter(|&i| i != 123 && i != 243).collect();
    assert_eq!(delivered(&mut io), want);
    let s = m.sample(10_000_000, false, LinkFacts::default());
    assert_eq!((s.net.frames, s.net.corrupt, s.net.concealed, s.asm_skipped), (258, 2, 2, 0));
}

#[test]
fn h265_a_dependent_chain_is_skipped_whole_and_asks_for_one_idr() {
    let (mut m, mut io) = (media_h265(false, None), ScriptIo::default());
    let aus = h265_setup(&mut m, &mut io);
    io.take();
    // AU 100 is lost as well. Every picture after it predicts from the one before, so 101..=118
    // all depend on it (300 ms); then the capture's second IDR (AU 53) and the frames after it.
    let mut order: Vec<usize> = (0..=118).filter(|&i| i != 100).collect();
    order.extend(53..=60);
    let frames = h265_frames(&aus, &order, &[101]);
    let t0 = 1_000_000;
    let asked = play(&mut m, &mut io, t0, &frames);
    assert_eq!(asked, [Ask::Corrupt { from: 101, to: 101 }, Ask::Idr], "one IDR ask for the whole run");
    let got = delivered(&mut io);
    let first = order.iter().position(|&i| i == 101).unwrap();
    let chain: Vec<u16> = frames[first..first + 18].iter().map(|f| f.0.frame_index).collect();
    assert!(got.iter().all(|i| !chain.contains(i)), "the whole chain is held back: {got:?}");
    assert_eq!(got.len(), order.len() - chain.len());
    let tail: Vec<u16> = frames[frames.len() - 8..].iter().map(|f| f.0.frame_index).collect();
    assert_eq!(got[got.len() - 8..], tail, "the IDR and what follows it");
    // The ask goes out with AU 108, the first picture more than 8 POCs past the last delivered
    // one (AU 99): from there only an IRAP can pass, so it is asked at once, before the 150 ms
    // run bound (AU 110).
    let (mut m, mut io) = (media_h265(false, None), ScriptIo::default());
    h265_setup(&mut m, &mut io);
    let at = first + 7;
    assert!(!play(&mut m, &mut io, t0, &frames[..at]).contains(&Ask::Idr));
    assert_eq!(play(&mut m, &mut io, t0 + at as u64 * FRAME_US, &frames[at..at + 1]), [Ask::Idr]);
}

#[test]
fn h265_a_header_that_does_not_parse_passes_until_a_loss_then_waits_for_an_irap() {
    let (mut m, mut io) = (media_h265(false, None), ScriptIo::default());
    let aus = h265_setup(&mut m, &mut io);
    io.take();
    let mut frames = h265_frames(&aus, &[0, 1, 2], &[]);
    // A TRAIL_R slice cut inside its header, frame 4: no loss yet, so it passes.
    frames.push(frame(4, 0, &[0, 0, 0, 1, 0x02, 0x01, 0xc0]));
    assert_eq!(play(&mut m, &mut io, 1_000_000, &frames), []);
    assert_eq!(delivered(&mut io), [1, 2, 3, 4]);
    // Frame 5 is lost; 6 parses fine, but tracking is off after the failure: held back, and an
    // IDR asked at once, as before concealment. The IDR (AU 53) and what follows pass.
    let after: Vec<_> = [3usize, 53, 54].iter().zip(6u16..).map(|(&au, fi)| frame(fi, 0, &aus[au])).collect();
    let asked = play(&mut m, &mut io, 2_000_000, &after);
    assert_eq!(asked, [Ask::Corrupt { from: 5, to: 5 }, Ask::Idr]);
    assert_eq!(delivered(&mut io), [7, 8]);
}

#[test]
fn h265_drop_frame_every_conceals_the_frames_that_use_the_dropped_one() {
    // Non-IDR #30 is AU 30. The capture's console never heard of this drop, so every later
    // picture still predicts from it: 31 and 32 are held back.
    let (mut m, mut io) = (media_h265(false, Some(30)), ScriptIo::default());
    let aus = h265_setup(&mut m, &mut io);
    io.take();
    let order: Vec<usize> = (0..=32).collect();
    let asked = play(&mut m, &mut io, 1_000_000, &h265_frames(&aus, &order, &[]));
    assert_eq!(asked, [Ask::Corrupt { from: 31, to: 31 }]);
    assert_eq!(delivered(&mut io), (1..=30).collect::<Vec<u16>>());
    let s = m.sample(5_000_000, false, LinkFacts::default());
    assert_eq!((s.net.corrupt, s.net.concealed), (1, 2));
}

/// The escape hatch: H.265 with `idr_wait_on_loss` behaves as before concealment.
#[test]
fn h265_with_idr_wait_on_loss_asks_for_an_idr_and_skips_until_one_comes() {
    let (mut m, mut io) = (media_h265(true, None), ScriptIo::default());
    let aus = h265_setup(&mut m, &mut io);
    io.take();
    let mut order: Vec<usize> = (0..=125).collect();
    order.extend(53..=55);
    let frames = h265_frames(&aus, &order, &DROPPED_BEFORE);
    let asked = play(&mut m, &mut io, 1_000_000, &frames);
    assert_eq!(asked[..2], [Ask::Corrupt { from: 122, to: 122 }, Ask::Idr]);
    let got = delivered(&mut io);
    assert_eq!(got.len(), 121 + 3, "AUs 121..=125 held back by the assembler until the IDR");
    let s = m.sample(10_000_000, false, LinkFacts::default());
    assert_eq!((s.net.concealed, s.asm_skipped), (0, 5));
}

/// The H.265 frame path with concealment allocates nothing after warm-up either: real AUs,
/// real drops, a dependent chain that asks for IDRs, and the IDR that ends it.
#[test]
fn h265_concealment_allocates_nothing_after_warm_up() {
    let (mut m, mut io) = (media_h265(false, None), CountIo::default());
    let aus = h265_setup(&mut m, &mut io);
    let mut order: Vec<usize> = (0..aus.len()).filter(|&i| i != 200).collect();
    order.extend(53..=80);
    let frames = h265_frames(&aus, &order, &[121, 201, 240]);
    let (mut t, mut idr_asks) = (0, 0);
    let mut run = |m: &mut MediaRx, io: &mut CountIo, frames: &[(AvHeader, Vec<u8>)]| {
        for (h, d) in frames {
            t += FRAME_US;
            m.av(t, h, d, io);
            m.poll(t, false, io);
            for a in m.asks() {
                idr_asks += (a == Ask::Idr) as u32;
            }
        }
    };
    let (warm, hot) = frames.split_at(60);
    run(&mut m, &mut io, warm);
    let n = crate::alloc_count::counted(|| run(&mut m, &mut io, hot));
    assert_eq!(n, 0, "allocations after warm-up");
    let s = m.sample(t, false, LinkFacts::default());
    assert!(idr_asks >= 2 && s.net.concealed > 50 && io.frames > 150, "{idr_asks} IDR asks, {} concealed, {} frames", s.net.concealed, io.frames);
}


/// A burst of 8 or more whole frames: with the capture's 4-bit POC LSB the next picture's POC
/// would alias onto an older delivered one, which its references would then seem to name. The
/// frame-index step gives it away: held back, and an IDR asked at once.
#[test]
fn h265_a_burst_of_8_or_more_lost_frames_is_never_concealed_by_aliased_pocs() {
    for burst in 8..=16usize {
        let (mut m, mut io) = (media_h265(false, None), ScriptIo::default());
        let aus = h265_setup(&mut m, &mut io);
        io.take();
        let mut order: Vec<usize> = (0..100).collect();
        order.extend(100 + burst..100 + burst + 3);
        let frames = h265_frames(&aus, &order, &[]);
        // The burst: frame indexes 101..=100+burst never arrive.
        let frames: Vec<_> = frames
            .into_iter()
            .enumerate()
            .map(|(k, (mut h, d))| {
                if k >= 100 {
                    h.frame_index += burst as u16;
                }
                (h, d)
            })
            .collect();
        let asked = play(&mut m, &mut io, 1_000_000, &frames);
        assert_eq!(asked, [Ask::Corrupt { from: 101, to: 100 + burst as u16 }, Ask::Idr], "burst {burst}");
        assert_eq!(delivered(&mut io), (1..=100).collect::<Vec<u16>>(), "burst {burst}");
    }
}

/// A profile switch restarts tracking: until the next IRAP, a loss holds back every non-IRAP
/// frame, even one whose references look intact.
#[test]
fn h265_after_a_profile_switch_a_loss_waits_for_an_irap() {
    let (mut m, mut io) = (media_h265(false, None), ScriptIo::default());
    let (header, aus) = crate::stream::ref_gate::phase0_cut();
    let profile = |width| VideoProfile { width, height: 1080, header: header.clone() };
    m.configure(&StreamInfo { video_profiles: vec![profile(1920), profile(1440)], audio_header: [9; 14] }, &mut io);
    m.connected(0);
    m.asks().for_each(drop);
    io.take();
    // AUs 0..=120 at frame indexes 1..=121, profile 1 from AU 110. Then AU 121 never arrives
    // (nor the frame lost in the capture before it): AU 122, POC 70, predicts only from 67
    // (AU 120), which was delivered, at frame index 124.
    let mut frames: Vec<_> = (0..=120usize).map(|i| frame(i as u16 + 1, (i >= 110) as u8, &aus[i])).collect();
    frames.push(frame(124, 1, &aus[122]));
    let asked = play(&mut m, &mut io, 1_000_000, &frames);
    assert_eq!(asked, [Ask::Corrupt { from: 122, to: 123 }, Ask::Idr]);
    assert_eq!(delivered(&mut io), (1..=121).collect::<Vec<u16>>(), "AU 122 held back");
}
