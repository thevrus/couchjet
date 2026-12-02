//! The policy's rules one by one, and the trace model: a discrete-event run of the
//! executor on a synthetic clock, pinned per trace before and after each behaviour PR.

use super::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

/// `pace::{REAL_WAIT, GENERATED_WAIT, EXTRA}`: frames from the framegen show thread.
const FG_REAL_HOLD: u32 = 6_000;
const FG_GENERATED_HOLD: u32 = 3_000;
const FG_EXTRA: u32 = 1;
/// What the decode callback passes as `hold_us` (ignored for a real frame).
const DIRECT_HOLD: u32 = 0;

fn frame(id: u64) -> Event {
    Event::Frame {
        id: FrameId(id),
        kind: Kind::Real,
        hold_us: DIRECT_HOLD,
        extra: 0,
    }
}

fn generated(id: u64, hold_us: u32) -> Event {
    Event::Frame {
        id: FrameId(id),
        kind: Kind::Generated,
        hold_us,
        extra: 0,
    }
}

fn asked(id: u64, took_us: u64, got: bool) -> Event {
    Event::Asked {
        id: FrameId(id),
        took_us,
        got,
    }
}

fn draw_of(id: u64) -> Decision {
    Decision::Draw { id: FrameId(id) }
}

/// A policy past settling, for the rules that hold once a frame has reached the glass.
fn settled(depth: usize) -> PresentPolicy {
    let p = PresentPolicy::new(depth);
    assert!(
        !p.snapshot().settling,
        "a new policy is open until Configure"
    );
    p
}

/// Draws frame `id` at `now` with a quick `nextDrawable`; its claim stays until `Shown`.
/// Returns what `Drawn` answered.
fn draw(p: &mut PresentPolicy, now: Us, id: u64) -> Step {
    assert_eq!(p.step(now, frame(id)).decision, draw_of(id));
    assert_eq!(p.step(now, asked(id, 50, true)).decision, draw_of(id));
    p.step(now, Event::Drawn { id: FrameId(id) })
}

// ---- the gate rules (unchanged since the `present.rs` and `ledger.rs` tests) ----

#[test]
fn a_slow_call_closes_the_layer_until_a_shown_drawable_or_a_probe_reopens_it() {
    let mut p = settled(3);
    assert_eq!(p.step(0, frame(0)).decision, draw_of(0));
    let slow = p.step(0, asked(0, 20_001, true));
    assert_eq!(
        (slow.decision, slow.kick),
        (draw_of(0), true),
        "drawn all the same"
    );
    p.step(0, Event::Drawn { id: FrameId(0) });
    assert!(p.snapshot().slow);
    assert_eq!(
        p.wake_at(),
        Some(RECOVERY_PROBE_US),
        "the probe is due then"
    );
    assert_eq!(
        p.step(RECOVERY_PROBE_US - 1, Event::Poll).decision,
        Decision::Idle
    );
    assert_eq!(
        p.step(RECOVERY_PROBE_US, Event::Poll).decision,
        Decision::Probe
    );
    assert_eq!(p.wake_at(), None, "one probe at a time");
    // No timed re-open: a frame long after is still given up.
    let stuck = p.step(10_000_000, frame(1));
    assert_eq!(stuck.decision, Decision::Skip(Skip::LayerStuck));
    p.step(10_000_000, Event::Probed { got: false });
    assert_eq!(
        p.wake_at(),
        Some(10_000_000 + RECOVERY_PROBE_US),
        "probe again"
    );
    assert_eq!(p.step(10_500_000, Event::Poll).decision, Decision::Probe);
    p.step(10_500_000, Event::Probed { got: true });
    assert_eq!(p.wake_at(), None, "re-opened");
    let want = Snapshot {
        hidden: false,
        slow: false,
        settling: false,
        probes: 2,
        recoveries: 1,
    };
    assert_eq!(p.snapshot(), want);
    // A probe that finishes after something else re-opened the layer is no recovery.
    p.step(10_600_000, frame(2));
    p.step(10_600_000, asked(2, 30_000, true));
    p.step(10_600_000, Event::Configure);
    p.step(10_600_000, Event::Probed { got: true });
    let configured = Snapshot {
        probes: 3,
        settling: true,
        ..want
    };
    assert_eq!(p.snapshot(), configured);
}

#[test]
fn no_probe_while_hidden_and_none_after_a_fresh_try() {
    let mut p = settled(3);
    p.step(0, frame(0));
    p.step(0, asked(0, 30_000, true));
    p.step(0, Event::Hidden);
    assert_eq!(p.wake_at(), None);
    assert_eq!(
        p.step(RECOVERY_PROBE_US, Event::Poll).decision,
        Decision::Idle
    );
    p.step(RECOVERY_PROBE_US, Event::Visible { hold_kept: None });
    assert!(!p.snapshot().slow, "Visible gives the layer a fresh try");
    assert_eq!(
        p.step(2 * RECOVERY_PROBE_US, Event::Poll).decision,
        Decision::Idle
    );
    assert_eq!(p.snapshot().probes, 0);
}

#[test]
fn the_slow_limit_itself_is_fine_and_a_shown_drawable_reopens_a_slow_layer() {
    let mut p = settled(3);
    p.step(0, frame(0));
    p.step(0, asked(0, 20_000, true));
    p.step(0, Event::Drawn { id: FrameId(0) });
    assert!(!p.snapshot().slow);
    assert_eq!(p.wake_at(), None, "no probe");
    p.step(0, frame(1));
    p.step(0, asked(1, 20_001, false));
    assert!(p.snapshot().slow);
    p.step(5, Event::Shown { presented: true });
    assert!(!p.snapshot().slow);
    p.step(5, Event::Shown { presented: false });
    p.step(6, frame(2));
    p.step(6, asked(2, 20_001, false));
    p.step(7, Event::Shown { presented: false });
    assert!(!p.snapshot().slow, "a skipped drawable re-opens it too");
    p.step(8, frame(3));
    p.step(8, asked(3, 20_001, false));
    p.step(9, Event::Visible { hold_kept: None });
    assert!(!p.snapshot().slow, "Visible gives the layer a fresh try");
}

#[test]
fn a_refusal_closes_the_layer_until_its_retry_time_or_a_shown_drawable() {
    let mut p = settled(3);
    p.step(10, frame(0));
    let refused = p.step(10, asked(0, 5, false));
    assert_eq!(refused.decision, Decision::Skip(Skip::LayerRefused));
    assert!(!p.snapshot().slow, "a refusal is not a slow call");
    assert_eq!(p.wake_at(), None, "and needs no probe");
    assert_eq!(
        p.step(250_009, frame(1)).decision,
        Decision::Skip(Skip::LayerStuck)
    );
    assert_eq!(
        p.step(250_010, frame(2)).decision,
        draw_of(2),
        "time for one try"
    );
    p.step(250_010, asked(2, 5, false));
    assert_eq!(
        p.step(300_000, frame(3)).decision,
        Decision::Skip(Skip::LayerStuck)
    );
    p.step(300_000, Event::Shown { presented: true });
    assert_eq!(
        p.step(300_001, frame(4)).decision,
        draw_of(4),
        "shown clears it"
    );
}

#[test]
fn a_generated_frame_is_only_ever_generated_late() {
    let mut p = settled(2);
    assert_eq!(p.step(0, generated(0, 0)).decision, draw_of(0));
    let refused = Event::Refused {
        id: FrameId(0),
        why: Skip::NoPipeline,
    };
    assert_eq!(
        p.step(0, refused).decision,
        Decision::Skip(Skip::GeneratedLate)
    );
    assert_eq!(p.step(0, generated(1, 0)).decision, draw_of(1));
    assert_eq!(
        p.step(0, asked(1, 1, false)).decision,
        Decision::Skip(Skip::GeneratedLate)
    );
    p.step(1, Event::Shown { presented: true }); // re-opens the layer the refusal closed
    draw(&mut p, 1, 2);
    assert_eq!(
        p.step(1, generated(3, 0)).decision,
        Decision::Skip(Skip::GeneratedLate),
        "a hold of 0 is never held"
    );
    assert!(p.held.is_none());
}

#[test]
fn a_refused_render_gives_its_claim_back() {
    let mut p = settled(2);
    p.step(0, frame(0));
    p.step(0, asked(0, 1, true));
    let refused = Event::Refused {
        id: FrameId(0),
        why: Skip::StaleDrawable,
    };
    assert_eq!(
        p.step(0, refused).decision,
        Decision::Skip(Skip::StaleDrawable)
    );
    assert_eq!(
        p.step(0, frame(1)).decision,
        draw_of(1),
        "the claim came back"
    );
}

