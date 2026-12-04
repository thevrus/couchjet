//! What a LAN session does after an attempt ends: try again (and how), or end (and why).
//!
//! The session driver does the I/O (reach, attempt, wait, rest probe, events). This decides:
//! the level and codec of the next attempt, whether busy is retried, the step-down, the
//! fallbacks (above 1080p to 1080p, HEVC to H.264) and the reconnect budget. Pure state with
//! time passed in, so every path is tested without a console.

use super::Fail;
use super::resilience::{self, Level, Reconnect};
use crate::{Codec, Picture, SessionConfig, SessionError};
use rp_proto::discovery::Console;
use rp_proto::stream::Codec as ProtoCodec;
use std::time::{Duration, Instant};

/// 1080p bitrate for [`SessionConfig::high_quality`]: Couchjet's "Sharpest" target (docs/roadmap.md).
/// A PS5 sends about half of what is asked. Live on a PS5 Pro (2026-11-26, game camera turning,
/// three 30 s runs each): 35 Mbps asked gave 18-21 received, 50 gave 19-28, with no loss, decode
/// errors or stalls.
const HIGH_QUALITY_1080_KBPS: u32 = 50_000;

/// Wait before trying again in the same session after a fallback (a smaller size, H.264).
const FALLBACK_WAIT: Duration = Duration::from_secs(1);

/// Bitrate preset by height when the config leaves it open: 1080p
/// asks 30 Mbps instead of 15 (a PS5 sends about half of what is asked, see above).
fn bitrate_preset(height: u32, high_quality: bool) -> u32 {
    match height {
        1080 if high_quality => HIGH_QUALITY_1080_KBPS,
        0..=360 => 2_000,
        361..=540 => 6_000,
        541..=720 => 10_000,
        _ => 30_000,
    }
}

/// The level a stream at `height` is launched with: the config's bitrate, or the preset.
pub(super) fn level_at(cfg: &SessionConfig, height: u32) -> Level {
    Want::of(cfg).level_at(height)
}

/// What the session was asked for: the config, then each [`Picture`] change.
#[derive(Clone, Copy)]
struct Want {
    height: u32,
    high_quality: bool,
    hdr: bool,
    codec_pref: Codec,
    bitrate_kbps: Option<u32>,
}

impl Want {
    fn of(cfg: &SessionConfig) -> Self {
        Self { height: cfg.height, high_quality: cfg.high_quality, hdr: cfg.hdr, codec_pref: cfg.codec_pref, bitrate_kbps: cfg.bitrate_kbps }
    }

    fn level_at(&self, height: u32) -> Level {
        Level { height, kbps: self.bitrate_kbps.unwrap_or_else(|| bitrate_preset(height, self.high_quality)) }
    }

    fn codec(&self, console: Console) -> ProtoCodec {
        match (self.hdr, self.codec_pref) {
            // A PS4 only streams H.264; asking for more costs a rejected attempt and a restart.
            _ if console != Console::Ps5 => ProtoCodec::H264,
            (true, _) => ProtoCodec::H265Hdr,
            (false, Codec::H265) => ProtoCodec::H265,
            (false, Codec::H264) => ProtoCodec::H264,
        }
    }
}

/// What the driver does next.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Next {
    /// A fallback inside the same session: wait, then the next attempt. No event.
    Fallback(Duration),
    /// A drop or a quality step: Reconnecting, a fresh verdict, wait, then (unless the console
    /// went to rest) the next attempt.
    Reconnect(Duration),
    End(Result<(), SessionError>),
}

pub(super) struct Policy {
    want: Want,
    console: Console,
    level: Level,
    codec: ProtoCodec,
    /// Not the first attempt: the new console session gets the mic state replayed. (Busy is
    /// retried on every attempt, by the driver.)
    follows_earlier: bool,
    recon: Reconnect,
    /// Some attempt of this session streamed.
    streamed_once: bool,
    /// A picture change is under way: the person is there to answer a passcode request.
    person_waiting: bool,
    v: bool,
}

impl Policy {
    /// For a console that answered as `console`.
    pub(super) fn new(cfg: &SessionConfig, console: Console, v: bool) -> Self {
        let want = Want::of(cfg);
        Self {
            want,
            console,
            level: want.level_at(want.height),
            codec: want.codec(console),
            follows_earlier: false,
            recon: Reconnect::default(),
            streamed_once: false,
            person_waiting: false,
            v,
        }
    }

