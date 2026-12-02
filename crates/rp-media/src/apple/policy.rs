//! The present policy: whether a frame that wants a drawable draws now, is held for one or is
//! given up, and why. A pure state machine over the [`DrawableLedger`] and the layer's stuck
//! state; `present::Flight` is its adapter: it keeps the policy and the one held frame under
//! one mutex, reads the clock, calls `nextDrawable`, renders and runs the present thread, which
//! also runs the recovery probe when the policy says so. Nothing here reads a clock, takes a
//! lock or touches the layer.
//!
//! Hold until replaced. A frame that finds every drawable in flight, or another frame being
//! drawn, is held ([`Decision::Wait`]) and its thread goes on at once. A newer frame replaces
//! it ([`Step::evicted`], [`Skip::PoolFull`] for a real frame); a drawable reported shown
//! frees it ([`Step::kick`]: the present thread sends [`Event::Poll`] and draws it). A real
//! frame has no deadline of its own: it leaves when drawn, when replaced, or when the
//! ledger's stale rule forgives claims whose callbacks never came ([`PresentPolicy::wake_at`]).
//! A generated frame may wait only its `hold_us`: shown late it is worse than none.
//!
//! Settling. After [`Event::Visible`] and [`Event::Configure`] (which the sink sends before its
//! first frame, so a stream starts settling) at most one
//! drawable is in flight, whatever the depth, until a drawable reaches the glass
//! ([`Event::Shown`] with `presented`) or [`SETTLE_MAX_US`] has passed since the first frame after
//! it (`Configure` comes before the first IDR, which may take seconds). A frame that finds the
//! layer closed while settling is held instead of given up, and a held frame replaced while
//! settling is [`Skip::Settling`], which is not a drop: the window was not showing frames yet.
//!
//! The `drawing` latch: at most one frame is between [`Decision::Draw`] and its end
//! ([`Event::Drawn`], [`Event::Refused`] or a failed [`Event::Asked`]), so frames are drawn in
//! the order they came whichever thread brought them. `Drawn` hands a held frame straight back
//! as the next `Draw` on the same thread when a drawable is free.
//!
//! The recovery probe. A slow `nextDrawable` closes the layer until a drawable is shown or a
//! probe gets one. [`Event::Poll`] answers [`Decision::Probe`] every [`RECOVERY_PROBE_US`] while
//! it stays closed and the sink is not hidden; the present thread asks for a drawable, drops
//! it, and reports [`Event::Probed`].
//!
//! It also decides what a decoded frame does while the sink is hidden (`set_presenting(false)`):
//! the newest is kept for the moment presenting resumes, and any it replaces is passed over.

use core::time::Duration;

use super::ledger::{Asked, DrawableLedger};
use crate::skip::Skip;

/// Microseconds since the sink's epoch (`Shared::us`).
pub(super) type Us = u64;

/// The longest the settling gate stays shut: above the longest settle measured after a Space
/// change (1.2 s), so a shown callback that never comes cannot keep the gate shut for long.
pub(super) const SETTLE_MAX_US: Us = 1_500_000;

/// How often the recovery probe asks a layer closed as slow for a drawable.
pub(super) const RECOVERY_PROBE_US: Us = 500_000;