#[test]
fn events_for_frames_it_does_not_know_change_nothing() {
    let mut p = settled(3);
    for event in [
        Event::Poll,
        Event::Drawn { id: FrameId(9) },
        Event::Refused {
            id: FrameId(9),
            why: Skip::Texture,
        },
    ] {
        let step = p.step(0, event);
        assert_eq!(step.decision, Decision::Idle, "{event:?}");
        assert!(!step.kick && step.evicted.is_none());
    }
    assert!(p.held.is_none() && p.drawing.is_none());
    assert_eq!(p.wake_at(), None);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "Asked for unknown frame")]
fn asked_for_a_frame_it_does_not_know_is_a_bug() {
    settled(3).step(0, asked(9, 1, true));
}

// ---- hold until replaced ----

#[test]
fn a_full_ledger_holds_the_frame_until_a_drawable_is_shown() {
    // Depth 2: one in flight.
    let mut p = settled(2);
    draw(&mut p, 0, 0);
    let held = p.step(10, frame(1));
    assert_eq!((held.decision, held.kick), (Decision::Wait, true));
    assert_eq!(held.evicted, None);
    let poll = p.step(20, Event::Poll);
    assert_eq!((poll.decision, poll.kick), (Decision::Idle, false));
    assert_eq!(
        p.wake_at(),
        Some(PRESENT_STALE + 1),
        "the stale rule, from the claim at 0"
    );
    let shown = p.step(16_000, Event::Shown { presented: true });
    assert!(shown.kick, "the present thread draws it");
    assert_eq!(p.wake_at(), Some(0), "now");
    assert_eq!(p.step(16_100, Event::Poll).decision, draw_of(1));
    assert_eq!(p.wake_at(), None, "being drawn");
}

#[test]
fn a_held_real_frame_is_freed_by_the_stale_rule_when_no_callback_comes() {
    let mut p = settled(2);
    draw(&mut p, 0, 0);
    p.step(10, frame(1));
    let at = p.wake_at().expect("held");
    assert_eq!(p.step(at - 1, Event::Poll).decision, Decision::Idle);
    assert_eq!(p.step(at, Event::Poll).decision, draw_of(1));
}

#[test]
fn a_newer_frame_replaces_the_held_one() {
    let mut p = settled(2);
    draw(&mut p, 0, 0);
    p.step(10, frame(1));
    let newer = p.step(20, frame(2));
    assert_eq!(newer.decision, Decision::Wait);
    assert_eq!(newer.evicted, Some((FrameId(1), Skip::PoolFull)));
    let made = p.step(30, generated(3, 3_000));
    assert_eq!(
        made.evicted,
        Some((FrameId(2), Skip::PoolFull)),
        "real, replaced"
    );
    let real = p.step(40, frame(4));
    assert_eq!(real.evicted, Some((FrameId(3), Skip::GeneratedLate)));
    // A drawable came back but the present thread has not polled yet: the newest frame
    // draws, and the older held one is replaced all the same.
    p.step(50, Event::Shown { presented: true });
    let newest = p.step(60, frame(5));
    assert_eq!(newest.decision, draw_of(5));
    assert_eq!(newest.evicted, Some((FrameId(4), Skip::PoolFull)));
}

#[test]
fn a_frame_that_comes_during_a_draw_is_handed_back_by_drawn() {
    let mut p = settled(3);
    assert_eq!(p.step(0, frame(0)).decision, draw_of(0));
    let held = p.step(1, frame(1));
    assert_eq!(
        (held.decision, held.kick),
        (Decision::Wait, false),
        "the draw hands it on"
    );
    assert_eq!(
        p.step(2, Event::Poll).decision,
        Decision::Idle,
        "one draw at a time"
    );
    p.step(3, asked(0, 50, true));
    let drawn = p.step(4, Event::Drawn { id: FrameId(0) });
    assert_eq!((drawn.decision, drawn.kick), (draw_of(1), false));
    // And when the frame drawn took the last free drawable, the held one waits for Shown.
    let mut p = settled(2);
    p.step(0, frame(0));
    p.step(1, frame(1));
    p.step(3, asked(0, 50, true));
    let drawn = p.step(4, Event::Drawn { id: FrameId(0) });
    assert_eq!((drawn.decision, drawn.kick), (Decision::Idle, true));
}

#[test]
fn a_held_generated_frame_waits_only_its_hold() {
    let mut p = settled(2);
    draw(&mut p, 0, 0);
    assert_eq!(p.step(100, generated(1, 3_000)).decision, Decision::Wait);
    assert_eq!(p.wake_at(), Some(3_100));
    assert_eq!(p.step(3_099, Event::Poll).decision, Decision::Idle);
    let late = p.step(3_100, Event::Poll);
    assert_eq!(late.evicted, Some((FrameId(1), Skip::GeneratedLate)));
    assert_eq!(p.wake_at(), None);
}

#[test]
fn a_held_frame_whose_turn_finds_the_layer_stuck_is_given_up() {
    let mut p = settled(3);
    p.step(0, frame(0));
    assert_eq!(p.step(1, frame(1)).decision, Decision::Wait);
    let refused = p.step(2, asked(0, 5, false)); // closed for 250 ms
    assert_eq!(refused.decision, Decision::Skip(Skip::LayerRefused));
    assert!(refused.kick, "the held frame's turn");
    let poll = p.step(10, Event::Poll);
    assert_eq!(poll.decision, Decision::Idle);
    assert_eq!(poll.evicted, Some((FrameId(1), Skip::LayerStuck)));
    assert_eq!(
        p.step(20, frame(2)).decision,
        Decision::Skip(Skip::LayerStuck)
    );
}

#[test]
fn hiding_gives_a_held_generated_frame_up_instead_of_keeping_it() {
    let mut p = settled(2);
    draw(&mut p, 0, 0);
    assert_eq!(p.step(1, generated(1, 3_000)).decision, Decision::Wait);
    let hidden = p.step(2, Event::Hidden);
    assert_eq!(hidden.decision, Decision::Idle);
    assert_eq!(hidden.evicted, Some((FrameId(1), Skip::GeneratedLate)));
    assert_eq!(p.wake_at(), None);
    assert_eq!(
        p.step(3, Event::Visible { hold_kept: None }).decision,
        Decision::Idle,
        "nothing kept"
    );
}

#[test]
fn hiding_makes_the_held_frame_the_kept_one() {
    let mut p = settled(2);
    draw(&mut p, 0, 0);
    p.step(1, frame(1));
    assert_eq!(p.step(2, Event::Hidden).decision, Decision::KeepHeld);
    assert_eq!(p.wake_at(), None);
    assert_eq!(
        p.step(3, Event::Decoded { keepable: true }).decision,
        Decision::Keep { replaced: true }
    );
    assert_eq!(
        p.step(4, Event::Visible { hold_kept: None }).decision,
        Decision::ShowKept
    );
}

fn decoded(p: &mut PresentPolicy) -> Decision {
    p.step(0, Event::Decoded { keepable: true }).decision
}

#[test]
fn hidden_keeps_the_newest_decoded_frame_and_visible_shows_it() {
    let mut p = settled(3);
    assert_eq!(decoded(&mut p), Decision::Show);
    assert_eq!(
        p.step(0, Event::Visible { hold_kept: None }).decision,
        Decision::Idle,
        "nothing kept"
    );
    assert_eq!(
        p.step(0, Event::Hidden).decision,
        Decision::Idle,
        "nothing held"
    );
    assert!(p.snapshot().hidden);
    assert_eq!(decoded(&mut p), Decision::Keep { replaced: false });
    assert_eq!(decoded(&mut p), Decision::Keep { replaced: true });
    assert_eq!(decoded(&mut p), Decision::Keep { replaced: true });
    p.step(0, Event::Hidden);
    assert_eq!(
        decoded(&mut p),
        Decision::Keep { replaced: true },
        "hiding twice keeps it"
    );
    assert_eq!(
        p.step(0, Event::Visible { hold_kept: None }).decision,
        Decision::ShowKept
    );
    assert!(!p.snapshot().hidden);
    assert_eq!(decoded(&mut p), Decision::Show);
    assert_eq!(
        p.step(0, Event::Visible { hold_kept: None }).decision,
        Decision::Idle,
        "shown once"
    );
    // Nothing to keep without a presenter: every hidden frame is passed over.
    p.step(0, Event::Hidden);
    let headless = Event::Decoded { keepable: false };
    assert_eq!(p.step(0, headless).decision, Decision::PassOver);
    assert_eq!(
        p.step(0, Event::Visible { hold_kept: None }).decision,
        Decision::Idle
    );
}

