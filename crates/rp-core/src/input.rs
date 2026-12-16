//! Controller states from [`crate::Session::set_controller`] to the `rp-input` thread.
//!
//! The input thread can be late (it shares the Takion lock with the rx thread), so one slot
//! would lose a press and release that both land before it reads. Only states whose history
//! fields differ are queued; stick, motion, trigger depth and touch position changes overwrite
//! the newest queued state, so the console still sees the latest analog values.

use crate::lock;
use rp_proto::controller::ControllerState;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// Queued edges between two reads. 32 is many seconds of human button presses.
pub(crate) const INPUT_QUEUE: usize = 32;

/// Fixed ring, no allocation. Full: the oldest state is dropped (the console then diffs past
/// it), the newest is always kept.
pub(crate) struct InputQueue {
    buf: [ControllerState; INPUT_QUEUE],
    head: usize,
    len: usize,
}

/// Same buttons, trigger pressed or not, and touch contacts: `FeedbackSender` records no
/// press or release between the two, so the newer can replace the older.
fn same_edges(a: &ControllerState, b: &ControllerState) -> bool {
    a.buttons == b.buttons
        && (a.l2 != 0) == (b.l2 != 0)
        && (a.r2 != 0) == (b.r2 != 0)
        && a.touches.iter().zip(&b.touches).all(|(p, n)| p.active == n.active && (!p.active || p.id == n.id))
}

impl InputQueue {
    pub(crate) fn new() -> Self {
        Self { buf: [ControllerState::idle(); INPUT_QUEUE], head: 0, len: 0 }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn push(&mut self, s: &ControllerState) {
        if self.len > 0 {
            let tail = &mut self.buf[(self.head + self.len - 1) % INPUT_QUEUE];
            if same_edges(tail, s) {
                *tail = *s;
                return;
            }
        }
        if self.len == INPUT_QUEUE {
            self.head = (self.head + 1) % INPUT_QUEUE;
            self.len -= 1;
        }
        self.buf[(self.head + self.len) % INPUT_QUEUE] = *s;
        self.len += 1;
    }

    pub(crate) fn pop(&mut self) -> Option<ControllerState> {
        if self.len == 0 {
            return None;
        }
        let s = self.buf[self.head];
        self.head = (self.head + 1) % INPUT_QUEUE;
        self.len -= 1;
        Some(s)
    }

    /// The newest state, emptying the ring. For a new stream: presses made while it was not
    /// connected are not replayed to the console as a burst, only where the pad is now.
    pub(crate) fn take_latest(&mut self) -> Option<ControllerState> {
        let newest = (self.len > 0).then(|| self.buf[(self.head + self.len - 1) % INPUT_QUEUE]);
        self.len = 0;
        newest
    }

    pub(crate) fn take(&mut self) -> Self {
        std::mem::replace(self, Self::new())
    }
}

/// The queue as the app and the input thread share it, with the wakeup for new states.
pub(crate) struct InputLine {
    queue: Mutex<InputQueue>,
    cv: Condvar,
}

impl InputLine {
    pub(crate) fn new() -> Self {
        InputLine { queue: Mutex::new(InputQueue::new()), cv: Condvar::new() }
    }

    /// Queues a state and wakes the input thread.
    pub(crate) fn push(&self, s: &ControllerState) {
        lock(&self.queue).push(s);
        self.cv.notify_one();
    }

    /// Wakes the input thread to look at its stop flags.
    pub(crate) fn wake(&self) {
        self.cv.notify_all();
    }

    /// See [`InputQueue::take_latest`].
    pub(crate) fn take_latest(&self) -> Option<ControllerState> {
        lock(&self.queue).take_latest()
    }

    /// The queued states, oldest first, leaving the queue empty.
    pub(crate) fn take(&self) -> InputQueue {
        lock(&self.queue).take()
    }