/// A frame, as the adapter numbers them. The policy never sees the image.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct FrameId(pub u64);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// A decoded frame of the stream.
    Real,
    /// A frame made by frame generation: losing one loses no stream frame.
    Generated,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Event {
    /// New stream parameters: the layer gets a fresh try, and the gate settles.
    Configure,
    /// The sink presents again: the layer gets a fresh try, the gate settles, and the frame
    /// kept while hidden is shown. `hold_kept`: the id to hold it under for the present thread
    /// ([`Decision::HoldKept`]); `None` when the sink has no present thread and the caller
    /// shows it ([`Decision::ShowKept`]).
    Visible { hold_kept: Option<FrameId> },
    /// The sink stops presenting (`set_presenting(false)`): decoded frames are kept or passed
    /// over instead of shown, and a held real frame becomes the kept one
    /// ([`Decision::KeepHeld`]); a held generated frame is given up ([`Skip::GeneratedLate`]).
    /// The layer's stuck state and a frame being drawn are left as they are.
    Hidden,
    /// The decoder output a frame, before it goes to any present path. `keepable`: the adapter
    /// can keep it while hidden (false without a presenter, where there is no image).
    Decoded { keepable: bool },
    /// A frame wants a drawable. A generated frame may be held up to `hold_us` (a real one has
    /// no deadline); it may claim `extra` drawables beyond the usual limit (see
    /// [`DrawableLedger::cap`]), but never while settling.
    Frame {
        id: FrameId,
        kind: Kind,
        hold_us: u32,
        extra: u32,
    },
    /// The present thread looks for a held frame to draw, or a probe to run.
    Poll,
    /// `nextDrawable` returned for the frame answered [`Decision::Draw`], after `took_us`
    /// (rounded up, so "slower than the limit" means what it did on the unrounded time).
    Asked {
        id: FrameId,
        took_us: u64,
        got: bool,
    },
    /// The frame was presented.
    Drawn { id: FrameId },
    /// The frame got a drawable but was not presented, for `why`.
    Refused { id: FrameId, why: Skip },
    /// The presented handler ran: a drawable was given back. `presented`: it reached the glass
    /// (`presentedTime` above 0), which ends settling; otherwise it was skipped.
    Shown { presented: bool },
    /// The recovery probe's `nextDrawable` returned, with a drawable or not.
    Probed { got: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Decision {
    /// Nothing for the caller to do.
    Idle,
    /// Frame `id` holds a drawable claim: take a drawable and draw it. It is the event's own
    /// frame, or the held one (from [`Event::Poll`] or [`Event::Drawn`]).
    Draw { id: FrameId },
    /// The event's frame is held: the adapter keeps it in its slot and the thread goes on.
    Wait,
    /// The event's own frame is given up for this reason (already [`Skip::GeneratedLate`] for
    /// a generated frame); its claim, if it had one, is given back.
    Skip(Skip),
    /// Ask the layer for a drawable, release it unpresented, and report [`Event::Probed`]
    /// (from [`Event::Poll`] only).
    Probe,
    /// A decoded frame goes on to the present path.
    Show,
    /// Hidden: keep the decoded frame for [`Event::Visible`]. `replaced`: it takes the place of
    /// a kept one, which is passed over (`skipped_hidden`).
    Keep { replaced: bool },
    /// Hidden, and the decoded frame cannot be kept: passed over (`skipped_hidden`). On
    /// [`Event::Visible`]: the kept frame is passed over, because the held one is newer.
    PassOver,
    /// Presenting resumed: the caller shows the frame kept while hidden.
    ShowKept,
    /// Presenting resumed: the frame kept while hidden is now the held one, under the id the
    /// event gave; the present thread draws it.
    HoldKept,
    /// Hiding: the held frame becomes the kept one (replacing any kept, `skipped_hidden`).
    KeepHeld,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Step {
    pub decision: Decision,
    /// The held frame this event ended, and why: replaced by a newer frame, out of time, or
    /// found the layer stuck when its turn came.
    pub evicted: Option<(FrameId, Skip)>,
    /// The present thread has something to do now or by [`PresentPolicy::wake_at`]: wake it so
    /// it sends [`Event::Poll`] then.
    pub kick: bool,
}

/// What the stats and the tests read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Snapshot {
    /// Not presenting: the display link pauses, frame generation gives due frames up.
    pub hidden: bool,
    /// Closed by a slow `nextDrawable`: only a shown drawable, a probe or a fresh try re-opens.
    pub slow: bool,
    /// At most one drawable in flight until one reaches the glass.
    pub settling: bool,
    /// `nextDrawable` calls made by recovery probes (`SinkStats::layer_probes`).
    pub probes: u64,
    /// Probes that got a drawable and re-opened the layer (`SinkStats::layer_recoveries`).
    pub recoveries: u64,
}

/// Whether the layer may be asked for a drawable.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Gate {
    Open,
    /// Refused at once: not asked again before `until`.
    Stuck {
        until: Us,
    },
    /// Answered slowly: not asked again until a drawable is shown, the probe gets one or the
    /// sink starts over. A call that blocked once may block for a second the next time.
    /// `probe_at`: when the next probe is due; `None` while one is running.
    Slow {
        probe_at: Option<Us>,
    },
}

impl Gate {
    fn closed(self, now: Us) -> bool {
        match self {
            Gate::Open => false,
            Gate::Stuck { until } => now < until,
            Gate::Slow { .. } => true,
        }
    }
}

/// The settling gate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Settle {
    /// Frames draw up to the ledger's cap.
    Open,
    /// Settling, and no frame has come since it began: [`SETTLE_MAX_US`] runs from the first.
    Pending,
    /// One drawable in flight until one reaches the glass, or until this time.
    Until(Us),
}

