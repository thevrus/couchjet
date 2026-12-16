//! Connection check: a verdict and one fix, from Senkusha's RTT/MTU and the first seconds
//! of the real stream (loss, frame-arrival jitter). See docs/feature-specs.md §2.
//! Thresholds are first guesses, to be tuned on real networks.

/// How the client reaches the network, as the platform shell reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Link {
    #[default]
    Unknown = 0,
    Wired = 1,
    WiFi = 2,
}

impl Link {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Link::Wired,
            2 => Link::WiFi,
            _ => Link::Unknown,
        }
    }
}

/// The latest [`Link`] the shell reported, readable from any thread without a lock.
#[derive(Default)]
pub(crate) struct LinkCell(std::sync::atomic::AtomicU8);

impl LinkCell {
    pub(crate) fn set(&self, link: Link) {
        self.0.store(link as u8, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn get(&self) -> Link {
        Link::from_u8(self.0.load(std::sync::atomic::Ordering::Relaxed))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grade {
    Great,
    Ok,
    Poor,
}

/// The one change that would help most, if any. `advice` says it in words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fix {
    /// Great, or good on a cable: nothing to do.
    None,
    /// Loss or uneven frames on Wi-Fi: move closer to the router or use 5 GHz.
    WifiBusy,
    /// Loss on a cable: check the cable and the router.
    DroppingData,
    /// Uneven frames on a cable: pause downloads on this network.
    Uneven,
    /// Slow round trip on Wi-Fi: use a cable.
    SlowOnWifi,
    /// Slow round trip on a cable: check the console is on the same home network.
    SlowNetwork,
    /// Good on Wi-Fi: a cable would make it steadier.
    UseCable,
    /// The stream goes through a VPN: turn it off. Outranks the rest, whatever the grade.
    TurnOffVpn,
}

/// Measured once per stream, from its first seconds; sent as [`crate::SessionEvent::NetCheck`].
#[derive(Debug, Clone, PartialEq)]
pub struct NetCheck {
    pub grade: Grade,
    pub fix: Fix,
    /// One plain sentence for the user, e.g. "Great: wired, 2 ms".
    pub advice: String,
    /// Round trip (Senkusha, else the heartbeat estimate); `None` if neither measured one.
    pub rtt_ms: Option<f32>,
    /// Stream MTU in use: min(in, out), 1454 without a probe.
    pub mtu: u32,
    pub loss_pct: f32,
    pub jitter_ms: f32,
    pub link: Link,
}

const GREAT_RTT_MS: f32 = 5.0;
const POOR_RTT_MS: f32 = 30.0;
const GREAT_LOSS_PCT: f32 = 0.5;
const POOR_LOSS_PCT: f32 = 2.0;
const GREAT_JITTER_MS: f32 = 3.0;
const POOR_JITTER_MS: f32 = 10.0;

const VPN_ADVICE: &str = "A VPN is carrying the stream: turn it off for less lag.";

pub fn verdict(rtt_ms: Option<f32>, mtu: u32, loss_pct: f32, jitter_ms: f32, link: Link) -> NetCheck {
    let rtt = rtt_ms.unwrap_or(0.0);
    let poor_loss = loss_pct > POOR_LOSS_PCT;
    let poor_jitter = jitter_ms > POOR_JITTER_MS;
    let poor_rtt = rtt > POOR_RTT_MS;
    let great = rtt <= GREAT_RTT_MS && loss_pct <= GREAT_LOSS_PCT && jitter_ms <= GREAT_JITTER_MS;
    let grade = if poor_loss || poor_jitter || poor_rtt {
        Grade::Poor
    } else if great {
        Grade::Great
    } else {
        Grade::Ok
    };
    let wifi = link == Link::WiFi;
    // The single most useful fix: loss hurts most, then jitter, then delay.
    let fix = match grade {
        Grade::Great => Fix::None,
        _ if (poor_loss || poor_jitter) && wifi => Fix::WifiBusy,
        _ if poor_loss => Fix::DroppingData,
        _ if poor_jitter => Fix::Uneven,
        _ if poor_rtt && wifi => Fix::SlowOnWifi,
        _ if poor_rtt => Fix::SlowNetwork,
        _ if wifi => Fix::UseCable,
        _ => Fix::None,
    };
    let advice = match fix {
        Fix::None if grade == Grade::Great => {
            let ms = rtt_ms.map(|r| format!(", {} ms", r.round().max(1.0) as u32)).unwrap_or_default();
            match link {
                Link::Wired => format!("Great: wired{ms}"),
                Link::WiFi => format!("Great: Wi-Fi{ms}"),
                Link::Unknown => format!("Great connection{ms}"),
            }
        }
        Fix::None => "Good connection.".into(),
        Fix::WifiBusy => "Wi-Fi is busy: move closer to the router or use 5 GHz.".into(),
        Fix::DroppingData => "The network is dropping data: check the cable and the router.".into(),
        Fix::Uneven => "The connection is uneven: pause downloads on this network.".into(),
        Fix::SlowOnWifi => "The console is slow to answer: use a cable for the console or this device.".into(),
        Fix::SlowNetwork => "The console is slow to answer: check that it's on the same home network.".into(),
        Fix::UseCable => "Good. A cable would make it steadier.".into(),
        Fix::TurnOffVpn => VPN_ADVICE.into(),
    };
    NetCheck { grade, fix, advice, rtt_ms, mtu, loss_pct, jitter_ms, link }
}

impl NetCheck {
    /// The stream's route goes through a VPN (`rp_net::tunnel_interface`): that is the fix to
    /// name, since the tunnel adds delay and loss of its own. The grade stays as measured.
    pub(crate) fn through_vpn(self) -> Self {
        NetCheck { fix: Fix::TurnOffVpn, advice: VPN_ADVICE.into(), ..self }
    }
}

/// After the first frame: skip this long (the IDR burst), then measure for `CHECK_WINDOW_US`.
const CHECK_SKIP_US: u64 = 1_000_000;
const CHECK_WINDOW_US: u64 = 5_000_000;

/// One stream's measurement for its verdict: frame jitter and the loss over the window. Fed
/// from the rx thread with the stream's clock; answers once.
pub(crate) struct Window {
    from_us: Option<u64>,
    /// (lost, received) totals when the window opened.
    base: Option<(u64, u64)>,
    jitter: Jitter,
    done: bool,
}

impl Window {
    pub(crate) fn new(fps: u32) -> Self {
        Self { from_us: None, base: None, jitter: Jitter::new(fps), done: false }
    }

    /// A video frame completed at `now_us`.
    pub(crate) fn frame(&mut self, now_us: u64) {
        match self.from_us {
            None => self.from_us = Some(now_us + CHECK_SKIP_US),
            Some(from) if now_us >= from => self.jitter.frame(now_us),
            Some(_) => {}
        }
    }

    /// With the stream's cumulative lost/received counts: (loss %, jitter ms) once the window
    /// has run, then never again.
    pub(crate) fn poll(&mut self, now_us: u64, lost: u64, received: u64) -> Option<(f32, f32)> {
        let from = self.from_us.filter(|&f| !self.done && now_us >= f)?;
        let (base_lost, base_recv) = *self.base.get_or_insert((lost, received));
        if now_us < from + CHECK_WINDOW_US {
            return None;
        }
        self.done = true;
        let (l, r) = (lost - base_lost, received - base_recv);
        let loss = if l + r > 0 { l as f32 * 100.0 / (l + r) as f32 } else { 0.0 };
        Some((loss, self.jitter.ms()))
    }
}

/// Frame-arrival jitter: mean absolute deviation of completion intervals from the nominal
/// frame interval. No allocation; fed from the rx thread.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Jitter {
    nominal_us: u64,
    last_us: Option<u64>,
    sum_dev_us: u64,
    n: u64,
}

impl Jitter {
    pub fn new(fps: u32) -> Self {
        Self { nominal_us: 1_000_000 / u64::from(fps.max(1)), last_us: None, sum_dev_us: 0, n: 0 }
    }

    pub fn frame(&mut self, now_us: u64) {
        if let Some(last) = self.last_us {
            let gap = now_us.saturating_sub(last);
            // A skipped frame is loss, not jitter: compare with the nearest whole interval.
            let k = ((gap + self.nominal_us / 2) / self.nominal_us).max(1);
            self.sum_dev_us += gap.abs_diff(k * self.nominal_us);
            self.n += 1;
        }
        self.last_us = Some(now_us);
    }

    pub fn ms(&self) -> f32 {
        if self.n == 0 { 0.0 } else { self.sum_dev_us as f32 / self.n as f32 / 1000.0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vpn_is_the_fix_even_on_a_great_link() {
        let v = verdict(Some(1.6), 1454, 0.0, 0.8, Link::Wired).through_vpn();
        assert_eq!((v.grade, v.fix), (Grade::Great, Fix::TurnOffVpn));
        assert!(v.advice.contains("VPN"), "{}", v.advice);
        let v = verdict(Some(4.0), 1454, 3.5, 2.0, Link::WiFi).through_vpn();
        assert_eq!((v.grade, v.fix), (Grade::Poor, Fix::TurnOffVpn));
    }

    #[test]
    fn great_wired_names_link_and_rtt() {
        let v = verdict(Some(1.6), 1454, 0.0, 0.8, Link::Wired);
        assert_eq!((v.grade, v.advice.as_str()), (Grade::Great, "Great: wired, 2 ms"));
    }

    #[test]
    fn busy_wifi_gets_the_wifi_fix() {
        let v = verdict(Some(4.0), 1454, 3.5, 2.0, Link::WiFi);
        assert_eq!(v.grade, Grade::Poor);
        assert!(v.advice.starts_with("Wi-Fi is busy"), "{}", v.advice);
    }

    #[test]
    fn loss_outranks_delay_on_a_cable() {
        let v = verdict(Some(40.0), 1454, 5.0, 1.0, Link::Wired);
        assert!(v.advice.contains("dropping data"), "{}", v.advice);
    }

    #[test]
    fn middling_wifi_is_ok_and_suggests_a_cable() {
        let v = verdict(Some(8.0), 1454, 0.2, 4.0, Link::WiFi);
        assert_eq!((v.grade, v.advice.as_str()), (Grade::Ok, "Good. A cable would make it steadier."));
    }

    #[test]
    fn middling_wired_is_good_connection_with_nothing_to_fix() {
        let v = verdict(Some(8.0), 1454, 0.2, 4.0, Link::Wired);
        assert_eq!((v.grade, v.fix, v.advice.as_str()), (Grade::Ok, Fix::None, "Good connection."));
    }

    #[test]
    fn each_fix_kind_matches_its_advice() {
        let cases = [
            (verdict(Some(1.0), 1454, 0.0, 0.5, Link::WiFi), Fix::None, "Great: Wi-Fi"),
            (verdict(Some(4.0), 1454, 3.5, 2.0, Link::WiFi), Fix::WifiBusy, "Wi-Fi is busy"),
            (verdict(Some(4.0), 1454, 0.0, 12.0, Link::WiFi), Fix::WifiBusy, "Wi-Fi is busy"),
            (verdict(Some(4.0), 1454, 3.5, 2.0, Link::Wired), Fix::DroppingData, "The network is dropping"),
            (verdict(Some(4.0), 1454, 0.0, 12.0, Link::Unknown), Fix::Uneven, "The connection is uneven"),
            (verdict(Some(40.0), 1454, 0.0, 1.0, Link::WiFi), Fix::SlowOnWifi, "The console is slow to answer: use a cable"),
            (verdict(Some(40.0), 1454, 0.0, 1.0, Link::Wired), Fix::SlowNetwork, "The console is slow to answer: check"),
            (verdict(Some(8.0), 1454, 0.2, 4.0, Link::WiFi), Fix::UseCable, "Good. A cable"),
        ];
        for (v, fix, start) in cases {
            assert_eq!(v.fix, fix, "{}", v.advice);
            assert!(v.advice.starts_with(start), "{fix:?}: {}", v.advice);
        }
    }

    #[test]
    fn the_window_skips_the_first_second_then_measures_five() {
        let mut w = Window::new(60);
        assert_eq!(w.poll(500_000, 0, 0), None, "no frame yet");
        w.frame(1_000_000);
        // Frames and counters before the window opens (the IDR burst) do not count.
        w.frame(1_100_000);
        w.frame(1_500_000);
        assert_eq!(w.poll(1_500_000, 40, 80), None);
        // Opens at 2 s: the base is taken at the first poll inside it.
        assert_eq!(w.poll(2_000_000, 50, 100), None);
        for i in 0..300u64 {
            w.frame(2_000_000 + i * 16_666);
        }
        assert_eq!(w.poll(6_900_000, 60, 1_090), None, "window still open");
        let (loss, jitter) = w.poll(7_000_000, 60, 1_090).expect("measured");
        assert!((loss - 1.0).abs() < 0.01, "{loss}");
        assert!(jitter < 0.01, "{jitter}");
        assert_eq!(w.poll(8_000_000, 60, 2_000), None, "once per stream");
    }

    #[test]
    fn jitter_ignores_skipped_frames_but_sees_uneven_ones() {
        let mut j = Jitter::new(60); // 16 666 us
        for t in [0, 16_666, 33_333, 66_666, 83_333] {
            j.frame(t); // one frame missing, otherwise perfect
        }
        assert!(j.ms() < 0.01, "{}", j.ms());
        let mut j = Jitter::new(60);
        for t in [0, 10_000, 33_333, 40_000, 66_666] {
            j.frame(t);
        }
        assert!(j.ms() > 5.0, "{}", j.ms());
    }
}