    /// The next attempt: level, codec, and whether it follows an earlier one.
    pub(super) fn attempt(&self) -> (Level, ProtoCodec, bool) {
        (self.level, self.codec, self.follows_earlier)
    }

    /// Whether the next attempt's login may put a passcode request to the person: before the
    /// first stream, and during a picture change. Mid-game nobody expects the prompt.
    pub(super) fn ask_passcode(&self) -> bool {
        !self.streamed_once || self.person_waiting
    }

    /// From the next attempt on. Starts from what was asked again: a lowered level or an
    /// H.264 fallback does not carry over.
    pub(super) fn set_picture(&mut self, p: Picture) {
        self.want = Want { height: p.height, high_quality: p.high_quality, hdr: p.hdr, ..self.want };
        self.level = self.want.level_at(p.height);
        self.codec = self.want.codec(self.console);
        self.person_waiting = true;
        log!(self.v, "picture: {}p {} kbps {:?}", self.level.height, self.level.kbps, self.codec);
    }

    /// The attempt ended with `r`; its stream was up for `up_for`, if it came up at all.
    pub(super) fn after(&mut self, r: Result<(), Fail>, up_for: Option<Duration>, now: Instant) -> Next {
        self.recon.ended(up_for);
        self.follows_earlier = true;
        if up_for.is_some() {
            self.streamed_once = true;
            self.person_waiting = false;
        }
        match r {
            Ok(()) | Err(Fail::Stopped) => return Next::End(Ok(())),
            // Asked for: a deliberate restart with its own budget, like a step.
            Err(Fail::NewPicture) => self.recon.step_restart(),
            Err(Fail::StepDown) => {
                // A deliberate restart, not a drop: its own budget. The ladder bounds the steps.
                self.recon.step_restart();
                // Down only: the next session starts at the chosen level again.
                if let Some(to) = resilience::lower(self.level) {
                    log!(self.v, "loss: stepping down from {}p {} kbps to {}p {} kbps; restarting the stream", self.level.height, self.level.kbps, to.height, to.kbps);
                    self.level = to;
                }
            }
            Err(Fail::Passcode) => {
                return Next::End(Err(SessionError::Other(
                    "The console asked for its login passcode while reconnecting. Connect again to enter it.".into(),
                )));
            }
            // Someone else's session took the console: not ours to fight for.
            Err(Fail::Err(SessionError::Busy)) => return Next::End(Err(SessionError::Busy)),
            // Local, and the same on every try: ends even mid-reconnect, with the error it
            // always ended with before the stream.
            Err(Fail::Fatal(e)) => return Next::End(Err(SessionError::Other(e))),
            // A lowered level stays: the drop may have been the same bad link.
            Err(Fail::Err(SessionError::ConnectionLost)) if up_for.is_some() => log!(self.v, "link dropped; reconnecting"),
            // Mid-reconnect, any failure (no route yet, a timed-out handshake) is worth the
            // next try while the budget lasts. A picture change the console refuses falls back
            // below instead, as the same choice does at the start.
            Err(f) if self.recon.active() && !(self.person_waiting && matches!(f, Fail::Rejected(_) | Fail::NoVideo)) => {
                log!(self.v, "reconnect try failed: {}", f.why())
            }
            Err(Fail::Err(e)) => return Next::End(Err(e)),
            // Above 1080p (1440p, 2160p) refused or silent: restart at 1080p with no event;
            // Streaming reports it. A PS5 Pro refuses both (live runs 2026-11-26 and 2026-11-27).
            Err(f @ (Fail::Rejected(_) | Fail::NoVideo)) if self.level.height > 1080 => {
                log!(self.v, "{}p failed ({}); restarting at 1080p", self.level.height, f.why());
                self.level = self.want.level_at(1080);
                return Next::Fallback(FALLBACK_WAIT);
            }
            Err(Fail::Rejected(e)) if self.codec != ProtoCodec::H264 => {
                log!(self.v, "stream with {:?} failed ({e}); retrying with H264", self.codec);
                self.codec = ProtoCodec::H264;
                return Next::Fallback(FALLBACK_WAIT);
            }
            Err(Fail::Rejected(e)) => return Next::End(Err(SessionError::Other(e))),
            Err(Fail::NoVideo) => return Next::End(Err(SessionError::Other("no video from the console".into()))),
        }
        // A drop, or a quality step: a new session after the console's refusal window.
        match self.recon.next(now) {
            Some(wait) => Next::Reconnect(wait),
            None => {
                log!(self.v, "reconnect: giving up");
                Next::End(Err(SessionError::ConnectionLost))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{fatal, other};
    use super::super::resilience::RECONNECT_WAIT;

    const WAIT: Next = Next::Reconnect(RECONNECT_WAIT);
    const FALLBACK: Next = Next::Fallback(FALLBACK_WAIT);

    fn cfg(height: u32) -> SessionConfig {
        SessionConfig {
            host: "10.0.0.2".parse().unwrap(),
            regist_key: [0; 16],
            rp_key: [0; 16],
            height,
            fps: 60,
            hdr: false,
            codec_pref: Codec::H265,
            bitrate_kbps: None,
            high_quality: false,
            microphone: false,
        }
    }

    fn ps5(c: &SessionConfig) -> Policy {
        Policy::new(c, Console::Ps5, false)
    }

    fn lv(height: u32, kbps: u32) -> Level {
        Level { height, kbps }
    }

    fn rejected() -> Result<(), Fail> {
        Err(Fail::Rejected("refused".into()))
    }

    fn lost() -> Result<(), Fail> {
        Err(Fail::Err(SessionError::ConnectionLost))
    }

    const UP: Option<Duration> = Some(Duration::from_secs(600));
    const SHORT: Option<Duration> = Some(Duration::from_secs(9));

    #[test]
    fn high_quality_raises_only_1080p() {
        assert_eq!(bitrate_preset(1080, false), 30_000);
        assert_eq!(bitrate_preset(1080, true), 50_000);
        assert_eq!(bitrate_preset(1440, true), 30_000);
        assert_eq!(bitrate_preset(720, true), 10_000);
    }

    #[test]
    fn first_attempt_uses_the_config() {
        assert_eq!(ps5(&cfg(1080)).attempt(), (lv(1080, 30_000), ProtoCodec::H265, false));
        let c = SessionConfig { hdr: true, high_quality: true, ..cfg(1080) };
        assert_eq!(ps5(&c).attempt(), (lv(1080, 50_000), ProtoCodec::H265Hdr, false));
        let c = SessionConfig { bitrate_kbps: Some(12_345), codec_pref: Codec::H264, ..cfg(720) };
        assert_eq!(ps5(&c).attempt(), (lv(720, 12_345), ProtoCodec::H264, false));
        let c = SessionConfig { hdr: true, ..cfg(1080) };
        assert_eq!(Policy::new(&c, Console::Ps4, false).attempt().1, ProtoCodec::H264, "a PS4 only streams H.264");
    }

    #[test]
    fn a_manual_bitrate_is_asked_at_the_start_and_scales_down_with_loss() {
        let t = Instant::now();
        let c = SessionConfig { bitrate_kbps: Some(5_000), ..cfg(1080) };
        let mut p = ps5(&c);
        assert_eq!(p.attempt().0, lv(1080, 5_000));
        assert_eq!(p.after(Err(Fail::StepDown), UP, t), WAIT);
        assert_eq!(p.attempt().0, lv(720, 3_333), "not 1080p's 5 Mbps at 720p, and not stuck");
        assert_eq!(p.after(Err(Fail::StepDown), UP, t), WAIT);
        assert_eq!(p.attempt().0, lv(540, 1_999));
        // A picture change asks the manual value again at the new size.
        p.set_picture(pic(1080, false, false));
        assert_eq!(p.attempt().0, lv(1080, 5_000));
        // Above the presets: the first step lands on the preset of the same size.
        let c = SessionConfig { bitrate_kbps: Some(40_000), ..cfg(1080) };
        let mut p = ps5(&c);
        assert_eq!(p.after(Err(Fail::StepDown), UP, t), WAIT);
        assert_eq!(p.attempt().0, lv(1080, 15_000));
    }

    #[test]
    fn busy_is_retried_after_the_first_attempt_and_on_a_picture_change() {
        let t = Instant::now();
        let mut p = ps5(&cfg(1440));
        assert!(!p.attempt().2);
        assert_eq!(p.after(rejected(), None, t), FALLBACK);
        assert!(p.attempt().2, "a fallback restart may meet our own closing session");
        // A picture change's restart meets our own closing session too.
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(Err(Fail::NewPicture), UP, Instant::now()), WAIT);
        p.set_picture(pic(720, false, false));
        assert!(p.attempt().2);
    }

    #[test]
    fn above_1080p_refused_or_silent_falls_back_to_1080p() {
        // d93466a: every size above 1080p, not only 1440p.
        for h in [1440, 2160] {
            for f in [rejected(), Err(Fail::NoVideo)] {
                let mut p = ps5(&cfg(h));
                assert_eq!(p.after(f, None, Instant::now()), FALLBACK, "{h}p");
                assert_eq!(p.attempt(), (lv(1080, 30_000), ProtoCodec::H265, true), "{h}p");
            }
        }
        // "Sharpest" keeps its 1080p bitrate after the fallback.
        let mut p = ps5(&SessionConfig { high_quality: true, ..cfg(1440) });
        assert_eq!(p.after(rejected(), None, Instant::now()), FALLBACK);
        assert_eq!(p.attempt().0, lv(1080, 50_000));
    }

    #[test]
    fn a_refused_hevc_stream_falls_back_to_h264_then_ends() {
        let t = Instant::now();
        let mut p = ps5(&cfg(1440));
        assert_eq!(p.after(rejected(), None, t), FALLBACK);
        assert_eq!(p.after(rejected(), None, t), FALLBACK);
        assert_eq!(p.attempt(), (lv(1080, 30_000), ProtoCodec::H264, true));
        assert_eq!(p.after(rejected(), None, t), Next::End(Err(SessionError::Other("refused".into()))));
    }

    #[test]
    fn no_video_at_1080p_ends() {
        let mut p = ps5(&cfg(1080));
        assert_eq!(
            p.after(Err(Fail::NoVideo), None, Instant::now()),
            Next::End(Err(SessionError::Other("no video from the console".into())))
        );
    }

    #[test]
    fn three_quick_step_downs_each_restart() {
        // 3a86301: steps get a fresh budget each, so the third does not end as "connection lost".
        let mut t = Instant::now();
        let mut p = ps5(&SessionConfig { high_quality: true, ..cfg(1080) });
        for to in [lv(1080, 15_000), lv(720, 10_000), lv(540, 6_000)] {
            assert_eq!(p.after(Err(Fail::StepDown), SHORT, t), WAIT);
            assert_eq!(p.attempt().0, to);
            t += RECONNECT_WAIT + Duration::from_secs(11);
        }
    }

    #[test]
    fn a_step_down_at_the_bottom_rung_restarts_at_the_same_level() {
        let mut p = ps5(&cfg(540));
        assert_eq!(p.after(Err(Fail::StepDown), SHORT, Instant::now()), WAIT);
        assert_eq!(p.attempt().0, lv(540, 6_000));
    }

    #[test]
    fn mid_reconnect_a_refused_hevc_stream_keeps_hevc() {
        let t = Instant::now();
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(lost(), UP, t), WAIT);
        assert_eq!(p.after(rejected(), None, t), WAIT);
        assert_eq!(p.attempt().1, ProtoCodec::H265);
    }

    #[test]
    fn a_drop_reconnects_at_the_lowered_level() {
        let t = Instant::now();
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(Err(Fail::StepDown), UP, t), WAIT);
        assert_eq!(p.after(lost(), UP, t), WAIT);
        assert_eq!(p.attempt().0, lv(1080, 15_000), "the level stays lowered");
    }