/// The frame the adapter keeps while hidden, and where it came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kept {
    None,
    /// Decoded while hidden: newer than any frame decided before hiding.
    Decoded,
    /// The frame that was held when the sink hid.
    Held(FrameId),
}

/// The frame between [`Decision::Draw`] and its end.
#[derive(Clone, Copy, Debug)]
struct Drawing {
    id: FrameId,
    kind: Kind,
}

/// The frame held for a drawable.
#[derive(Clone, Copy, Debug)]
struct Held {
    id: FrameId,
    kind: Kind,
    extra: u32,
    /// A generated frame's deadline; a real frame has none.
    until: Option<Us>,
}

#[derive(Debug)]
pub(super) struct PresentPolicy {
    ledger: DrawableLedger,
    gate: Gate,
    settle: Settle,
    drawing: Option<Drawing>,
    held: Option<Held>,
    /// Between [`Event::Hidden`] and [`Event::Visible`].
    hidden: bool,
    /// The frame the adapter keeps for [`Event::Visible`].
    kept: Kept,
    probes: u64,
    recoveries: u64,
}

impl PresentPolicy {
    /// A policy for a layer with `depth` drawables (see [`DrawableLedger::depth`]). It starts
    /// open: it does not know the time yet, and the sink's `configure` sends
    /// [`Event::Configure`], which settles, before the first frame can be decoded.
    pub(super) fn new(depth: usize) -> Self {
        Self {
            ledger: DrawableLedger::new(depth),
            gate: Gate::Open,
            settle: Settle::Open,
            drawing: None,
            held: None,
            hidden: false,
            kept: Kept::None,
            probes: 0,
            recoveries: 0,
        }
    }

    pub(super) fn snapshot(&self) -> Snapshot {
        Snapshot {
            hidden: self.hidden,
            slow: matches!(self.gate, Gate::Slow { .. }),
            settling: self.settle != Settle::Open,
            probes: self.probes,
            recoveries: self.recoveries,
        }
    }

    /// When the present thread should send [`Event::Poll`] if nothing wakes it first: the
    /// moment the held frame can be decided (a claim for it would succeed with no drawable
    /// shown, the layer re-opens, settling times out, or a generated frame's deadline) or the
    /// next recovery probe is due, whichever is first (0: now). `None` when there is nothing to
    /// wait for, or a frame is being drawn (its end hands the held frame on). After a `Poll`
    /// that answered [`Decision::Idle`] it is in the future.
    pub(super) fn wake_at(&self) -> Option<Us> {
        let probe = match self.gate {
            Gate::Slow { probe_at } if !self.hidden => probe_at,
            _ => None,
        };
        let held = self
            .held
            .filter(|_| self.drawing.is_none())
            .and_then(|held| self.held_due(held));
        [probe, held].into_iter().flatten().min()
    }

    /// When the held frame's turn can come: see [`PresentPolicy::wake_at`].
    fn held_due(&self, held: Held) -> Option<Us> {
        let free = self.ledger.free_at(self.cap(held.extra));
        let due = match self.settle {
            Settle::Open => Some(free),
            settling => {
                // Held while the layer is closed: until it re-opens, or settling ends and the
                // usual rule gives the frame up.
                let open = match self.gate {
                    Gate::Open => Some(free),
                    Gate::Stuck { until } => Some(free.max(until)),
                    Gate::Slow { .. } => None,
                };
                let ends = match settling {
                    Settle::Until(ends) => Some(ends),
                    _ => None,
                };
                [open, ends].into_iter().flatten().min()
            }
        };
        [due, held.until].into_iter().flatten().min()
    }

