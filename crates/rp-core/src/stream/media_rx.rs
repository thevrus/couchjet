//! The media half of a stream: decrypted AV in, frames, audio, haptics and asks out.
//!
//! [`MediaRx`] owns the frame assembler and FEC, the two audio receivers, haptics-to-rumble,
//! profile switching, IDR pacing, and the stream's network counters ([`NetMeter`]). It
//! reaches the outside world only through [`StreamIo`], and what it wants sent to the
//! console leaves as [`Ask`]s for the caller to send.

use super::io::{Configure, LinkFacts, NetSample, StreamIo};
use super::SECOND_US;
use super::ref_gate::RefGate;
use crate::idr::IdrPacer;
use crate::{netcheck, Counters, SessionEvent};
use rp_proto::av::{AvHeader, PacketStats};
use rp_proto::feedback::HapticsRumble;
use rp_proto::frame::{AudioReceiver, FrameAssembler, FrameAssemblerConfig, FrameEvent};
use rp_proto::stream::{Codec, StreamInfo, VideoProfile};
use rp_proto::takion::{CongestionControl, CongestionPacket};

/// Room for the asks one call can raise (a gap report and an IDR request per frame boundary);
/// the queue is drained after every call, so it never grows past this in practice.
const ASKS_CAPACITY: usize = 16;

/// The receive knobs a person can set ([`crate::Tuning::media`]). A recording keeps them, so a
/// replay receives as the live run did: a new knob goes here, in the `Start` record, and where
/// it is used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaKnobs {
    /// The assembler gives up on an incomplete frame this long after its first unit. `None`:
    /// two frame intervals. Live PS5 paces a frame's units over most of the frame interval (a
    /// 17-unit 1080p frame took ~14.5 ms at 60 fps); two intervals still catches stalls, and a
    /// new frame index also ends the previous frame.
    pub deadline_us: Option<u64>,
    /// Test knob: drop every Nth assembled non-IDR frame. The frame never reaches the sink;
    /// the client reports it as corrupt (a `Corrupt` gap report) and does not ask for an IDR.
    /// For measuring whether the console stops referencing the lost picture. `None` and
    /// `Some(0)` drop nothing.
    pub drop_frame_every: Option<u32>,
    /// Escape hatch for A/B runs: after a lost H.265 frame, wait for an IDR as before (every
    /// frame held back until it arrives). Default false: H.265 skips only the frames that
    /// reference a lost picture and asks for an IDR only when that goes on for 150 ms
    /// (docs/video-loss-concealment.md). H.264 always waits for an IDR.
    pub idr_wait_on_loss: bool,
}

/// How a stream's [`MediaRx`] receives: what a recording keeps so a replay builds the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Media {
    pub codec: Codec,
    pub fps: u32,
    pub knobs: MediaKnobs,
}

impl Media {
    /// The frame assembly deadline, [`MediaKnobs::deadline_us`] or its default.
    pub fn deadline_us(&self) -> u64 {
        self.knobs.deadline_us.unwrap_or(2 * SECOND_US / u64::from(self.fps.max(1)))
    }

    /// A MediaRx config that behaves as the recorded one did (quiet, times from 0).
    pub fn config(&self) -> MediaConfig {
        MediaConfig { media: *self, start_us: 0, verbose: false }
    }
}

/// Built inside rp-core only (the engine, or [`Media::config`] for a replay).
pub struct MediaConfig {
    pub(crate) media: Media,
    /// When the stream's Takion started (µs, session clock), for the first-frame log line.
    pub(crate) start_us: u64,
    pub(crate) verbose: bool,
}

/// What MediaRx wants sent to the console.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// Frames `from..=to` never arrived whole.
    Corrupt { from: u16, to: u16 },
    Idr,
}

