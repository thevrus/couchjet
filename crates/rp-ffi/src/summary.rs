//! One game, added up from the engine's 1 Hz stats: how long it ran, the average delay, the
//! frames dropped and the likely cause. Shown when the stream ends and on the console's page
//! after. Fed by the app from `EngineEvent`s; the wording is the same on every platform.

use crate::{EngineFix, EngineGrade, EngineNetCheck, EngineStats};
use std::sync::{Arc, Mutex};

/// Shorter games say too little to sum up.
const MINIMUM_SECONDS: u32 = 10;

#[derive(Default)]
struct Inner {
    /// Seconds of picture: stats reports with frames on screen.
    seconds: u32,
    frames_dropped: u64,
    /// Of `frames_dropped`, the frames lost on the network. The rest were dropped on this device.
    frames_lost_network: u64,
    /// Seconds where the network lost enough data to show (at or above [`rp_core::POOR_LOSS_PCT`]).
    lossy_seconds: u32,
    reconnects: u32,
    /// The engine's verdict on the link, the worst one when a reconnect measured again.
    net_check: Option<EngineNetCheck>,
    delay_sum_ms: f64,
    delay_samples: u32,
    /// The engine's counters run for the whole session, through reconnects and Picture changes
    /// (one pipeline per session). A count that goes down anyway is kept, not lost.
    dropped_before: u64,
    dropped_now: u64,
    lost_before: u64,
    lost_now: u64,
}

impl Inner {
    fn add_stats(&mut self, s: &EngineStats) {
        if s.fps_presented <= 0.0 {
            return;
        }
        self.seconds += 1;
        if s.rtt_ms.is_finite() && s.rtt_ms > 0.0 {
            self.delay_sum_ms += f64::from(s.rtt_ms);
            self.delay_samples += 1;
        }
        if s.loss_pct >= rp_core::POOR_LOSS_PCT {
            self.lossy_seconds += 1;
        }
        if s.frames_dropped < self.dropped_now {
            self.dropped_before += self.dropped_now;
        }
        self.dropped_now = s.frames_dropped;
        self.frames_dropped = self.dropped_before + self.dropped_now;
        if s.frames_lost_network < self.lost_now {
            self.lost_before += self.lost_now;
        }
        self.lost_now = s.frames_lost_network;
        self.frames_lost_network = self.lost_before + self.lost_now;
    }

    /// A Picture change restarts the stream on purpose and is no reconnect: `link_dropped` is
    /// false for it, and the drop counters carry on as they are.
    fn restarted(&mut self, link_dropped: bool) {
        if link_dropped {
            self.reconnects += 1;
        }
    }

    fn measured(&mut self, check: EngineNetCheck) {
        let worse = match &self.net_check {
            Some(old) => rank(check.grade) > rank(old.grade),
            None => true,
        };
        if worse {
            self.net_check = Some(check);
        }
    }

    fn is_worth_showing(&self) -> bool {
        self.seconds >= MINIMUM_SECONDS
    }

    fn average_delay_ms(&self) -> Option<f64> {
        (self.delay_samples > 0).then(|| self.delay_sum_ms / f64::from(self.delay_samples))
    }

    /// "42 min · 31 ms average delay · 12 frames dropped"
    fn line(&self) -> String {
        let mut parts = vec![duration(self.seconds)];
        if let Some(delay) = self.average_delay_ms() {
            parts.push(format!("{} ms average delay", delay.round() as i64));
        }
        let dropped = match self.frames_dropped {
            0 => "no frames dropped".to_owned(),
            1 => "1 frame dropped".to_owned(),
            n => format!("{} frames dropped", grouped(n)),
        };
        parts.push(dropped);
        if self.reconnects > 0 {
            parts.push(if self.reconnects == 1 { "1 reconnect".to_owned() } else { format!("{} reconnects", self.reconnects) });
        }
        parts.join(" · ")
    }

    /// The likely cause of a rough game in one sentence, none when it went well.
    fn cause(&self) -> Option<String> {
        let lossy = self.lossy_seconds >= (self.seconds / 20).max(3);
        // At most one dropped frame a minute goes unnoticed.
        let dropping = self.frames_dropped > u64::from(self.seconds / 60);
        if !(dropping || lossy || self.reconnects > 0) {
            return None;
        }
        if let Some(check) = &self.net_check
            && check.fix != EngineFix::None
            && check.fix != EngineFix::UseCable
        {
            return Some(check.advice.clone());
        }
        if lossy {
            return Some("Data was lost on the way, so the network is the likely cause.".to_owned());
        }
        if self.reconnects > 0 {
            return Some("The connection dropped, so the network is the likely cause.".to_owned());
        }
        // Low loss can still cost whole frames: FEC could not rebuild them, or they never came.
        if self.frames_lost_network > 0 {
            return Some("Frames were lost on the way, so the network is the likely cause.".to_owned());
        }
        Some("The network kept up, so the frames were dropped on this device.".to_owned())
    }
}