    pub(super) fn step(&mut self, now: Us, event: Event) -> Step {
        self.age(now);
        let mut step = Step {
            decision: Decision::Idle,
            evicted: None,
            kick: false,
        };
        step.decision = match event {
            Event::Configure => {
                self.fresh_try(now);
                Decision::Idle
            }
            Event::Visible { hold_kept } => {
                self.fresh_try(now);
                self.hidden = false;
                match (core::mem::replace(&mut self.kept, Kept::None), hold_kept) {
                    (Kept::None, _) => Decision::Idle,
                    (_, None) => Decision::ShowKept,
                    // A frame held now came in while hidden, decided before the sink hid: older
                    // than a frame decoded while hidden, newer than the one held at hiding.
                    (Kept::Held(kept), Some(_))
                        if self.held.is_some_and(|held| held.id.0 > kept.0) =>
                    {
                        Decision::PassOver
                    }
                    (_, Some(id)) => {
                        if let Some(old) = self.held.take() {
                            step.evicted = Some((old.id, reason(old.kind, Skip::Settling)));
                        }
                        self.held = Some(Held {
                            id,
                            kind: Kind::Real,
                            extra: 0,
                            until: None,
                        });
                        self.start_settling(now);
                        Decision::HoldKept
                    }
                }
            }
            Event::Hidden => {
                self.hidden = true;
                match self.held.take() {
                    Some(held) if held.kind == Kind::Real => {
                        self.kept = Kept::Held(held.id);
                        Decision::KeepHeld
                    }
                    // A generated frame is never kept: shown on `Visible` it would go through
                    // the present path as a stream frame.
                    Some(held) => {
                        step.evicted = Some((held.id, Skip::GeneratedLate));
                        Decision::Idle
                    }
                    None => Decision::Idle,
                }
            }
            Event::Decoded { keepable } => match (self.hidden, keepable) {
                (false, _) => Decision::Show,
                (true, false) => Decision::PassOver,
                (true, true) => Decision::Keep {
                    replaced: core::mem::replace(&mut self.kept, Kept::Decoded) != Kept::None,
                },
            },
            Event::Frame {
                id,
                kind,
                hold_us,
                extra,
            } => {
                self.start_settling(now);
                // Newest wins: a held frame is older than this one, whatever happens to it.
                if let Some(old) = self.held.take() {
                    let why = if self.settling() {
                        Skip::Settling
                    } else {
                        Skip::PoolFull
                    };
                    step.evicted = Some((old.id, reason(old.kind, why)));
                }
                let until = (kind == Kind::Generated).then(|| now + u64::from(hold_us));
                let held = Held {
                    id,
                    kind,
                    extra,
                    until,
                };
                match self.try_draw(now, held) {
                    Some(decision) => decision,
                    None if until.is_some_and(|until| now >= until) => {
                        Decision::Skip(Skip::GeneratedLate)
                    }
                    None => {
                        self.held = Some(held);
                        Decision::Wait
                    }
                }
            }
            Event::Poll => match self.next_held(now, &mut step) {
                Decision::Idle => self.probe_due(now),
                decision => decision,
            },
            Event::Asked { id, took_us, got } => {
                match Asked::of(Duration::from_micros(took_us), got) {
                    Asked::Fine => {}
                    Asked::Slow => {
                        if !matches!(self.gate, Gate::Slow { .. }) {
                            let probe_at = Some(now.saturating_add(RECOVERY_PROBE_US));
                            self.gate = Gate::Slow { probe_at };
                        }
                    }
                    Asked::Refused { retry_in } => {
                        let until = now.saturating_add(retry_in.as_micros() as u64);
                        self.gate = Gate::Stuck { until };
                    }
                }
                let drawing = self.drawing.filter(|d| d.id == id);
                // Only a frame answered `Draw` asks; one unknown here would be a frame that
                // got a drawable and is counted nowhere.
                debug_assert!(drawing.is_some(), "Asked for unknown frame {id:?}");
                match drawing {
                    Some(_) if got => Decision::Draw { id },
                    Some(d) => self.give_up(d, Skip::LayerRefused),
                    None => Decision::Idle,
                }
            }
            Event::Drawn { id } => {
                if self.drawing.is_some_and(|d| d.id == id) {
                    self.drawing = None;
                    self.next_held(now, &mut step)
                } else {
                    Decision::Idle
                }
            }
            Event::Refused { id, why } => match self.drawing.filter(|d| d.id == id) {
                Some(d) => self.give_up(d, why),
                None => Decision::Idle,
            },
            Event::Shown { presented } => {
                self.gate = Gate::Open; // drawables are moving again
                self.ledger.shown(now);
                if presented {
                    self.settle = Settle::Open; // a frame reached the glass
                }
                Decision::Idle
            }
            Event::Probed { got } => {
                self.probes += 1;
                if matches!(self.gate, Gate::Slow { .. }) {
                    self.gate = if got {
                        self.recoveries += 1;
                        Gate::Open
                    } else {
                        let probe_at = Some(now.saturating_add(RECOVERY_PROBE_US));
                        Gate::Slow { probe_at }
                    };
                }
                Decision::Idle
            }
        };
        // The present thread sends `Poll` and `Probed`: it needs no wake for itself.
        let own = matches!(event, Event::Poll | Event::Probed { .. });
        step.kick = !own && self.wake_at().is_some();
        step
    }