#[test]
fn hiding_leaves_the_layer_state_and_the_frame_being_drawn_alone() {
    let mut p = settled(3);
    p.step(0, frame(0));
    p.step(0, asked(0, 30_000, true)); // slow: closed until shown, probed, or Visible
    p.step(0, Event::Hidden);
    assert_eq!(
        p.step(0, Event::Drawn { id: FrameId(0) }).decision,
        Decision::Idle
    );
    assert!(
        p.snapshot().slow,
        "still closed, so the probe keeps running"
    );
    p.step(1, Event::Shown { presented: true });
    assert!(
        !p.snapshot().slow && p.snapshot().hidden,
        "a late shown re-opens, not unhides"
    );
    // A frame already on its way while hidden is decided as before.
    assert_eq!(p.step(2, frame(1)).decision, draw_of(1));
}

// ---- settling ----

#[test]
fn settling_keeps_one_in_flight_until_a_frame_reaches_the_glass() {
    let mut p = settled(3);
    let configured = p.step(0, Event::Configure);
    assert!(!configured.kick, "nothing held");
    assert!(p.snapshot().settling);
    draw(&mut p, 0, 0);
    assert_eq!(
        p.step(10, frame(1)).decision,
        Decision::Wait,
        "depth 3, but one in flight"
    );
    let newer = p.step(20, frame(2));
    assert_eq!(
        newer.evicted,
        Some((FrameId(1), Skip::Settling)),
        "not a drop"
    );
    let made = p.step(25, generated(3, 3_000));
    assert_eq!(made.evicted, Some((FrameId(2), Skip::Settling)));
    assert_eq!(
        p.step(26, frame(4)).evicted,
        Some((FrameId(3), Skip::GeneratedLate))
    );
    // A skipped drawable frees the claim but proves nothing about the glass.
    let skipped = p.step(30, Event::Shown { presented: false });
    assert!(skipped.kick && p.snapshot().settling);
    assert_eq!(p.step(31, Event::Poll).decision, draw_of(4));
    p.step(31, asked(4, 50, true));
    p.step(31, Event::Drawn { id: FrameId(4) });
    p.step(32, frame(5));
    let shown = p.step(40, Event::Shown { presented: true });
    assert!(
        shown.kick && !p.snapshot().settling,
        "open: the held frame goes at once"
    );
    assert_eq!(p.step(41, Event::Poll).decision, draw_of(5));
    p.step(41, asked(5, 50, true));
    p.step(41, Event::Drawn { id: FrameId(5) });
    assert_eq!(
        p.step(42, frame(6)).decision,
        draw_of(6),
        "two in flight again"
    );
}

#[test]
fn settling_holds_frames_while_the_layer_is_closed_and_gives_up_after_its_limit() {
    let mut p = settled(3);
    p.step(0, Event::Visible { hold_kept: None });
    p.step(0, frame(0));
    p.step(0, asked(0, 30_000, true)); // slow: closed until shown or probed
    p.step(0, Event::Drawn { id: FrameId(0) });
    assert_eq!(
        p.step(10, frame(1)).decision,
        Decision::Wait,
        "held, not LayerStuck"
    );
    assert_eq!(p.wake_at(), Some(RECOVERY_PROBE_US), "the probe first");
    assert_eq!(
        p.step(RECOVERY_PROBE_US, Event::Poll).decision,
        Decision::Probe
    );
    p.step(RECOVERY_PROBE_US, Event::Probed { got: false });
    assert_eq!(p.wake_at(), Some(2 * RECOVERY_PROBE_US));
    p.step(2 * RECOVERY_PROBE_US, Event::Poll);
    p.step(2 * RECOVERY_PROBE_US, Event::Probed { got: false });
    // The probe would come at 1.5 s; settling ends then too, and the frame is given up.
    assert_eq!(p.wake_at(), Some(SETTLE_MAX_US));
    let ends = p.step(SETTLE_MAX_US, Event::Poll);
    assert_eq!(ends.evicted, Some((FrameId(1), Skip::LayerStuck)));
    assert_eq!(ends.decision, Decision::Probe);
    assert!(!p.snapshot().settling);
    // A refusal while settling: held until the retry time.
    let mut p = settled(3);
    p.step(0, Event::Configure);
    p.step(0, frame(0));
    p.step(0, asked(0, 5, false));
    assert_eq!(p.step(10, frame(1)).decision, Decision::Wait);
    assert_eq!(p.wake_at(), Some(250_000));
    assert_eq!(p.step(250_000, Event::Poll).decision, draw_of(1));
}

#[test]
fn visible_holds_the_kept_frame_for_the_present_thread() {
    let mut p = settled(3);
    p.step(0, Event::Hidden);
    assert_eq!(decoded(&mut p), Decision::Keep { replaced: false });
    let visible = p.step(
        5,
        Event::Visible {
            hold_kept: Some(FrameId(7)),
        },
    );
    assert_eq!((visible.decision, visible.kick), (Decision::HoldKept, true));
    assert!(p.snapshot().settling);
    assert_eq!(p.wake_at(), Some(0), "now");
    assert_eq!(
        p.step(6, Event::Poll).decision,
        draw_of(7),
        "drawn by the poller"
    );
}

/// A frame decided before the sink hid can still reach the policy after `Hidden` and be held.
/// On `Visible` the newer of it and the kept frame is the one held.
#[test]
fn visible_keeps_the_newer_of_the_kept_and_the_held_frame() {
    let visible = |p: &mut PresentPolicy, now| {
        p.step(
            now,
            Event::Visible {
                hold_kept: Some(FrameId(9)),
            },
        )
    };
    // Kept frame decoded while hidden: newer than the straggler, which is replaced.
    let mut p = settled(2);
    p.step(0, Event::Hidden);
    decoded(&mut p);
    draw(&mut p, 1, 0);
    assert_eq!(
        p.step(2, frame(1)).decision,
        Decision::Wait,
        "the straggler"
    );
    let shown = visible(&mut p, 3);
    assert_eq!(shown.decision, Decision::HoldKept);
    assert_eq!(shown.evicted, Some((FrameId(1), Skip::Settling)));
    p.step(3, Event::Shown { presented: true });
    assert_eq!(
        p.step(4, Event::Poll).decision,
        draw_of(9),
        "the kept frame"
    );
    // Kept frame held at hiding: older than the straggler, so it is passed over.
    let mut p = settled(2);
    draw(&mut p, 0, 0);
    p.step(1, frame(1));
    assert_eq!(p.step(2, Event::Hidden).decision, Decision::KeepHeld);
    assert_eq!(
        p.step(3, frame(2)).decision,
        Decision::Wait,
        "the straggler"
    );
    let shown = visible(&mut p, 4);
    assert_eq!((shown.decision, shown.evicted), (Decision::PassOver, None));
    p.step(4, Event::Shown { presented: true });
    assert_eq!(p.step(5, Event::Poll).decision, draw_of(2));
    // A frame decoded while hidden replaces a kept one that was held: newest again.
    let mut p = settled(2);
    draw(&mut p, 0, 0);
    p.step(1, frame(1));
    p.step(2, Event::Hidden);
    assert_eq!(decoded(&mut p), Decision::Keep { replaced: true });
    p.step(3, frame(2));
    let shown = visible(&mut p, 4);
    assert_eq!(shown.decision, Decision::HoldKept);
    assert_eq!(shown.evicted, Some((FrameId(2), Skip::Settling)));
}