fn rank(grade: EngineGrade) -> u8 {
    match grade {
        EngineGrade::Great => 0,
        EngineGrade::Ok => 1,
        EngineGrade::Poor => 2,
    }
}

fn duration(seconds: u32) -> String {
    if seconds < 60 {
        return format!("{seconds} s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes} min");
    }
    let hours = minutes / 60;
    if minutes.is_multiple_of(60) {
        format!("{hours} h")
    } else {
        format!("{hours} h {} min", minutes % 60)
    }
}

/// `1234567` as `1,234,567`, as the apps' number formatting shows it.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The summary of one stream, fed from the engine's events as they arrive.
#[derive(uniffi::Object)]
pub struct SessionSummary {
    inner: Mutex<Inner>,
}

#[uniffi::export]
impl SessionSummary {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self { inner: Mutex::new(Inner::default()) })
    }

    /// One 1 Hz stats report. Reports with no frame on screen are not added up.
    pub fn add_stats(&self, stats: EngineStats) {
        rp_sys::lock(&self.inner).add_stats(&stats);
    }

    /// The engine reported a reconnect. A Picture change passes `link_dropped: false`.
    pub fn restarted(&self, link_dropped: bool) {
        rp_sys::lock(&self.inner).restarted(link_dropped);
    }

    /// The engine's connection verdict. Only the worst one is kept.
    pub fn measured(&self, check: EngineNetCheck) {
        rp_sys::lock(&self.inner).measured(check);
    }

    /// "42 min · 31 ms average delay · 12 frames dropped"
    pub fn line(&self) -> String {
        rp_sys::lock(&self.inner).line()
    }

    /// The likely cause of a rough game in one sentence, `None` when it went well.
    pub fn cause(&self) -> Option<String> {
        rp_sys::lock(&self.inner).cause()
    }

    /// Whether the game ran long enough to be worth summing up.
    pub fn is_worth_showing(&self) -> bool {
        rp_sys::lock(&self.inner).is_worth_showing()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn second(rtt: f32, loss: f32, dropped: u64, lost: u64, fps: f32) -> EngineStats {
        EngineStats { rtt_ms: rtt, loss_pct: loss, frames_dropped: dropped, frames_lost_network: lost, fps_presented: fps, ..Default::default() }
    }

    fn at(rtt: f32, loss: f32, dropped: u64, lost: u64) -> EngineStats {
        second(rtt, loss, dropped, lost, 60.0)
    }

    fn game(seconds: u32, make: impl Fn(u32) -> EngineStats) -> Arc<SessionSummary> {
        let s = SessionSummary::new();
        for i in 0..seconds {
            s.add_stats(make(i));
        }
        s
    }

    fn check(grade: EngineGrade, fix: EngineFix, advice: &str) -> EngineNetCheck {
        EngineNetCheck { grade, fix, advice: advice.into(), rtt_ms: None, mtu: 0, loss_pct: 0.0, jitter_ms: 0.0 }
    }

    #[test]
    fn a_clean_game_says_how_long_it_ran_and_the_delay_with_no_cause() {
        let s = game(42 * 60, |_| at(31.0, 0.0, 0, 0));
        assert_eq!(s.line(), "42 min · 31 ms average delay · no frames dropped");
        assert_eq!(s.cause(), None);
    }

    /// Seconds before the first frame, or while the picture is gone, are not play time.
    #[test]
    fn seconds_without_a_picture_do_not_count() {
        let s = game(20, |i| second(20.0, 0.0, 0, 0, if i < 5 { 0.0 } else { 60.0 }));
        assert!(s.line().starts_with("15 s ·"), "{}", s.line());
    }

    #[test]
    fn a_short_game_is_not_worth_summing_up() {
        assert!(!game(MINIMUM_SECONDS - 1, |_| at(20.0, 0.0, 0, 0)).is_worth_showing());
        assert!(game(MINIMUM_SECONDS, |_| at(20.0, 0.0, 0, 0)).is_worth_showing());
    }

    /// The engine's counters run on through a reconnect (one pipeline per session): the drops
    /// from before it are counted once, not again.
    #[test]
    fn a_reconnect_does_not_count_earlier_drops_twice() {
        let s = SessionSummary::new();
        for (d, l) in [(0, 0), (2, 1), (5, 2)] {
            s.add_stats(at(20.0, 0.0, d, l));
        }
        s.restarted(true);
        for (d, l) in [(5, 2), (6, 3)] {
            s.add_stats(at(20.0, 0.0, d, l));
        }
        let inner = s.inner.lock().unwrap();
        assert_eq!(inner.frames_dropped, 6);
        assert_eq!(inner.frames_lost_network, 3);
        assert!(inner.line().ends_with("6 frames dropped · 1 reconnect"), "{}", inner.line());
    }

    /// Should a counter ever start again from zero, the drops before it still count.
    #[test]
    fn a_count_that_goes_down_keeps_the_earlier_drops() {
        let s = SessionSummary::new();
        for (d, l) in [(0, 0), (2, 1), (5, 2), (0, 0), (1, 0), (3, 1)] {
            s.add_stats(at(20.0, 0.0, d, l));
        }
        let inner = s.inner.lock().unwrap();
        assert_eq!(inner.frames_dropped, 8);
        assert_eq!(inner.frames_lost_network, 3);
    }

    /// A Picture change restarts the stream on purpose: no reconnect, and no blame on the network.
    #[test]
    fn a_picture_change_is_no_reconnect() {
        let s = game(60, |_| at(20.0, 0.0, 0, 0));
        s.restarted(false);
        assert_eq!(s.inner.lock().unwrap().reconnects, 0);
        assert_eq!(s.cause(), None);
    }

    #[test]
    fn a_dropped_link_without_loss_still_blames_the_network() {
        let s = game(60, |_| at(20.0, 0.0, 0, 0));
        s.restarted(true);
        assert_eq!(s.cause().as_deref(), Some("The connection dropped, so the network is the likely cause."));
    }

    /// The engine's own measurement names the fix better than a guess from the counters.
    #[test]
    fn a_measured_network_problem_is_the_cause() {
        let s = game(120, |i| at(20.0, if i % 10 == 0 { 5.0 } else { 0.0 }, u64::from(i), 0));
        s.measured(check(EngineGrade::Great, EngineFix::None, "Great: wired, 2 ms"));
        s.measured(check(EngineGrade::Poor, EngineFix::WifiBusy, "Wi-Fi is busy."));
        s.measured(check(EngineGrade::Ok, EngineFix::Uneven, "Uneven."));
        assert_eq!(s.inner.lock().unwrap().net_check.as_ref().unwrap().fix, EngineFix::WifiBusy);
        assert_eq!(s.cause().as_deref(), Some("Wi-Fi is busy."));
    }

    #[test]
    fn loss_without_a_verdict_blames_the_network() {
        let s = game(120, |i| at(20.0, if i % 10 == 0 { 5.0 } else { 0.0 }, 0, 0));
        assert_eq!(s.cause().as_deref(), Some("Data was lost on the way, so the network is the likely cause."));
    }

    #[test]
    fn drops_on_a_good_network_blame_this_device() {
        let s = game(120, |i| at(20.0, 0.0, u64::from(i / 10), 0));
        s.measured(check(EngineGrade::Great, EngineFix::None, "Great: wired, 2 ms"));
        assert_eq!(s.cause().as_deref(), Some("The network kept up, so the frames were dropped on this device."));
    }

    /// Frames lost on the network with loss under the lossy threshold are still the network's.
    #[test]
    fn frames_lost_on_the_network_under_low_loss_blame_the_network() {
        let s = game(120, |i| at(20.0, 0.5, u64::from(i / 10), u64::from(i / 20)));
        s.measured(check(EngineGrade::Great, EngineFix::None, "Great: wired, 2 ms"));
        let inner = s.inner.lock().unwrap();
        assert_eq!(inner.lossy_seconds, 0);
        assert_eq!(inner.frames_lost_network, 5);
        assert_eq!(inner.cause().as_deref(), Some("Frames were lost on the way, so the network is the likely cause."));
    }

    /// One dropped frame a minute goes unnoticed: no cause to name.
    #[test]
    fn a_few_drops_in_a_long_game_are_not_a_cause() {
        let s = game(600, |i| at(20.0, 0.0, if i >= 300 { 3 } else { 0 }, 0));
        assert_eq!(s.inner.lock().unwrap().frames_dropped, 3);
        assert_eq!(s.cause(), None);
    }
}