    /// Lets time pass: settling that has run its course ends, and a refusal's retry time that
    /// has come re-opens the layer.
    fn age(&mut self, now: Us) {
        if let Settle::Until(until) = self.settle
            && now >= until
        {
            self.settle = Settle::Open;
        }
        if let Gate::Stuck { until } = self.gate
            && now >= until
        {
            self.gate = Gate::Open;
        }
    }

    /// A new layer or a sink presenting again: the layer gets a fresh try and the gate settles,
    /// its time limit running from the first frame (from now if one is held already).
    fn fresh_try(&mut self, now: Us) {
        self.gate = Gate::Open;
        self.settle = Settle::Pending;
        if self.held.is_some() {
            self.start_settling(now);
        }
    }

    /// A frame came while settling had not started its clock: it runs from `now`.
    fn start_settling(&mut self, now: Us) {
        if self.settle == Settle::Pending {
            self.settle = Settle::Until(now.saturating_add(SETTLE_MAX_US));
        }
    }

    fn settling(&self) -> bool {
        self.settle != Settle::Open
    }

    /// How many drawables a frame allowed `extra` may have in flight: one while settling.
    fn cap(&self, extra: u32) -> u32 {
        if self.settling() {
            1
        } else {
            self.ledger.cap(extra)
        }
    }

    /// [`Decision::Probe`] when the layer is closed as slow, the sink is shown and the probe is
    /// due; the probe is then running until [`Event::Probed`].
    fn probe_due(&mut self, now: Us) -> Decision {
        match self.gate {
            Gate::Slow { probe_at: Some(at) } if !self.hidden && now >= at => {
                self.gate = Gate::Slow { probe_at: None };
                Decision::Probe
            }
            _ => Decision::Idle,
        }
    }

    /// Claims a drawable for `frame` unless a frame is being drawn or none is free (`None`:
    /// the caller holds it). While settling, a closed layer holds the frame too. Otherwise a
    /// claim granted while the layer is closed is given straight back: it moves the ledger's
    /// stale clock all the same.
    fn try_draw(&mut self, now: Us, frame: Held) -> Option<Decision> {
        if self.drawing.is_some() || (self.settling() && self.gate.closed(now)) {
            return None;
        }
        if !self.ledger.claim(now, self.cap(frame.extra)) {
            return None;
        }
        if self.gate.closed(now) {
            self.ledger.release();
            return Some(Decision::Skip(reason(frame.kind, Skip::LayerStuck)));
        }
        self.drawing = Some(Drawing {
            id: frame.id,
            kind: frame.kind,
        });
        Some(Decision::Draw { id: frame.id })
    }

    /// The held frame's turn, if nothing is being drawn: drawn, given up (in `step.evicted`)
    /// or still held.
    fn next_held(&mut self, now: Us, step: &mut Step) -> Decision {
        let Some(held) = self.held.filter(|_| self.drawing.is_none()) else {
            return Decision::Idle;
        };
        if held.until.is_some_and(|until| now >= until) {
            self.held = None;
            step.evicted = Some((held.id, Skip::GeneratedLate));
            return Decision::Idle;
        }
        match self.try_draw(now, held) {
            None => Decision::Idle,
            Some(Decision::Skip(why)) => {
                self.held = None;
                step.evicted = Some((held.id, why));
                Decision::Idle
            }
            Some(draw) => {
                self.held = None;
                draw
            }
        }
    }

    /// Ends the frame being drawn, which holds a claim, for `why`.
    fn give_up(&mut self, drawing: Drawing, why: Skip) -> Decision {
        self.ledger.release();
        self.drawing = None;
        Decision::Skip(reason(drawing.kind, why))
    }
}

/// The reason a frame of `kind` given up for `why` is counted under: a generated frame is
/// never a stream drop.
fn reason(kind: Kind, why: Skip) -> Skip {
    match kind {
        Kind::Real => why,
        Kind::Generated => Skip::GeneratedLate,
    }
}

#[cfg(test)]
mod tests;
