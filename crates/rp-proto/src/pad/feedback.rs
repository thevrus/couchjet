//! Controller feedback the console sends during a stream: rumble (DATA type 7) and DualSense
//! adaptive-trigger effects (DATA type 11).
//!
//! The console sends trigger effects in the DualSense's own HID format, `[mode][p0..p9]` per
//! trigger; those bytes can go to the pad untouched.
//! Apple's `GCDualSenseAdaptiveTrigger` only takes high-level modes, so [`RawTrigger::decode`]
//! turns the HID bytes into one. Mode encodings are the DualSense HID
//! trigger effect types.

/// DualSense adaptive triggers have 10 discrete positions (`GCDualSenseAdaptiveTriggerDiscretePositionCount`).
pub const ZONES: usize = 10;

/// Rumble motor levels, 0..=255 each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rumble {
    /// Low-frequency (large) motor.
    pub left: u8,
    /// High-frequency (small) motor.
    pub right: u8,
}

impl Rumble {
    /// DATA type 7 payload: `[unknown, left, right, ..]`.
    pub fn parse(payload: &[u8]) -> Option<Self> {
        match payload {
            [_, left, right, ..] => Some(Self { left: *left, right: *right }),
            _ => None,
        }
    }

    /// Levels as 0...1, the range Core Haptics intensity takes.
    pub fn levels(self) -> (f32, f32) {
        (f32::from(self.left) / 255.0, f32::from(self.right) / 255.0)
    }
}

/// One trigger's effect as the DualSense output report carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RawTrigger {
    pub mode: u8,
    pub params: [u8; 10],
}

/// DATA type 11 payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TriggerEffects {
    pub left: RawTrigger,
    pub right: RawTrigger,
}

impl TriggerEffects {
    /// `[unknown, mode_left, mode_right, _, _, left p0..p9, right p0..p9]`, 25 bytes minimum.
    pub fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() < 25 {
            return None;
        }
        let params = |at: usize| -> [u8; 10] { payload[at..at + 10].try_into().expect("10 bytes") };
        Some(Self {
            left: RawTrigger { mode: payload[1], params: params(5) },
            right: RawTrigger { mode: payload[2], params: params(15) },
        })
    }
}

/// An effect in the shape `GCDualSenseAdaptiveTrigger` accepts. Positions, strengths,
/// amplitudes and frequency are all normalized to 0...1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TriggerEffect {
    Off,
    /// `setModeFeedback(startPosition:resistiveStrength:)`
    Feedback { start: f32, strength: f32 },
    /// `setModeFeedback(resistiveStrengths:)`, one strength per zone.
    FeedbackZones([f32; ZONES]),
    /// `setModeWeapon(startPosition:endPosition:resistiveStrength:)`; `end > start`.
    Weapon { start: f32, end: f32, strength: f32 },
    /// `setModeVibration(startPosition:amplitude:frequency:)`
    Vibration { start: f32, amplitude: f32, frequency: f32 },
    /// `setModeVibration(amplitudes:frequency:)`, one amplitude per zone.
    VibrationZones { amplitudes: [f32; ZONES], frequency: f32 },
}

/// HID mode bytes.
mod mode {
    pub const SIMPLE_FEEDBACK: u8 = 0x01;
    pub const SIMPLE_WEAPON: u8 = 0x02;
    pub const OFF: u8 = 0x05;
    pub const SIMPLE_VIBRATION: u8 = 0x06;
    pub const LIMITED_FEEDBACK: u8 = 0x11;
    pub const LIMITED_WEAPON: u8 = 0x12;
    pub const FEEDBACK: u8 = 0x21;
    pub const BOW: u8 = 0x22;
    pub const GALLOPING: u8 = 0x23;
    pub const WEAPON: u8 = 0x25;
    pub const VIBRATION: u8 = 0x26;
    pub const MACHINE: u8 = 0x27;
}

fn zone_pos(zone: u32) -> f32 {
    zone as f32 / (ZONES - 1) as f32
}

fn byte(v: u8) -> f32 {
    f32::from(v) / 255.0
}

/// 3-bit stored value `strength - 1` back to 1/8..=1.
fn level3(v: u32) -> f32 {
    ((v & 7) + 1) as f32 / 8.0
}