/// `Configure` comes before the first IDR, which may take seconds: the 1.5 s limit runs from
/// the first frame, not from `Configure`.
#[test]
fn settling_times_out_from_the_first_frame_not_from_configure() {
    let mut p = settled(3);
    p.step(0, Event::Configure);
    let idr = 2 * SECOND;
    assert!(p.step(idr - 1, Event::Poll).decision == Decision::Idle && p.snapshot().settling);
    draw(&mut p, idr, 0);
    assert_eq!(
        p.step(idr + 10, frame(1)).decision,
        Decision::Wait,
        "still one in flight"
    );
    assert_eq!(
        p.wake_at(),
        Some(idr + PRESENT_STALE + 1),
        "the stale rule first"
    );
    let late = idr + SETTLE_MAX_US - 1;
    p.step(late, Event::Shown { presented: false });
    assert!(p.snapshot().settling, "not shown on the glass yet");
    assert_eq!(p.step(late, Event::Poll).decision, draw_of(1));
    p.step(late, asked(1, 50, true));
    p.step(late, Event::Drawn { id: FrameId(1) });
    assert_eq!(
        p.step(late, frame(2)).decision,
        Decision::Wait,
        "settling: one in flight"
    );
    assert_eq!(
        p.wake_at(),
        Some(idr + SETTLE_MAX_US),
        "until 1.5 s after the IDR"
    );
    assert_eq!(
        p.step(idr + SETTLE_MAX_US, Event::Poll).decision,
        draw_of(2)
    );
    assert!(!p.snapshot().settling);
}

const PRESENT_STALE: Us = 100_000;

// ---- traces ----
//
// A discrete-event model of the executor on a synthetic clock. Each source thread (the
// decode callback, the framegen show thread) brings a frame, draws it at once or leaves it
// held, and is free for its next frame as soon as it has; a draw keeps its thread for the
// `nextDrawable` time. One present thread waits for a kick or its `wake_at`, wakes
// `WAKE_US` later, and draws what `Poll` gives it. PR 5 changed the expected numbers in
// the same diff as the rule: see `traces_pin_the_numbers` for before and after.

/// The present thread's wake latency in the model.
const WAKE_US: Us = 100;
/// A quick `nextDrawable`.
const ASK_US: Us = 50;

#[derive(Clone, Copy, Debug)]
struct Arrival {
    t: Us,
    thread: usize,
    kind: Kind,
    hold_us: u32,
    extra: u32,
}

/// When the presented handler runs for a frame drawn at `t`.
#[derive(Clone, Copy, Debug)]
enum Glass {
    After(Us),
    /// The display takes one drawable per refresh, first in first out, and reports it one
    /// refresh after the refresh it was drawn in.
    Vsync {
        period_us: f64,
    },
    /// A layer warming up: `slow_us` after the claim for draws before `for_us`, then
    /// `then_us`.
    Warming {
        slow_us: Us,
        for_us: Us,
        then_us: Us,
    },
}

#[derive(Clone, Debug)]
struct Trace {
    depth: usize,
    arrivals: Vec<Arrival>,
    glass: Glass,
    /// Shown callbacks due in `[from, to)` come at `to` instead (`Us::MAX`: never).
    blackouts: Vec<(Us, Us)>,
    /// `(from, took)`: the first `nextDrawable` at or after `from` takes `took` µs.
    slow_asks: Vec<(Us, Us)>,
    /// `nextDrawable` calls that start in `[from, to)` return nothing.
    refusals: Vec<(Us, Us)>,
    /// The first renders find no pipeline.
    no_pipeline: u32,
    probe_gets: bool,
    script: Vec<(Us, Event)>,
    /// Model the layer's pool: `depth` drawables, one on screen once the first is shown;
    /// `nextDrawable` blocks until a shown callback frees one when none is left.
    pool: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Outcome {
    frames: u32,
    drawn: u32,
    skips: [u32; Skip::ALL.len()],
    /// Held frames replaced by a newer one (all of `PoolFull`, and generated ones).
    replaced: u32,
    /// Drawn and not yet shown, at most.
    max_in_flight: u32,
    /// The same, counted only at draws made while the gate was settling.
    max_in_flight_settling: u32,
    /// The longest a source thread spent on one frame.
    max_block_us: Us,
    /// The longest a frame was held before it was drawn or replaced.
    max_held_us: Us,
    /// The longest a frame stayed held while it could have been drawn.
    max_idle_held_us: Us,
    /// Real frames were drawn in arrival order.
    order_ok: bool,
    /// Kept when the sink hid, or still held at the end.
    kept: u32,
    /// Recovery probes run.
    probes: u32,
    /// Median time from a drawn frame's claim to its shown callback.
    claim_shown_p50_us: Us,
}

impl Outcome {
    fn n(&self, why: Skip) -> u32 {
        self.skips[why as usize]
    }

    fn real_drops(&self) -> u32 {
        Skip::ALL
            .iter()
            .filter(|r| r.is_real_drop())
            .map(|&r| self.n(r))
            .sum()
    }
}

/// xorshift64: seeded, no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    /// Uniform in `-span..=span`.
    fn jitter(&mut self, span: Us) -> i64 {
        self.below(2 * span + 1) as i64 - span as i64
    }
}

impl Trace {
    fn new(depth: usize) -> Self {
        Self {
            depth,
            arrivals: Vec::new(),
            glass: Glass::After(16_700),
            blackouts: Vec::new(),
            slow_asks: Vec::new(),
            refusals: Vec::new(),
            no_pipeline: 0,
            probe_gets: true,
            script: Vec::new(),
            pool: false,
        }
    }

    /// Real decode-callback frames at `hz` from `from` for `secs`, each moved by up to
    /// `jitter_us` either way.
    fn frames(mut self, hz: f64, jitter_us: Us, seed: u64, from: Us, secs: f64) -> Self {
        let mut rng = Rng(seed | 1);
        for i in 0..(hz * secs).round() as u64 {
            let t = (from as f64 + i as f64 * 1e6 / hz).round() as i64;
            let t = (t + rng.jitter(jitter_us)).max(0) as Us;
            self = self.arrive(t, 0, Kind::Real, DIRECT_HOLD, 0);
        }
        self
    }

    fn arrive(mut self, t: Us, thread: usize, kind: Kind, hold_us: u32, extra: u32) -> Self {
        self.arrivals.push(Arrival {
            t,
            thread,
            kind,
            hold_us,
            extra,
        });
        self
    }

    fn glass(mut self, glass: Glass) -> Self {
        self.glass = glass;
        self
    }

    fn at(mut self, t: Us, event: Event) -> Self {
        self.script.push((t, event));
        self
    }

    /// Every frame may claim `extra` beyond the cap, against a modelled pool.
    fn cap_extra(mut self, extra: u32) -> Self {
        self.pool = true;
        for a in &mut self.arrivals {
            a.extra = extra;
        }
        self
    }

    fn run(&self) -> Outcome {
        let mut arrivals = self.arrivals.clone();
        arrivals.sort_by_key(|a| a.t);
        let mut sim = Sim::new(self, arrivals);
        sim.run();
        sim.out
    }
}

#[derive(Clone, Copy, Debug)]
enum Happening {
    Arrive(usize),
    Asked {
        thread: usize,
        i: usize,
    },
    Shown,
    Script(usize),
    /// The present thread's probe returned.
    Probed,
    Wake(u64),
}

struct Sim<'a> {
    trace: &'a Trace,
    p: PresentPolicy,
    /// The gate rules as they were before the policy, fed the same events in lockstep.
    gate: GateOracle,
    arrivals: Vec<Arrival>,
    heap: BinaryHeap<Reverse<(Us, usize)>>,
    happenings: Vec<Happening>,
    /// Source threads, then the present thread.
    busy: Vec<bool>,
    busy_since: Vec<Us>,
    queue: Vec<VecDeque<usize>>,
    present: usize,
    /// The present thread waits; `Some`: a wake is due then (generation `wake_gen`).
    waiting: bool,
    wake_due: Option<Us>,
    wake_gen: u64,
    /// The present thread's last step was a `Poll` that drew nothing.
    polled: bool,
    held_at: Vec<Option<Us>>,
    /// The order frames reached the policy in (their `Frame` event).
    seq: Vec<usize>,
    frames_seen: usize,
    asked_at: Vec<Us>,
    ended: Vec<bool>,
    last_real_drawn: Option<usize>,
    slow_asks: Vec<(Us, Us)>,
    no_pipeline: u32,
    last_refresh: u64,
    in_flight: u32,
    outstanding: u32,
    idle_since: Option<Us>,
    /// Pool model: drawables taken and not yet shown, whether one is on screen, and the
    /// `nextDrawable` calls blocked for want of one.
    taken: u32,
    on_screen: bool,
    blocked: VecDeque<(usize, usize)>,
    /// Claim to shown callback of every drawn frame.
    claim_shown: Vec<Us>,
    out: Outcome,
}