pub struct MediaRx {
    asm: FrameAssembler,
    /// Loss tracking for congestion control: video units and audio, not haptics.
    loss: PacketStats,
    /// Audio and haptics each get their own [`AudioReceiver`]: their frame indexes are
    /// independent sequences, and one shared window would drop frames of the other.
    audio: AudioReceiver,
    haptics: AudioReceiver,
    /// Haptics stays out of the loss accounting.
    haptics_stats: PacketStats,
    /// DualSense haptics audio turned into rumble: with DualSense on, the PS5's only rumble path.
    rumble: HapticsRumble,
    pacer: IdrPacer,
    connected: bool,
    /// STREAMINFO arrived: video units can be assembled.
    header_ready: bool,
    out: Out,
}

/// Frame sink state, split from the assembler so both can be borrowed at once.
struct Out {
    codec: Codec,
    start_us: u64,
    profiles: Vec<VideoProfile>,
    cur_profile: Option<u8>,
    /// Size of the first frame's profile, once video arrived.
    got_video: Option<(u32, u32)>,
    net: NetMeter,
    asks: Vec<Ask>,
    v: bool,
    /// Drop every Nth non-IDR frame (test knob); `None` drops nothing.
    drop_every: Option<u32>,
    /// Non-IDR frames assembled so far, counted only while `drop_every` is set.
    non_idr_seen: u32,
    /// H.265 loss concealment: frames that predict from a lost picture stop here.
    gate: Option<RefGate>,
}

impl MediaRx {
    pub fn new(cfg: MediaConfig) -> Self {
        let MediaConfig { media, start_us, verbose } = cfg;
        let Media { codec, fps, knobs } = media;
        let conceal = codec.is_hevc() && !knobs.idr_wait_on_loss;
        Self {
            asm: FrameAssembler::new(FrameAssemblerConfig {
                codec: Some(codec),
                deadline_us: media.deadline_us(),
                conceal_loss: conceal,
                ..Default::default()
            }),
            loss: PacketStats::new(),
            audio: AudioReceiver::new(),
            haptics: AudioReceiver::new(),
            haptics_stats: PacketStats::new(),
            rumble: HapticsRumble::new(),
            pacer: IdrPacer::default(),
            connected: false,
            header_ready: false,
            out: Out {
                codec,
                start_us,
                profiles: vec![],
                cur_profile: None,
                got_video: None,
                net: NetMeter::new(fps),
                asks: Vec::with_capacity(ASKS_CAPACITY),
                v: verbose,
                drop_every: knobs.drop_frame_every.filter(|&n| n > 0),
                non_idr_seen: 0,
                gate: conceal.then(|| RefGate::new(verbose)),
            },
        }
    }

    /// STREAMINFO: profiles and the audio header. Configures the decoder for profile 0 now,
    /// before the first frame, so its session is ready when the IDR arrives.
    pub fn configure(&mut self, info: &StreamInfo, io: &mut impl StreamIo) {
        for (i, p) in info.video_profiles.iter().enumerate() {
            log!(self.out.v, "STREAMINFO profile {i}: {}x{} header {} B", p.width, p.height, p.header.len());
        }
        self.out.profiles = info.video_profiles.clone();
        self.out.cur_profile = None;
        self.out.switch_profile(0, io);
        self.header_ready = true;
        io.configure(Configure::Audio { header: &info.audio_header });
    }

    /// The stream handshake finished: asks for an IDR now instead of waiting ~1.5 s for the
    /// first, and starts IDR pacing.
    pub fn connected(&mut self, now_us: u64) {
        self.connected = true;
        if self.pacer.connected(now_us) {
            self.out.asks.push(Ask::Idr);
        }
    }