/// Lowest and highest set zone in a 10-bit mask.
fn span(mask: u16) -> Option<(u32, u32)> {
    let mask = mask & 0x3ff;
    if mask == 0 {
        return None;
    }
    Some((mask.trailing_zeros(), 15 - mask.leading_zeros()))
}

/// Per-zone 3-bit levels for active zones; inactive zones are 0.
fn zones(mask: u16, packed: u32) -> [f32; ZONES] {
    let mut out = [0.0; ZONES];
    for (i, z) in out.iter_mut().enumerate() {
        if mask & (1 << i) != 0 {
            *z = level3(packed >> (3 * i));
        }
    }
    out
}

/// `Some((start zone, level))` when the zones are one constant run reaching the last zone,
/// which the single-position Apple call expresses exactly.
fn uniform_tail(z: &[f32; ZONES]) -> Option<(u32, f32)> {
    let first = z.iter().position(|&v| v > 0.0)?;
    let level = z[first];
    z[first..].iter().all(|&v| v == level).then_some((first as u32, level))
}

fn weapon(start: f32, end: f32, strength: f32) -> TriggerEffect {
    if strength <= 0.0 || end <= start {
        return TriggerEffect::Off;
    }
    TriggerEffect::Weapon { start, end, strength }
}

impl RawTrigger {
    /// Maps the HID effect onto the closest Apple mode. Bow, galloping and machine have no Apple
    /// equivalent and are approximated (bow as weapon, the other two as vibration). Unknown modes
    /// release the trigger rather than guess.
    pub fn decode(&self) -> TriggerEffect {
        let p = &self.params;
        let mask = u16::from_le_bytes([p[0], p[1]]);
        let packed = u32::from_le_bytes([p[2], p[3], p[4], p[5]]);
        match self.mode {
            mode::FEEDBACK => {
                let z = zones(mask, packed);
                match uniform_tail(&z) {
                    None => TriggerEffect::Off,
                    Some((start, strength)) => TriggerEffect::Feedback { start: zone_pos(start), strength },
                }
                .or_zones(z, TriggerEffect::FeedbackZones)
            }
            mode::VIBRATION => {
                let frequency = byte(p[8]);
                let z = zones(mask, packed);
                if frequency == 0.0 {
                    return TriggerEffect::Off;
                }
                match uniform_tail(&z) {
                    None => TriggerEffect::Off,
                    Some((start, amplitude)) => {
                        TriggerEffect::Vibration { start: zone_pos(start), amplitude, frequency }
                    }
                }
                .or_zones(z, |amplitudes| TriggerEffect::VibrationZones { amplitudes, frequency })
            }
            mode::WEAPON => match span(mask) {
                Some((a, b)) => weapon(zone_pos(a), zone_pos(b), level3(u32::from(p[2]))),
                None => TriggerEffect::Off,
            },
            mode::BOW => match span(mask) {
                Some((a, b)) => weapon(zone_pos(a), zone_pos(b), level3(packed)),
                None => TriggerEffect::Off,
            },
            mode::GALLOPING | mode::MACHINE => {
                let frequency = byte(p[3]);
                // Machine stores amplitude A raw (0..=7); galloping has no amplitude.
                let amplitude = if self.mode == mode::MACHINE { (packed & 7) as f32 / 7.0 } else { 0.5 };
                match span(mask) {
                    Some((a, _)) if frequency > 0.0 && amplitude > 0.0 => {
                        TriggerEffect::Vibration { start: zone_pos(a), amplitude, frequency }
                    }
                    _ => TriggerEffect::Off,
                }
            }
            mode::SIMPLE_FEEDBACK if p[1] > 0 => TriggerEffect::Feedback { start: byte(p[0]), strength: byte(p[1]) },
            mode::SIMPLE_WEAPON => weapon(byte(p[0]), byte(p[1]), byte(p[2])),
            // Byte order differs from the other modes: frequency, amplitude, position.
            mode::SIMPLE_VIBRATION if p[0] > 0 && p[1] > 0 => {
                TriggerEffect::Vibration { start: byte(p[2]), amplitude: byte(p[1]), frequency: byte(p[0]) }
            }
            // Limited modes cap strength at 10.
            mode::LIMITED_FEEDBACK if p[1] > 0 => {
                TriggerEffect::Feedback { start: byte(p[0]), strength: (f32::from(p[1]) / 10.0).min(1.0) }
            }
            mode::LIMITED_WEAPON => weapon(byte(p[0]), byte(p[1]), (f32::from(p[2]) / 10.0).min(1.0)),
            mode::OFF => TriggerEffect::Off,
            _ => TriggerEffect::Off,
        }
    }
}