impl<'a> Sim<'a> {
    fn new(trace: &'a Trace, arrivals: Vec<Arrival>) -> Self {
        let sources = arrivals.iter().map(|a| a.thread + 1).max().unwrap_or(1);
        let n = arrivals.len();
        let mut sim = Self {
            trace,
            p: PresentPolicy::new(trace.depth),
            gate: GateOracle::default(),
            heap: BinaryHeap::new(),
            happenings: Vec::new(),
            busy: vec![false; sources + 1],
            busy_since: vec![0; sources + 1],
            queue: vec![VecDeque::new(); sources],
            present: sources,
            waiting: true,
            wake_due: None,
            wake_gen: 0,
            polled: true,
            held_at: vec![None; n],
            seq: vec![0; n],
            frames_seen: 0,
            asked_at: vec![0; n],
            ended: vec![false; n],
            last_real_drawn: None,
            slow_asks: trace.slow_asks.clone(),
            no_pipeline: trace.no_pipeline,
            last_refresh: 0,
            in_flight: 0,
            outstanding: 0,
            idle_since: None,
            taken: 0,
            on_screen: false,
            blocked: VecDeque::new(),
            claim_shown: Vec::new(),
            out: Outcome {
                frames: n as u32,
                order_ok: true,
                ..Outcome::default()
            },
            arrivals,
        };
        for i in 0..n {
            sim.at(sim.arrivals[i].t, Happening::Arrive(i));
        }
        for (k, &(t, _)) in trace.script.iter().enumerate() {
            sim.at(t, Happening::Script(k));
        }
        sim
    }

    /// Feeds `event` to the policy and the gate oracle; the gate must agree.
    fn step(&mut self, t: Us, event: Event) -> Step {
        let step = self.p.step(t, event);
        self.gate.step(t, event);
        let snap = self.p.snapshot();
        assert_eq!(
            (
                snap.slow,
                snap.probes,
                snap.recoveries,
                self.p.gate.closed(t)
            ),
            self.gate.view(t),
            "at {t} on {event:?}: the gate differs from c609d62"
        );
        step
    }

    fn at(&mut self, t: Us, happening: Happening) {
        self.heap.push(Reverse((t, self.happenings.len())));
        self.happenings.push(happening);
    }

    fn run(&mut self) {
        while let Some(Reverse((t, k))) = self.heap.pop() {
            match self.happenings[k] {
                Happening::Arrive(i) => {
                    let thread = self.arrivals[i].thread;
                    if self.busy[thread] {
                        self.queue[thread].push_back(i);
                    } else {
                        self.busy[thread] = true;
                        self.busy_since[thread] = t;
                        let a = self.arrivals[i];
                        self.seq[i] = self.frames_seen;
                        self.frames_seen += 1;
                        let event = Event::Frame {
                            id: FrameId(i as u64),
                            kind: a.kind,
                            hold_us: a.hold_us,
                            extra: a.extra,
                        };
                        let step = self.step(t, event);
                        self.follow(t, thread, Some(i), step, true);
                    }
                }
                Happening::Asked { thread, i } => self.asked(t, thread, i),
                Happening::Shown => {
                    let step = self.step(t, Event::Shown { presented: true });
                    self.in_flight -= 1;
                    self.follow_side(t, step, false);
                    if self.trace.pool {
                        self.taken -= 1;
                        self.on_screen = true;
                        self.unblock(t);
                    }
                }
                Happening::Script(k) => {
                    let step = self.step(t, self.trace.script[k].1);
                    self.follow_side(t, step, false);
                    match step.decision {
                        Decision::KeepHeld => {
                            let i = (0..self.ended.len())
                                .find(|&i| self.held_at[i].is_some() && !self.ended[i])
                                .expect("a held frame");
                            self.held_at[i] = None;
                            self.out.kept += 1;
                            self.end(i);
                        }
                        Decision::Idle | Decision::ShowKept => {}
                        other => panic!("script got {other:?}"),
                    }
                }
                Happening::Probed => {
                    let got = self.trace.probe_gets;
                    let step = self.step(t, Event::Probed { got });
                    self.polled = false; // the present loop polls again after a probe
                    self.follow(t, self.present, None, step, false);
                }
                Happening::Wake(wake) => {
                    if wake == self.wake_gen && self.waiting {
                        self.waiting = false;
                        self.wake_due = None;
                        self.busy[self.present] = true;
                        let step = self.step(t, Event::Poll);
                        self.polled = true;
                        self.follow(t, self.present, None, step, false);
                    }
                }
            }
            self.track_idle(t);
        }
        if let Some(held) = self.p.held {
            self.out.kept += 1; // still held at the end
            self.ended[held.id.0 as usize] = true;
        }
        self.claim_shown.sort_unstable();
        self.out.claim_shown_p50_us = self
            .claim_shown
            .get(self.claim_shown.len() / 2)
            .copied()
            .unwrap_or(0);
        assert!(self.ended.iter().all(|&e| e), "every frame ended");
        assert_eq!(self.outstanding, 0, "no draw left outstanding");
        let ended = self.out.drawn + self.out.skips.iter().sum::<u32>() + self.out.kept;
        assert_eq!(ended, self.out.frames, "conservation");
    }

    /// The held frame stays held while `Poll` would end it: how long, at most.
    fn track_idle(&mut self, t: Us) {
        let idle = self.p.wake_at().is_some_and(|at| at <= t);
        match (idle, self.idle_since) {
            (true, None) => self.idle_since = Some(t),
            (false, Some(since)) => {
                self.out.max_idle_held_us = self.out.max_idle_held_us.max(t - since);
                self.idle_since = None;
            }
            _ => {}
        }
    }

    /// What a step does beyond its own frame: the frame it evicted, the probe, the kick.
    fn follow_side(&mut self, t: Us, step: Step, frame_event: bool) {
        if let Some((id, why)) = step.evicted {
            let i = id.0 as usize;
            assert!(
                why != Skip::PoolFull || frame_event,
                "frame {i}: PoolFull only when a newer frame replaces it"
            );
            if frame_event {
                self.out.replaced += 1;
            }
            let since = self.held_at[i].take().expect("evicted a held frame");
            self.out.max_held_us = self.out.max_held_us.max(t - since);
            self.out.skips[why as usize] += 1;
            self.end(i);
        }
        if step.kick && self.waiting {
            let at = t + WAKE_US;
            if self.wake_due.is_none_or(|due| at < due) {
                self.wake_gen += 1;
                self.wake_due = Some(at);
                self.at(at, Happening::Wake(self.wake_gen));
            }
        }
    }

    /// What `thread` does with `step`; `own`: the frame the event was about.
    fn follow(&mut self, t: Us, thread: usize, own: Option<usize>, step: Step, frame: bool) {
        self.follow_side(t, step, frame);
        match step.decision {
            Decision::Draw { id } => {
                let i = id.0 as usize;
                self.outstanding += 1;
                assert_eq!(self.outstanding, 1, "at most one draw outstanding");
                if let Some(since) = self.held_at[i].take() {
                    self.out.max_held_us = self.out.max_held_us.max(t - since);
                }
                if thread == self.present {
                    self.polled = false;
                }
                self.ask(t, thread, i);
            }
            Decision::Wait => {
                self.held_at[own.expect("a frame was held")] = Some(t);
                self.free(t, thread);
            }
            Decision::Skip(why) => {
                self.out.skips[why as usize] += 1;
                self.end(own.expect("a frame was skipped"));
                self.free(t, thread);
            }
            Decision::Probe => {
                assert_eq!(thread, self.present, "only the present thread probes");
                assert!(!self.p.snapshot().hidden, "no probe while hidden");
                self.out.probes += 1;
                self.at(t + ASK_US, Happening::Probed);
            }
            Decision::Idle => self.free(t, thread),
            other => panic!("thread {thread} got {other:?}"),
        }
    }

    fn ask(&mut self, t: Us, thread: usize, i: usize) {
        self.asked_at[i] = t;
        let used = self.taken + u32::from(self.on_screen);
        if self.trace.pool && used >= self.trace.depth as u32 {
            self.blocked.push_back((thread, i));
            return;
        }
        self.taken += 1;
        let took = match self.slow_asks.iter().position(|&(from, _)| t >= from) {
            Some(k) => self.slow_asks.remove(k).1,
            None => ASK_US,
        };
        self.at(t + took, Happening::Asked { thread, i });
    }