    /// One decrypted AV packet: a video unit, audio or haptics.
    pub fn av(&mut self, now_us: u64, h: &AvHeader, data: &[u8], io: &mut impl StreamIo) {
        self.out.net.av_bytes(data.len() as u64);
        // Any packet ends a rumble once haptics frames stop.
        let mut rumble = self.rumble.tick(now_us);
        if h.is_video {
            // Assembled below.
        } else if h.is_haptics {
            let r = &mut self.rumble;
            // Frames the actuators take never become rumble; a rumble already running ends by `tick`.
            let _ = self.haptics.push(h, data, &mut self.haptics_stats, &mut |f| {
                if !io.haptics(f.data) {
                    rumble = r.push(now_us, f.data).or(rumble);
                }
            });
        } else {
            let _ = self.audio.push(h, data, &mut self.loss, &mut |f| io.audio(f.frame_index, f.data));
        }
        if let Some(r) = rumble {
            io.event(SessionEvent::Rumble(r));
        }
        if !h.is_video || !self.header_ready {
            return;
        }
        let out = &mut self.out;
        self.asm.push(now_us, h, data, &mut self.loss, &mut |ev| out.on_frame_event(now_us, ev, io));
    }

    /// The assembly deadline, then IDR pacing against `needs_idr` once connected. True when
    /// either fired; a poll that returns false changed nothing, so a recording leaves it out.
    pub fn poll(&mut self, now_us: u64, needs_idr: bool, io: &mut impl StreamIo) -> bool {
        let expired = self.asm.next_deadline().is_some_and(|d| now_us >= d);
        let out = &mut self.out;
        self.asm.poll(now_us, &mut |ev| out.on_frame_event(now_us, ev, io));
        // The concealment's fallback goes through the same pacer as the decoder's requests.
        let gate_wants = self.out.gate.as_ref().is_some_and(|g| g.wants_idr(now_us));
        if self.connected && self.pacer.poll(now_us, needs_idr || gate_wants) {
            self.out.asks.push(Ask::Idr);
            if gate_wants && let Some(g) = self.out.gate.as_mut() {
                g.idr_asked();
            }
            return true;
        }
        expired
    }

    /// The assembler's deadline, when a frame is in progress.
    pub fn next_deadline(&self) -> Option<u64> {
        self.asm.next_deadline()
    }

    /// What MediaRx wants sent to the console, in the order it decided.
    pub fn asks(&mut self) -> std::vec::Drain<'_, Ask> {
        self.out.asks.drain(..)
    }

    /// The congestion report due at `now_us`, built from this stream's loss tracking (video
    /// units and audio), whose lost and received counts it adds to the stream's counters.
    pub(crate) fn congestion(&mut self, now_us: u64, cc: &mut CongestionControl) -> Option<CongestionPacket> {
        let p = cc.poll(now_us, &mut self.loss)?;
        self.out.net.packets(p.lost as u64, p.received as u64);
        Some(p)
    }

    /// The stream's network facts at `now_us`: its media counters and the assembler's skips,
    /// with what the link measured.
    pub fn sample(&mut self, now_us: u64, stream_end: bool, link: LinkFacts) -> NetSample {
        let skipped = self.asm.stats.frames_skipped_waiting_idr;
        self.out.net.sample(now_us, stream_end, skipped, link)
    }

    /// Size of the first frame's profile, once video arrived.
    pub fn first_video(&self) -> Option<(u32, u32)> {
        self.out.got_video
    }
}

impl Out {
    fn switch_profile(&mut self, idx: u8, io: &mut impl StreamIo) {
        if self.cur_profile == Some(idx) {
            return;
        }
        if let Some(p) = self.profiles.get(idx as usize) {
            log!(self.v, "video profile {idx} {}x{}", p.width, p.height);
            io.configure(Configure::Video { codec: self.codec, header: &p.header });
            if let Some(g) = self.gate.as_mut() {
                g.configure(&p.header);
            }
        }
        self.cur_profile = Some(idx);
    }