trait OrZones {
    /// Keeps a single-position effect if it describes the zones exactly; otherwise uses the
    /// per-zone form, unless every zone is off.
    fn or_zones(self, z: [f32; ZONES], positional: impl FnOnce([f32; ZONES]) -> TriggerEffect) -> TriggerEffect;
}

impl OrZones for TriggerEffect {
    fn or_zones(self, z: [f32; ZONES], positional: impl FnOnce([f32; ZONES]) -> TriggerEffect) -> TriggerEffect {
        if self != TriggerEffect::Off || z.iter().all(|&v| v == 0.0) { self } else { positional(z) }
    }
}

/// Turns DualSense haptics audio into [`Rumble`] for pads without an audio
/// haptics path. With DualSense features on, PS5 games send vibration only this way: AV frames
/// flagged haptics, s16le stereo PCM at 3 kHz, 120 B (10 ms) each.
///
/// Per frame, each channel's strength is `mean(|sample|) * 2` (u16 scale), 0 at or below
/// [`HAPTIC_MIN_STRENGTH`], then raised to at least 512; the frame's strength is the larger
/// channel. Every [`HAPTIC_FRAMES_PER_RUMBLE`] frames (30 ms) the mean becomes one rumble on both
/// motors (`SetHapticRumble(s, s)`), sent while non-zero plus one zero after.
#[derive(Debug, Default)]
pub struct HapticsRumble {
    sum: u32,
    frames: u32,
    on: bool,
    last_frame_us: Option<u64>,
}

/// `HAPTIC_RUMBLE_MIN_STRENGTH`.
pub const HAPTIC_MIN_STRENGTH: u32 = 100;
/// `RUMBLE_HAPTICS_PACKETS_PER_RUMBLE`: frames averaged into one rumble.
pub const HAPTIC_FRAMES_PER_RUMBLE: u32 = 3;
/// With no haptics frame for this long, a running rumble is stopped (a 30 ms timer would
/// average empty slots to zero).
pub const HAPTIC_IDLE_US: u64 = 60_000;

impl HapticsRumble {
    pub fn new() -> Self {
        Self::default()
    }

    /// One haptics frame. Returns a rumble to apply every [`HAPTIC_FRAMES_PER_RUMBLE`] frames
    /// while there is vibration, plus the zero that ends it. Malformed frames are ignored.
    pub fn push(&mut self, now_us: u64, pcm: &[u8]) -> Option<Rumble> {
        if pcm.is_empty() || !pcm.len().is_multiple_of(4) {
            return None;
        }
        self.last_frame_us = Some(now_us);
        self.sum += frame_strength(pcm);
        self.frames += 1;
        if self.frames < HAPTIC_FRAMES_PER_RUMBLE {
            return None;
        }
        let strength = self.sum / HAPTIC_FRAMES_PER_RUMBLE;
        (self.sum, self.frames) = (0, 0);
        self.emit(strength)
    }

    /// Call regularly (any packet will do): stops a running rumble once haptics frames stop.
    pub fn tick(&mut self, now_us: u64) -> Option<Rumble> {
        let idle = self.last_frame_us.is_some_and(|t| now_us.saturating_sub(t) >= HAPTIC_IDLE_US);
        if !(self.on && idle) {
            return None;
        }
        (self.sum, self.frames) = (0, 0);
        self.emit(0)
    }

    fn emit(&mut self, strength: u32) -> Option<Rumble> {
        if strength == 0 && !self.on {
            return None;
        }
        self.on = strength > 0;
        // The DualSense takes the high byte.
        let v = (strength.min(u32::from(u16::MAX)) >> 8) as u8;
        Some(Rumble { left: v, right: v })
    }
}