    /// A shown drawable went back to the pool: a blocked `nextDrawable` returns.
    fn unblock(&mut self, t: Us) {
        if let Some((thread, i)) = self.blocked.pop_front() {
            self.taken += 1;
            self.at(t + ASK_US, Happening::Asked { thread, i });
        }
    }

    fn asked(&mut self, t: Us, thread: usize, i: usize) {
        let from = self.asked_at[i];
        let got = !self
            .trace
            .refusals
            .iter()
            .any(|&(a, b)| (a..b).contains(&from));
        let id = FrameId(i as u64);
        let took_us = t - from;
        let step = self.step(t, Event::Asked { id, took_us, got });
        if step.decision != (Decision::Draw { id }) {
            self.outstanding -= 1;
            self.taken -= 1;
            return self.follow(t, thread, Some(i), step, false);
        }
        self.follow_side(t, step, false);
        let event = if self.no_pipeline > 0 {
            self.no_pipeline -= 1;
            Event::Refused {
                id,
                why: Skip::NoPipeline,
            }
        } else {
            Event::Drawn { id }
        };
        let after = self.step(t, event);
        self.outstanding -= 1;
        if let Event::Refused { .. } = event {
            self.taken -= 1;
            if self.trace.pool {
                self.unblock(t);
            }
            return self.follow(t, thread, Some(i), after, false);
        }
        self.out.drawn += 1;
        self.in_flight += 1;
        self.out.max_in_flight = self.out.max_in_flight.max(self.in_flight);
        if self.p.snapshot().settling {
            let most = &mut self.out.max_in_flight_settling;
            *most = (*most).max(self.in_flight);
        }
        // In the order the frames reached the policy: a thread busy with a slow
        // `nextDrawable` delivers its next frame late, and the policy cannot order what it
        // has not seen.
        if self.arrivals[i].kind == Kind::Real {
            let seq = self.seq[i];
            if self.last_real_drawn.is_some_and(|last| last > seq) {
                self.out.order_ok = false;
            }
            self.last_real_drawn = Some(seq);
        }
        let mut shown = match self.trace.glass {
            Glass::After(us) => t + us,
            Glass::Vsync { period_us } => {
                let refresh =
                    ((t as f64 / period_us).floor() as u64 + 2).max(self.last_refresh + 1);
                self.last_refresh = refresh;
                (refresh as f64 * period_us).round() as Us
            }
            Glass::Warming {
                slow_us,
                for_us,
                then_us,
            } => t + if t < for_us { slow_us } else { then_us },
        };
        for &(from, to) in &self.trace.blackouts {
            if (from..to).contains(&shown) {
                shown = to;
            }
        }
        if shown != Us::MAX {
            self.claim_shown.push(shown - from);
            self.at(shown, Happening::Shown);
        }
        self.end(i);
        self.follow(t, thread, None, after, false);
    }

    /// `thread` has nothing more to do now.
    fn free(&mut self, t: Us, thread: usize) {
        if thread == self.present {
            if !self.polled {
                // The present loop polls again after every draw.
                let step = self.step(t, Event::Poll);
                self.polled = true;
                return self.follow(t, thread, None, step, false);
            }
            self.busy[thread] = false;
            self.waiting = true;
            // The probe of a layer that never recovers would run forever: the trace ends
            // with its last frame.
            let frames_left = self.ended.iter().any(|&e| !e);
            if let Some(at) = self.p.wake_at().filter(|_| frames_left) {
                assert!(at > t, "wake_at {at} is not in the future at {t}");
                self.wake_gen += 1;
                self.wake_due = Some(at);
                self.at(at, Happening::Wake(self.wake_gen));
            }
            return;
        }
        self.busy[thread] = false;
        self.out.max_block_us = self.out.max_block_us.max(t - self.busy_since[thread]);
        if let Some(next) = self.queue[thread].pop_front() {
            self.at(t, Happening::Arrive(next));
        }
    }

    fn end(&mut self, i: usize) {
        assert!(!self.ended[i], "frame {i} ended twice");
        self.ended[i] = true;
    }
}

/// The gate rules as they were before the policy, copied from c609d62 (`present.rs`:
/// `Flight::{shown, next_drawable, probe_result, unstick}` over `stuck_until_us`;
/// `ledger.rs`: `Asked::of`), each call recast as the event that stands for it. Until PR 5
/// this oracle also held the old claim rules and checked every decision; PR 5 replaced the
/// 4 ms wait with holding, on purpose, so only the part meant to stay the same is still
/// checked: when the layer is closed, slow, and probed. Keep it frozen.
#[derive(Default)]
struct GateOracle {
    /// `ledger::OPEN` (0), a retry time, or `ledger::SLOW` (`Us::MAX`).
    stuck_until_us: Us,
    probes: u64,
    recoveries: u64,
}

impl GateOracle {
    const SLOW: Us = Us::MAX;

    /// (slow, probes, recoveries, closed at `now`).
    fn view(&self, now: Us) -> (bool, u64, u64, bool) {
        let slow = self.stuck_until_us == Self::SLOW;
        (
            slow,
            self.probes,
            self.recoveries,
            now < self.stuck_until_us,
        )
    }

    fn step(&mut self, now: Us, event: Event) {
        match event {
            Event::Configure | Event::Visible { .. } | Event::Shown { .. } => {
                self.stuck_until_us = 0;
            }
            Event::Asked { took_us, got, .. } => {
                if took_us > 20_000 {
                    self.stuck_until_us = Self::SLOW;
                } else if !got {
                    self.stuck_until_us = now + 250_000;
                }
            }
            Event::Probed { got } => {
                self.probes += 1;
                if got && self.stuck_until_us == Self::SLOW {
                    self.stuck_until_us = 0;
                    self.recoveries += 1;
                }
            }
            _ => {}
        }
    }
}

/// The numbers a trace is pinned to: drawn, then the drop reasons that occur.
fn pinned(o: &Outcome) -> (u32, u32, u32, u32, u32, u32) {
    (
        o.drawn,
        o.n(Skip::PoolFull),
        o.n(Skip::GeneratedLate),
        o.n(Skip::LayerStuck),
        o.n(Skip::LayerRefused),
        o.n(Skip::NoPipeline),
    )
}

/// Prints every trace's outcome: `cargo test -p rp-media traces_print -- --ignored --nocapture`.
#[test]
#[ignore = "prints the traces' numbers for re-pinning"]
fn traces_print() {
    for depth in [3, 2] {
        for (name, trace) in traces(depth) {
            let o = trace.run();
            println!(
                "depth {depth} {name}: {:?} settling={} replaced={} p50={} in_flight={} \
                 settling_in_flight={} block={} held={} kept={}",
                pinned(&o),
                o.n(Skip::Settling),
                o.replaced,
                o.claim_shown_p50_us,
                o.max_in_flight,
                o.max_in_flight_settling,
                o.max_block_us,
                o.max_held_us,
                o.kept,
            );
        }
    }
    for depth in [3, 2] {
        for (name, glass) in [("33ms", 33_000), ("40ms", 40_000), ("50ms", 50_000)] {
            for extra in [0, 1] {
                let o = Trace::new(depth)
                    .frames(60.0, 3_000, 7, 0, 10.0)
                    .glass(Glass::After(glass))
                    .cap_extra(extra)
                    .run();
                println!(
                    "pool depth {depth} glass {name} cap+{extra}: {:?} in_flight={} probes={}",
                    pinned(&o),
                    o.max_in_flight,
                    o.probes,
                );
            }
        }
    }
}

const SECOND: Us = 1_000_000;