    #[test]
    fn a_drop_retries_any_failure_until_the_budget_runs_out() {
        let t0 = Instant::now();
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(lost(), UP, t0), WAIT);
        // Tries that never come up and fail in any way keep the reconnect going...
        assert_eq!(p.after(Err(Fail::Err(SessionError::Unreachable)), None, t0 + Duration::from_secs(7)), WAIT);
        assert_eq!(p.after(rejected(), None, t0 + Duration::from_secs(14)), WAIT);
        assert_eq!(p.after(Err(Fail::NoVideo), None, t0 + Duration::from_secs(21)), WAIT);
        // ...for four tries.
        assert_eq!(p.after(lost(), None, t0 + Duration::from_secs(22)), Next::End(Err(SessionError::ConnectionLost)));
    }

    #[test]
    fn mid_reconnect_a_refusal_above_1080p_is_another_try_not_a_fallback() {
        let t = Instant::now();
        let mut p = ps5(&cfg(1440));
        assert_eq!(p.after(lost(), UP, t), WAIT);
        assert_eq!(p.after(rejected(), None, t), WAIT);
        assert_eq!(p.attempt().0, lv(1440, 30_000));
    }

    #[test]
    fn a_reconnect_that_stayed_up_gets_a_fresh_budget() {
        let t0 = Instant::now();
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(lost(), UP, t0), WAIT);
        assert_eq!(p.after(lost(), UP, t0 + Duration::from_secs(100)), WAIT);
        assert_eq!(p.after(Err(Fail::Err(SessionError::Unreachable)), None, t0 + Duration::from_secs(101)), WAIT);
    }

    #[test]
    fn busy_and_the_passcode_end_even_mid_reconnect() {
        let t = Instant::now();
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(lost(), UP, t), WAIT);
        assert_eq!(p.after(Err(Fail::Err(SessionError::Busy)), None, t), Next::End(Err(SessionError::Busy)));
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(lost(), UP, t), WAIT);
        assert!(matches!(p.after(Err(Fail::Passcode), None, t), Next::End(Err(SessionError::Other(m))) if m.contains("passcode")));
    }

    #[test]
    fn a_fatal_failure_ends_with_the_error_it_ended_with_before() {
        // Before any stream an `other` failure already ended the session; `fatal` ends it the same way.
        let t = Instant::now();
        let ended = Next::End(Err(SessionError::Other("rpcrypt init: unknown target".into())));
        assert_eq!(ps5(&cfg(1080)).after(Err(Fail::Err(SessionError::Other("rpcrypt init: unknown target".into()))), None, t), ended);
        assert_eq!(ps5(&cfg(1080)).after(Err(fatal("rpcrypt init: unknown target")), None, t), ended);
    }

    #[test]
    fn mid_reconnect_a_fatal_failure_ends_but_a_transient_one_is_retried() {
        let t = Instant::now();
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(lost(), UP, t), WAIT);
        assert_eq!(p.after(Err(other("ctrl receive: reset")), None, t), WAIT, "transient: another try, as before");
        assert_eq!(p.after(Err(fatal("random: no entropy")), None, t), Next::End(Err(SessionError::Other("random: no entropy".into()))));
        // A picture change's restart too.
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(Err(Fail::NewPicture), UP, t), WAIT);
        p.set_picture(pic(720, false, false));
        assert_eq!(p.after(Err(fatal("takion: bad version")), None, t), Next::End(Err(SessionError::Other("takion: bad version".into()))));
    }

    #[test]
    fn errors_before_any_stream_end_the_session() {
        let t = Instant::now();
        for e in [SessionError::Unreachable, SessionError::RemotePlayOff, SessionError::ConnectionLost] {
            assert_eq!(ps5(&cfg(1080)).after(Err(Fail::Err(e.clone())), None, t), Next::End(Err(e)));
        }
    }

    fn pic(height: u32, high_quality: bool, hdr: bool) -> Picture {
        Picture { height, high_quality, hdr }
    }

    #[test]
    fn a_picture_change_restarts_at_the_new_picture_with_a_fresh_budget() {
        let t = Instant::now();
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(Err(Fail::NewPicture), UP, t), WAIT);
        p.set_picture(pic(720, false, false));
        assert_eq!(p.attempt(), (lv(720, 10_000), ProtoCodec::H265, true));
        p.set_picture(pic(1080, true, true));
        assert_eq!(p.attempt(), (lv(1080, 50_000), ProtoCodec::H265Hdr, true), "the latest request wins");
        // Mid-reconnect, with the budget nearly spent: the change still gets its own.
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(lost(), UP, t), WAIT);
        for s in [7, 14, 21] {
            assert_eq!(p.after(lost(), None, t + Duration::from_secs(s)), WAIT);
        }
        assert_eq!(p.after(Err(Fail::NewPicture), None, t + Duration::from_secs(22)), WAIT);
    }

    #[test]
    fn a_picture_change_starts_over_from_what_was_asked() {
        let t = Instant::now();
        let mut p = ps5(&cfg(1440));
        assert_eq!(p.after(rejected(), None, t), FALLBACK);
        assert_eq!(p.after(rejected(), None, t), FALLBACK);
        assert_eq!(p.after(Err(Fail::StepDown), UP, t), WAIT);
        assert_eq!(p.attempt(), (lv(1080, 15_000), ProtoCodec::H264, true));
        p.set_picture(pic(1440, false, false));
        assert_eq!(p.attempt(), (lv(1440, 30_000), ProtoCodec::H265, true));
        // A config bitrate stays the config's.
        let mut p = ps5(&SessionConfig { bitrate_kbps: Some(12_345), ..cfg(1080) });
        p.set_picture(pic(720, true, false));
        assert_eq!(p.attempt().0, lv(720, 12_345));
        // HDR on a PS4 is still H.264.
        let mut p = Policy::new(&cfg(1080), Console::Ps4, false);
        p.set_picture(pic(1080, false, true));
        assert_eq!(p.attempt().1, ProtoCodec::H264);
    }

    #[test]
    fn a_refused_picture_change_falls_back_as_at_the_start() {
        let t = Instant::now();
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(Err(Fail::NewPicture), UP, t), WAIT);
        p.set_picture(pic(1440, false, true));
        assert_eq!(p.after(rejected(), None, t), FALLBACK);
        assert_eq!(p.attempt(), (lv(1080, 30_000), ProtoCodec::H265Hdr, true));
        assert_eq!(p.after(Err(Fail::NoVideo), None, t), Next::End(Err(SessionError::Other("no video from the console".into()))));
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(Err(Fail::NewPicture), UP, t), WAIT);
        p.set_picture(pic(1080, false, true));
        assert_eq!(p.after(rejected(), None, t), FALLBACK);
        assert_eq!(p.attempt().1, ProtoCodec::H264);
        // Other failures of the change are still reconnect tries.
        assert_eq!(p.after(Err(Fail::Err(SessionError::Unreachable)), None, t), WAIT);
        // Once it streamed, a refusal on a later reconnect is a try again, not a fallback.
        assert_eq!(p.after(lost(), UP, t), WAIT);
        assert_eq!(p.after(rejected(), None, t), WAIT);
        assert_eq!(p.attempt().1, ProtoCodec::H264);
    }

    #[test]
    fn the_passcode_is_asked_before_the_first_stream_and_during_a_picture_change() {
        let t = Instant::now();
        let mut p = ps5(&cfg(1080));
        assert!(p.ask_passcode());
        // Tries that never came up: still nobody has played yet.
        assert_eq!(p.after(rejected(), None, t), FALLBACK);
        assert!(p.ask_passcode());
        // Mid-game reconnects and steps: nobody expects the prompt.
        assert_eq!(p.after(lost(), UP, t), WAIT);
        assert!(!p.ask_passcode());
        assert_eq!(p.after(Err(Fail::StepDown), UP, t), WAIT);
        assert!(!p.ask_passcode());
        // A picture change: the person just chose it, through busy retries until it streams.
        assert_eq!(p.after(Err(Fail::NewPicture), UP, t), WAIT);
        p.set_picture(pic(720, false, false));
        assert!(p.ask_passcode());
        assert_eq!(p.after(Err(Fail::Err(SessionError::Unreachable)), None, t), WAIT);
        assert!(p.ask_passcode());
        assert_eq!(p.after(lost(), UP, t), WAIT);
        assert!(!p.ask_passcode());
    }

    #[test]
    fn a_clean_end_or_stop_ends_quietly() {
        let t = Instant::now();
        assert_eq!(ps5(&cfg(1080)).after(Ok(()), UP, t), Next::End(Ok(())));
        let mut p = ps5(&cfg(1080));
        assert_eq!(p.after(lost(), UP, t), WAIT);
        assert_eq!(p.after(Err(Fail::Stopped), None, t), Next::End(Ok(())));
    }
}