    fn on_frame_event(&mut self, now_us: u64, ev: FrameEvent<'_>, io: &mut impl StreamIo) {
        match ev {
            FrameEvent::Frame(f) => {
                // As videoreceiver.c: the profile's codec header on every profile switch.
                self.switch_profile(f.adaptive_stream_index, io);
                if self.got_video.is_none() {
                    log!(
                        self.v,
                        "first frame assembled at {} ms after takion start (idr {:?}, {} B)",
                        now_us.saturating_sub(self.start_us) / 1000,
                        f.is_idr,
                        f.data.len()
                    );
                    let p = self.profiles.get(f.adaptive_stream_index as usize);
                    self.got_video = Some(p.map_or((0, 0), |p| (p.width, p.height)));
                }
                if let Some(n) = self.drop_every
                    && f.is_idr == Some(false)
                {
                    self.non_idr_seen = self.non_idr_seen.wrapping_add(1);
                    if self.non_idr_seen.is_multiple_of(n) {
                        log!(self.v, "drop-frame-every: dropping frame {} (non-IDR #{})", f.frame_index, self.non_idr_seen);
                        self.net.corrupt_frame();
                        self.asks.push(Ask::Corrupt { from: f.frame_index, to: f.frame_index });
                        if let Some(g) = self.gate.as_mut() {
                            g.loss();
                        }
                        return;
                    }
                }
                if let Some(g) = self.gate.as_mut()
                    && !g.admit(now_us, f.frame_index, f.data)
                {
                    self.net.concealed();
                    return;
                }
                io.frame(&f);
                let lat = now_us.saturating_sub(f.first_unit_us);
                self.net.frame(now_us, f.recovered_by_fec as u64, lat);
            }
            FrameEvent::CorruptFrame { from, to } => {
                if let Some(g) = self.gate.as_mut() {
                    g.loss();
                }
                self.net.corrupt_frame();
                self.asks.push(Ask::Corrupt { from, to });
            }
            FrameEvent::RequestIdr => self.asks.push(Ask::Idr),
        }
    }
}

/// One stream's media counters. Fed from the rx thread per packet and per frame; hands over
/// a [`NetSample`] and nothing else.
pub(crate) struct NetMeter {
    /// Since the last sample.
    net: Counters,
    /// Packets lost and received this stream, for the netcheck window.
    lost: u64,
    received: u64,
    /// The connection verdict's measurement.
    check: netcheck::Window,
}

impl NetMeter {
    pub(crate) fn new(fps: u32) -> Self {
        Self { net: Counters::default(), lost: 0, received: 0, check: netcheck::Window::new(fps) }
    }

    /// A complete frame from the assembler at `now_us`: FEC-recovered units, first unit to complete.
    pub(crate) fn frame(&mut self, now_us: u64, fec: u64, latency_us: u64) {
        self.check.frame(now_us);
        self.net.frames += 1;
        self.net.fec += fec;
        self.net.latency_sum_us += latency_us;
    }

    /// A whole frame held back from the decoder: it predicts from a picture that never arrived.
    pub(crate) fn concealed(&mut self) {
        self.net.concealed += 1;
    }

    pub(crate) fn corrupt_frame(&mut self) {
        self.net.corrupt += 1;
    }

    pub(crate) fn av_bytes(&mut self, n: u64) {
        self.net.av_bytes += n;
    }

    /// Packets lost and received, as reported to congestion control.
    pub(crate) fn packets(&mut self, lost: u64, received: u64) {
        self.net.lost += lost;
        self.net.received += received;
        self.lost += lost;
        self.received += received;
    }

    /// The sample at `now_us`, with this stream's assembler skips and what the link measured.
    /// The netcheck window is polled on the 0.5 s samples only, not at the teardown.
    pub(crate) fn sample(&mut self, now_us: u64, stream_end: bool, asm_skipped: u64, link: LinkFacts) -> NetSample {
        let netcheck = if stream_end { None } else { self.check.poll(now_us, self.lost, self.received) };
        NetSample {
            now_us,
            stream_end,
            net: std::mem::take(&mut self.net),
            rtt_us: link.rtt_us,
            idr_requests: link.idr_requests,
            asm_skipped,
            untracked: link.untracked,
            netcheck,
        }
    }
}

#[cfg(test)]
mod tests;