fn traces(depth: usize) -> Vec<(&'static str, Trace)> {
    let steady = || Trace::new(depth).frames(60.0, 3_000, 7, 0, 10.0);
    // Hidden for 2 s from 1 s: no frames reach the presenter. Visible at 3 s, then the
    // layer's shown callbacks stay away for `quiet` and its first `nextDrawable` takes 30 ms.
    let space = |quiet: Us| {
        let mut t = Trace::new(depth)
            .frames(60.0, 0, 1, 0, 1.0)
            .frames(60.0, 0, 1, 3 * SECOND, 3.0)
            .at(3 * SECOND, Event::Visible { hold_kept: None });
        t.blackouts.push((3 * SECOND, 3 * SECOND + quiet));
        t.slow_asks.push((3 * SECOND, 30_000));
        t
    };
    let lost = {
        let mut t = Trace::new(depth)
            .frames(60.0, 0, 1, 0, 2.0)
            .at(SECOND, Event::Visible { hold_kept: None });
        t.blackouts.push((SECOND, Us::MAX));
        t
    };
    let startup = {
        let mut t = Trace::new(depth).at(0, Event::Configure);
        for k in 0..5 {
            t = t.arrive(k * 1_000, 0, Kind::Real, DIRECT_HOLD, 0);
        }
        t = t.frames(60.0, 0, 1, 16_667, 1.0);
        t.no_pipeline = 2;
        t.slow_asks.push((0, 40_000));
        t
    };
    let handover = {
        // Ten rounds of 1 s generating (show thread 1: real at 30 Hz, generated between,
        // `extra` 1) then 0.5 s of decode-callback frames at 60 Hz (thread 0, `extra` 0),
        // the first of which lands while the show thread still holds a due frame.
        let mut t = Trace::new(depth);
        for round in 0..10u64 {
            let base = round * 1_500_000;
            for k in 0..60u64 {
                let at = base + k * 16_667;
                let (kind, hold) = if k % 2 == 0 {
                    (Kind::Real, FG_REAL_HOLD)
                } else {
                    (Kind::Generated, FG_GENERATED_HOLD)
                };
                t = t.arrive(at, 1, kind, hold, FG_EXTRA);
            }
            for k in 0..30u64 {
                t = t.arrive(
                    base + SECOND - 2_000 + k * 16_667,
                    0,
                    Kind::Real,
                    DIRECT_HOLD,
                    0,
                );
            }
        }
        t
    };
    let burst = {
        let mut t = Trace::new(depth);
        for b in 0..100u64 {
            for k in 0..3u64 {
                t = t.arrive(b * 50_000 + k * 1_000, 0, Kind::Real, DIRECT_HOLD, 0);
            }
        }
        t
    };
    // Live startup at depth 3 (ba72b61): 38 PoolFull and 8 superseded in the first 10 s,
    // claim-to-shown p50 and p90 about 42 ms. Two readings of it. `a-warm`: the layer itself
    // is slow for the first seconds (42 ms after the claim for 3 s, then 25 ms).
    // `a-backlog`: the IDR backlog (5 frames in 5 ms) fills the swap queue and a display
    // that takes one frame per refresh never drains it, so every frame waits behind two.
    let warm = Trace::new(depth)
        .at(0, Event::Configure)
        .frames(60.0, 3_000, 11, 0, 10.0)
        .glass(Glass::Warming {
            slow_us: 42_000,
            for_us: 3 * SECOND,
            then_us: 25_000,
        });
    let backlog = {
        let mut t = Trace::new(depth).at(0, Event::Configure);
        for k in 0..5 {
            t = t.arrive(k * 1_000, 0, Kind::Real, DIRECT_HOLD, 0);
        }
        t.frames(60.0, 3_000, 13, 16_667, 10.0).glass(Glass::Vsync {
            period_us: 1e6 / 60.0,
        })
    };
    vec![
        ("a-warm", warm),
        ("a-backlog", backlog),
        ("c-steady", steady()),
        ("c-slow-glass", steady().glass(Glass::After(33_000))),
        // The mini window: callbacks two frame intervals and more after the claim.
        ("c-mini", steady().glass(Glass::After(40_000))),
        (
            "c-beat",
            Trace::new(depth)
                .frames(60.0, 0, 1, 0, 60.0)
                .glass(Glass::Vsync {
                    period_us: 1e6 / 59.94,
                }),
        ),
        ("b-short", space(200_000)),
        ("b-long", space(1_200_000)),
        ("b-lost-callback", lost),
        ("a-startup", startup),
        ("d-handover", handover),
        ("d-burst", burst),
    ]
}

fn trace(depth: usize, name: &str) -> Outcome {
    let (_, t) = traces(depth)
        .into_iter()
        .find(|(n, _)| *n == name)
        .expect(name);
    t.run()
}

type Pin = (u32, u32, u32, u32, u32, u32);