    /// Sleeps until a new state, a [`InputLine::wake`], or `timeout()` passes; at once if a state is
    /// already queued. False if `stopped()` (checked under the queue lock): the thread is done.
    pub(crate) fn wait(&self, stopped: impl Fn() -> bool, timeout: impl FnOnce() -> Duration) -> bool {
        let q = lock(&self.queue);
        if stopped() {
            return false;
        }
        if q.is_empty() {
            let _ = self.cv.wait_timeout(q, timeout());
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rp_proto::controller::{BUTTON_CROSS, BUTTON_MOON, FeedbackSender, OutgoingFeedback, StateVersion};

    fn pad(buttons: u32, left_x: i16) -> ControllerState {
        ControllerState { buttons, left_x, ..ControllerState::idle() }
    }

    fn drain(q: &mut InputQueue) -> Vec<ControllerState> {
        std::iter::from_fn(|| q.pop()).collect()
    }

    /// A press and its release both queued before the input thread reads: the console must
    /// still get both history events (the tap), not just the final idle state.
    #[test]
    fn tap_between_reads_reaches_history() {
        let mut q = InputQueue::new();
        q.push(&pad(BUTTON_CROSS, 0));
        q.push(&pad(0, 0));
        let mut fs = FeedbackSender::new(StateVersion::V12, 0);
        for s in drain(&mut q) {
            fs.set_state(&s, 1);
        }
        let history = fs.poll(1).filter(|p| matches!(p, OutgoingFeedback::History { .. })).count();
        assert_eq!(history, 2, "press and release");
    }

    #[test]
    fn stick_only_moves_coalesce_to_latest() {
        let mut q = InputQueue::new();
        for x in 0..200 {
            q.push(&pad(BUTTON_CROSS, x));
        }
        assert_eq!(drain(&mut q), [pad(BUTTON_CROSS, 199)]);
    }

    #[test]
    fn edges_keep_order_and_carry_latest_sticks() {
        let mut q = InputQueue::new();
        q.push(&pad(BUTTON_CROSS, 1));
        q.push(&pad(BUTTON_CROSS, 2));
        q.push(&pad(BUTTON_CROSS | BUTTON_MOON, 3));
        q.push(&pad(BUTTON_MOON, 4));
        q.push(&pad(BUTTON_MOON, 5));
        q.push(&pad(0, 6));
        assert_eq!(
            drain(&mut q),
            [pad(BUTTON_CROSS, 2), pad(BUTTON_CROSS | BUTTON_MOON, 3), pad(BUTTON_MOON, 5), pad(0, 6)]
        );
    }

    #[test]
    fn trigger_pull_and_touch_down_are_edges() {
        let mut q = InputQueue::new();
        let pull = ControllerState { l2: 200, ..ControllerState::idle() };
        let deeper = ControllerState { l2: 255, ..ControllerState::idle() };
        let mut touch = ControllerState::idle();
        touch.start_touch(10, 10);
        q.push(&pull);
        q.push(&deeper);
        q.push(&ControllerState::idle());
        q.push(&touch);
        q.push(&ControllerState::idle());
        assert_eq!(drain(&mut q), [deeper, ControllerState::idle(), touch, ControllerState::idle()]);
    }

    /// Full: the oldest edge goes, order holds, and the newest state is never lost.
    #[test]
    fn full_queue_keeps_newest_in_order() {
        let mut q = InputQueue::new();
        let n = INPUT_QUEUE as i16 + 5;
        for i in 0..n {
            q.push(&pad(if i % 2 == 0 { BUTTON_CROSS } else { 0 }, i));
        }
        let got = drain(&mut q);
        assert_eq!(got.len(), INPUT_QUEUE);
        assert!(got.windows(2).all(|w| w[0].left_x + 1 == w[1].left_x));
        assert_eq!(got.last().map(|s| s.left_x), Some(n - 1));
    }

    /// Presses made during connect: only the newest state is kept, the queue is left empty.
    #[test]
    fn take_latest_returns_newest_and_empties() {
        let mut q = InputQueue::new();
        assert_eq!(q.take_latest(), None);
        q.push(&pad(BUTTON_CROSS, 0));
        q.push(&pad(0, 0));
        q.push(&pad(BUTTON_CROSS, 300));
        assert_eq!(q.take_latest(), Some(pad(BUTTON_CROSS, 300)));
        assert!(q.is_empty());
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn take_leaves_empty() {
        let mut q = InputQueue::new();
        q.push(&pad(BUTTON_CROSS, 0));
        let mut batch = q.take();
        assert!(q.is_empty());
        assert_eq!(drain(&mut batch), [pad(BUTTON_CROSS, 0)]);
    }
}