fn frame_strength(pcm: &[u8]) -> u32 {
    let n = (pcm.len() / 4) as u32;
    let (mut l, mut r) = (0u32, 0u32);
    for s in pcm.as_chunks::<4>().0 {
        l += u32::from(i16::from_le_bytes([s[0], s[1]]).unsigned_abs()) * 2;
        r += u32::from(i16::from_le_bytes([s[2], s[3]]).unsigned_abs()) * 2;
    }
    let ch = |sum: u32| {
        let v = sum / n;
        if v <= HAPTIC_MIN_STRENGTH { 0 } else { v.clamp(1 << 9, u32::from(u16::MAX)) }
    };
    ch(l).max(ch(r))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(amp: i16) -> Vec<u8> {
        (0..30).flat_map(|_| [amp.to_le_bytes(), (-amp).to_le_bytes()].concat()).collect()
    }

    #[test]
    fn haptics_rumble_every_three_frames_then_one_zero() {
        let mut h = HapticsRumble::new();
        assert_eq!(h.push(0, &pcm(8000)), None);
        assert_eq!(h.push(10_000, &pcm(8000)), None);
        // mean |8000| * 2 = 16000 -> 16000 >> 8 = 62
        assert_eq!(h.push(20_000, &pcm(8000)), Some(Rumble { left: 62, right: 62 }));
        for t in [30_000, 40_000] {
            assert_eq!(h.push(t, &pcm(0)), None);
        }
        assert_eq!(h.push(50_000, &pcm(0)), Some(Rumble { left: 0, right: 0 }));
        for t in [60_000, 70_000, 80_000] {
            assert_eq!(h.push(t, &pcm(0)), None, "silence after the stop sends nothing");
        }
    }

    #[test]
    fn haptics_quiet_noise_is_ignored_and_weak_is_raised() {
        let mut h = HapticsRumble::new();
        for t in 0..3 {
            assert_eq!(h.push(t, &pcm(50)), None, "<= min strength is silence");
        }
        let mut h = HapticsRumble::new();
        let mut r = None;
        for t in 0..3 {
            r = h.push(t, &pcm(60)); // 120 > 100, raised to 512
        }
        assert_eq!(r, Some(Rumble { left: 2, right: 2 }));
    }

    #[test]
    fn haptics_stop_when_frames_stop() {
        let mut h = HapticsRumble::new();
        for t in [0, 10_000, 20_000] {
            h.push(t, &pcm(20000));
        }
        assert_eq!(h.tick(50_000), None);
        assert_eq!(h.tick(20_000 + HAPTIC_IDLE_US), Some(Rumble { left: 0, right: 0 }));
        assert_eq!(h.tick(200_000), None);
    }

    #[test]
    fn haptics_bad_sizes_are_ignored() {
        let mut h = HapticsRumble::new();
        assert_eq!(h.push(0, &[]), None);
        assert_eq!(h.push(0, &[1, 2, 3]), None);
        assert_eq!(h.frames, 0);
    }

    /// Builders encode the HID bytes independently so the tests check decode against the encoder.
    fn feedback(position: u32, strength: u32) -> RawTrigger {
        let (mut active, mut force) = (0u16, 0u32);
        for i in position..10 {
            active |= 1 << i;
            force |= ((strength - 1) & 7) << (3 * i);
        }
        raw(mode::FEEDBACK, active, force, 0)
    }

    fn raw(mode: u8, mask: u16, packed: u32, p8: u8) -> RawTrigger {
        let mut params = [0u8; 10];
        params[..2].copy_from_slice(&mask.to_le_bytes());
        params[2..6].copy_from_slice(&packed.to_le_bytes());
        params[8] = p8;
        RawTrigger { mode, params }
    }

    #[test]
    fn parses_rumble() {
        assert_eq!(Rumble::parse(&[0, 0x80, 0xff]), Some(Rumble { left: 0x80, right: 0xff }));
        assert_eq!(Rumble::parse(&[0, 1]), None);
        assert_eq!(Rumble { left: 255, right: 0 }.levels(), (1.0, 0.0));
    }

    #[test]
    fn parses_trigger_payload() {
        let mut buf = [0u8; 25];
        buf[1] = mode::WEAPON;
        buf[2] = mode::OFF;
        buf[5] = 0xaa;
        buf[14] = 0xbb;
        buf[15] = 0xcc;
        buf[24] = 0xdd;
        let t = TriggerEffects::parse(&buf).unwrap();
        assert_eq!((t.left.mode, t.left.params[0], t.left.params[9]), (mode::WEAPON, 0xaa, 0xbb));
        assert_eq!((t.right.mode, t.right.params[0], t.right.params[9]), (mode::OFF, 0xcc, 0xdd));
        assert_eq!(TriggerEffects::parse(&buf[..24]), None);
    }

    #[test]
    fn off_modes() {
        assert_eq!(RawTrigger { mode: mode::OFF, params: [0; 10] }.decode(), TriggerEffect::Off);
        assert_eq!(RawTrigger::default().decode(), TriggerEffect::Off);
        assert_eq!(RawTrigger { mode: 0xfe, params: [0xff; 10] }.decode(), TriggerEffect::Off);
    }

    #[test]
    fn feedback_from_zone_three() {
        assert_eq!(feedback(3, 8).decode(), TriggerEffect::Feedback { start: 3.0 / 9.0, strength: 1.0 });
        assert_eq!(feedback(0, 1).decode(), TriggerEffect::Feedback { start: 0.0, strength: 0.125 });
    }

    #[test]
    fn uneven_feedback_uses_zones() {
        // Zones 2 and 5 only: strength 4 and 8.
        let t = raw(mode::FEEDBACK, (1 << 2) | (1 << 5), (3 << 6) | (7 << 15), 0);
        let mut want = [0.0; ZONES];
        want[2] = 0.5;
        want[5] = 1.0;
        assert_eq!(t.decode(), TriggerEffect::FeedbackZones(want));
    }

    #[test]
    fn weapon_zones() {
        // Weapon(start 2, end 6, strength 5) -> mask (1<<2)|(1<<6), p2 = 4.
        let t = raw(mode::WEAPON, (1 << 2) | (1 << 6), 4, 0);
        assert_eq!(t.decode(), TriggerEffect::Weapon { start: 2.0 / 9.0, end: 6.0 / 9.0, strength: 5.0 / 8.0 });
        assert_eq!(raw(mode::WEAPON, 1 << 4, 4, 0).decode(), TriggerEffect::Off, "needs two zones");
    }

    #[test]
    fn vibration_frequency_in_p8() {
        let mut amps = 0u32;
        for i in 4..10 {
            amps |= 5 << (3 * i);
        }
        let t = raw(mode::VIBRATION, 0x3f0, amps, 51);
        assert_eq!(
            t.decode(),
            TriggerEffect::Vibration { start: 4.0 / 9.0, amplitude: 0.75, frequency: 0.2 }
        );
        assert_eq!(raw(mode::VIBRATION, 0x3f0, amps, 0).decode(), TriggerEffect::Off);
    }

    #[test]
    fn simple_modes_use_byte_scale() {
        let mut p = [0u8; 10];
        p[..3].copy_from_slice(&[0x20, 0xa0, 0xff]);
        assert_eq!(
            RawTrigger { mode: mode::SIMPLE_WEAPON, params: p }.decode(),
            TriggerEffect::Weapon { start: byte(0x20), end: byte(0xa0), strength: 1.0 }
        );
        // Simple vibration order: frequency, amplitude, position.
        p[..3].copy_from_slice(&[10, 200, 0x55]);
        assert_eq!(
            RawTrigger { mode: mode::SIMPLE_VIBRATION, params: p }.decode(),
            TriggerEffect::Vibration { start: byte(0x55), amplitude: byte(200), frequency: byte(10) }
        );
        p[..3].copy_from_slice(&[0x10, 5, 0]);
        assert_eq!(
            RawTrigger { mode: mode::LIMITED_FEEDBACK, params: p }.decode(),
            TriggerEffect::Feedback { start: byte(0x10), strength: 0.5 }
        );
    }

    #[test]
    fn bow_becomes_weapon() {
        let t = raw(mode::BOW, (1 << 1) | (1 << 7), 2 | (3 << 3), 0);
        assert_eq!(t.decode(), TriggerEffect::Weapon { start: 1.0 / 9.0, end: 7.0 / 9.0, strength: 3.0 / 8.0 });
    }
}