/// (drawn, PoolFull, GeneratedLate, LayerStuck, LayerRefused, NoPipeline) per trace at
/// depth 3 and depth 2: before PR 6 (PR 5: no settling gate, a frame that found the layer
/// closed was given up as `LayerStuck`, the probe on its own thread) and after (one in
/// flight after `Configure` and `Visible` until a frame reaches the glass, a closed layer
/// holds the frame meanwhile, the probe on the present thread), then the frames counted
/// `Settling` after, at depth 3 and 2. Every `PoolFull` and `Settling` is a replacement.
/// A trace: name, before, after, and `Settling` after.
type Pinned = (&'static str, [Pin; 2], [Pin; 2], [u32; 2]);
const PINS: [Pinned; 12] = [
    // The layer slow for its first 3 s (42 ms to the shown callback): a capacity loss
    // settling cannot fix. It only covers the first 42 ms, until a frame is shown.
    (
        "a-warm",
        [(562, 38, 0, 0, 0, 0), (350, 250, 0, 0, 0, 0)],
        [(561, 38, 0, 0, 0, 0), (350, 249, 0, 0, 0, 0)],
        [1, 1],
    ),
    // The IDR backlog into a display that takes one frame per refresh: the queue it fills
    // costs a few replacements before the first frame is shown; settling relabels them.
    (
        "a-backlog",
        [(601, 4, 0, 0, 0, 0), (302, 303, 0, 0, 0, 0)],
        [(600, 1, 0, 0, 0, 0), (302, 299, 0, 0, 0, 0)],
        [4, 4],
    ),
    // 60 Hz with 3 ms jitter, shown after 16.7 ms. No Configure: steady play, unchanged.
    (
        "c-steady",
        [(600, 0, 0, 0, 0, 0), (592, 8, 0, 0, 0, 0)],
        [(600, 0, 0, 0, 0, 0), (592, 8, 0, 0, 0, 0)],
        [0, 0],
    ),
    // Shown after 33 ms: two in flight carry 60/s, so depth 3 keeps every frame. Depth 2
    // is the capacity boundary: one per 33 ms, under any policy.
    (
        "c-slow-glass",
        [(600, 0, 0, 0, 0, 0), (303, 297, 0, 0, 0, 0)],
        [(600, 0, 0, 0, 0, 0), (303, 297, 0, 0, 0, 0)],
        [0, 0],
    ),
    // Shown after 40 ms (the mini window): the glass takes 2 per 40 ms = 50/s at depth 3.
    (
        "c-mini",
        [(499, 101, 0, 0, 0, 0), (250, 350, 0, 0, 0, 0)],
        [(499, 101, 0, 0, 0, 0), (250, 350, 0, 0, 0, 0)],
        [0, 0],
    ),
    // 60.0 Hz against a 59.94 Hz display for 60 s: the display takes 3.6 fewer.
    (
        "c-beat",
        [(3597, 3, 0, 0, 0, 0), (1799, 1801, 0, 0, 0, 0)],
        [(3597, 3, 0, 0, 0, 0), (1799, 1801, 0, 0, 0, 0)],
        [0, 0],
    ),
    // Visible with no shown callback for 0.2 s and a 30 ms first call: the slow call used
    // to close the layer and drop frames as `LayerStuck`; now they wait, newest wins.
    (
        "b-short",
        [(228, 0, 0, 12, 0, 0), (227, 6, 0, 7, 0, 0)],
        [(229, 0, 0, 0, 0, 0), (228, 1, 0, 0, 0, 0)],
        [11, 11],
    ),
    // The same for 1.2 s: the probe re-opens the layer at 0.5 s, the stale rule lets one
    // frame out every 100 ms, and the rest are `Settling` until the first shown callback.
    (
        "b-long",
        [(180, 29, 0, 31, 0, 0), (175, 39, 0, 26, 0, 0)],
        [(176, 0, 0, 0, 0, 0), (175, 1, 0, 0, 0, 0)],
        [64, 64],
    ),
    // Shown callbacks never come: one frame per 100 ms (the stale rule) while settling,
    // then the usual cap from `SETTLE_MAX_US` on.
    (
        "b-lost-callback",
        [(78, 42, 0, 0, 0, 0), (70, 50, 0, 0, 0, 0)],
        [(71, 0, 0, 0, 0, 0), (70, 0, 0, 0, 0, 0)],
        [49, 50],
    ),
    // A slow first call and no pipeline: closed until the probe, which used to drop every
    // frame as `LayerStuck`; now the newest waits for the probe.
    (
        "a-startup",
        [(27, 0, 0, 36, 0, 2), (27, 0, 0, 36, 0, 2)],
        [(28, 0, 0, 0, 0, 2), (28, 0, 0, 0, 0, 2)],
        [35, 35],
    ),
    (
        "d-handover",
        [(900, 0, 0, 0, 0, 0), (900, 0, 0, 0, 0, 0)],
        [(900, 0, 0, 0, 0, 0), (900, 0, 0, 0, 0, 0)],
        [0, 0],
    ),
    // Three frames in 2 ms every 50 ms: the third waits for the first one shown. At depth
    // 2 the second is replaced by the third.
    (
        "d-burst",
        [(300, 0, 0, 0, 0, 0), (200, 100, 0, 0, 0, 0)],
        [(300, 0, 0, 0, 0, 0), (200, 100, 0, 0, 0, 0)],
        [0, 0],
    ),
];

#[test]
fn traces_pin_the_numbers() {
    for (name, _before, [deep, shallow], settling) in PINS {
        for ((depth, want), settled) in [(3, deep), (2, shallow)].into_iter().zip(settling) {
            let o = trace(depth, name);
            assert_eq!(pinned(&o), want, "{name} at depth {depth}");
            assert_eq!(o.n(Skip::Settling), settled, "{name} at depth {depth}");
            assert!(o.order_ok, "{name} at depth {depth}: drawn out of order");
            assert_eq!(o.real_drops(), want.1 + want.3 + want.4 + want.5);
            assert_eq!(
                o.replaced,
                want.1 + want.2 + settled,
                "{name}: every PoolFull and Settling is a replacement"
            );
        }
    }
}

/// The settling gate is for the window, not for play: traces without `Configure` or
/// `Visible` come out exactly as they did before it.
#[test]
fn steady_play_and_the_mini_window_are_unchanged_by_settling() {
    for (name, before, after, settling) in PINS {
        if name.starts_with("c-") || name.starts_with("d-") {
            assert_eq!(before, after, "{name}");
            assert_eq!(settling, [0, 0], "{name}");
        }
    }
}

/// While settling at most one frame is on its way to the glass, as long as the callbacks
/// that free drawables come (the stale rule lets one more out per 100 ms when they do not).
#[test]
fn settling_keeps_one_drawable_in_flight() {
    for depth in [3, 2] {
        for name in ["b-short", "a-startup", "a-backlog", "a-warm"] {
            let o = trace(depth, name);
            assert!(o.max_in_flight_settling <= 1, "{name} at {depth}: {o:?}");
        }
    }
}

#[test]
fn the_decode_callback_never_waits_for_a_drawable() {
    // Before PR 5 a full ledger held the callback for the whole 4 ms. Now only a slow
    // `nextDrawable` of its own can keep it.
    for depth in [3, 2] {
        for name in [
            "c-steady",
            "c-slow-glass",
            "c-mini",
            "c-beat",
            "d-burst",
            "d-handover",
        ] {
            assert_eq!(trace(depth, name).max_block_us, ASK_US, "{name} at {depth}");
        }
    }
}

#[test]
fn with_timely_callbacks_in_flight_stays_within_the_cap_plus_extra() {
    for depth in [3, 2] {
        for name in [
            "c-steady",
            "c-slow-glass",
            "c-mini",
            "c-beat",
            "d-burst",
            "d-handover",
        ] {
            let o = trace(depth, name);
            let extra = if name == "d-handover" { FG_EXTRA } else { 0 };
            let cap = depth as u32 - 1 + extra;
            assert!(
                o.max_in_flight <= cap,
                "{name} at depth {depth}: {}",
                o.max_in_flight
            );
        }
    }
    // Lost callbacks: the stale rule lets more out than the cap. Unchanged.
    assert!(trace(3, "b-lost-callback").max_in_flight > 2);
}

/// Letting every frame claim one drawable beyond the cap (`depth` on their way, the pool's
/// all) only moves the wait into `nextDrawable`: with callbacks 40 ms and more after the
/// claim, that call blocks past the 20 ms slow limit and closes the layer. The cap stays.
#[test]
fn claiming_the_whole_pool_trades_replacements_for_a_stuck_layer() {
    let run = |depth, glass, extra| {
        Trace::new(depth)
            .frames(60.0, 3_000, 7, 0, 10.0)
            .glass(Glass::After(glass))
            .cap_extra(extra)
            .run()
    };
    assert_eq!(pinned(&run(3, 33_000, 0)), (600, 0, 0, 0, 0, 0));
    assert_eq!(pinned(&run(3, 33_000, 1)), (600, 0, 0, 0, 0, 0));
    assert_eq!(pinned(&run(3, 40_000, 0)), (499, 101, 0, 0, 0, 0));
    let all = run(3, 40_000, 1);
    // Closed as slow 118 times; each shown callback re-opens it before a probe is due.
    assert_eq!(pinned(&all), (482, 0, 0, 118, 0, 0));
    assert_eq!(pinned(&run(2, 33_000, 1)), (281, 1, 0, 318, 0, 0));
}

/// Seeded random traces at both depths: two threads, both kinds, every hold and extra, slow
/// and refused calls, late callbacks, missing pipelines, fresh tries, hiding and probes.
/// The harness asserts on every run that each frame ends exactly once (conservation), at
/// most one draw is outstanding, `PoolFull` comes only from a newer frame, every
/// `wake_at` is in the future, the gate matches the frozen rules, and no draw is left
/// outstanding. Checked here: real frames drawn in order, and no frame stays held while
/// it could be drawn for longer than the present thread takes to wake.
#[test]
fn random_traces_keep_the_invariants() {
    for seed in 1..=200u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for depth in [3, 2] {
            let mut t = Trace::new(depth).glass(Glass::After(5_000 + rng.below(45_000)));
            let mut at = 0;
            for _ in 0..200 {
                at += rng.below(20_000);
                let thread = rng.below(2) as usize;
                let kind = if rng.below(3) == 0 {
                    Kind::Generated
                } else {
                    Kind::Real
                };
                let holds = [0, FG_GENERATED_HOLD, 4_000, FG_REAL_HOLD];
                let hold = holds[rng.below(4) as usize];
                t = t.arrive(at, thread, kind, hold, rng.below(2) as u32);
            }
            for _ in 0..3 {
                let from = rng.below(at);
                t.slow_asks.push((from, rng.below(40_000)));
                t.refusals.push((from, from + rng.below(30_000)));
                t.blackouts.push((from, from + rng.below(300_000)));
                let fresh =
                    [Event::Visible { hold_kept: None }, Event::Configure][rng.below(2) as usize];
                t = t.at(rng.below(at), fresh);
            }
            if rng.below(4) == 0 {
                let from = rng.below(at);
                t = t.at(from, Event::Hidden).at(
                    from + rng.below(200_000),
                    Event::Visible { hold_kept: None },
                );
            }
            t.no_pipeline = rng.below(3) as u32;
            t.probe_gets = rng.below(2) == 0;
            let o = t.run();
            assert!(o.order_ok, "seed {seed} depth {depth}");
            assert!(
                o.max_idle_held_us <= WAKE_US,
                "seed {seed} depth {depth}: {o:?}"
            );
        }
    }
}

/// Random traces with callbacks that always come within 50 ms: never more than
/// `depth - 1 + extra` in flight, and a held real frame waits at most until a drawable is
/// shown (no stale rule needed).
#[test]
fn random_timely_traces_stay_within_the_cap() {
    for seed in 1..=200u64 {
        let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
        for depth in [3, 2] {
            let glass = 5_000 + rng.below(45_000);
            let mut t = Trace::new(depth).glass(Glass::After(glass));
            let mut at = 0;
            let mut max_extra = 0;
            for _ in 0..300 {
                at += rng.below(25_000);
                let extra = rng.below(2) as u32;
                max_extra = max_extra.max(extra);
                t = t.arrive(at, rng.below(2) as usize, Kind::Real, 0, extra);
            }
            let o = t.run();
            assert!(
                o.max_in_flight <= depth as u32 - 1 + max_extra,
                "seed {seed}: {o:?}"
            );
            assert!(
                o.max_held_us <= glass + WAKE_US + ASK_US,
                "seed {seed}: {o:?}"
            );
            assert!(
                o.order_ok && o.max_idle_held_us <= WAKE_US,
                "seed {seed}: {o:?}"
            );
        }
    }
}
