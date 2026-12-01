//! The event thread: the only caller of `EventSink::on_event`.
//!
//! Producers push into a bounded queue and never block on the sink. When the queue is full,
//! `Stats` events and reports are dropped; state events (and rumble/trigger updates, whose
//! latest value matters) are always queued. `Ended` closes the queue: it is the last event
//! delivered, and anything pushed after it is ignored.
//!
//! Any thread pushes through [`EventQueue::push`], one lock and one wake per event. The stream
//! loop (the rx thread, which pushes rumble from the packet path) collects its events in an
//! [`EventBatch`] instead and flushes it once per pass: one lock and one wake for the lot, in
//! push order.

use crate::{EventSink, Report, ReportHook, SessionEvent, lock};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};

/// Items held before droppable ones are refused.
pub(crate) const CAPACITY: usize = 32;

enum Item {
    Event(SessionEvent),
    Report(Box<Report>),
}

impl Item {
    fn droppable(&self) -> bool {
        matches!(self, Item::Report(_) | Item::Event(SessionEvent::Stats(_)))
    }
}

#[derive(Default)]
struct State {
    items: VecDeque<Item>,
    closed: bool,
    dropped: u64,
    /// Condvar notifications, so a test can see that a batch wakes the event thread once.
    #[cfg(test)]
    wakes: u64,
}

impl State {
    /// The drop policy. Returns false if the item was dropped (queue full and droppable, or
    /// already closed).
    fn admit(&mut self, mut item: Item) -> bool {
        if self.closed {
            return false;
        }
        if item.droppable() && self.items.len() >= CAPACITY {
            self.dropped += 1;
            return false;
        }
        match &mut item {
            Item::Event(SessionEvent::Ended { .. }) => self.closed = true,
            // Stamped under the queue lock: the only release signal that the sink is too slow.
            Item::Report(r) => r.events_dropped = self.dropped,
            _ => {}
        }
        self.items.push_back(item);
        true
    }
}

pub(crate) struct EventQueue {
    state: Mutex<State>,
    cv: Condvar,
}

impl EventQueue {
    /// Wakes the event thread; `s` is the held lock.
    fn wake(&self, s: &mut State) {
        #[cfg(test)]
        {
            s.wakes += 1;
        }
        #[cfg(not(test))]
        let _ = s;
        self.cv.notify_one();
    }

    /// Returns false if the item was dropped (queue full and droppable, or already closed).
    fn push_item(&self, item: Item) -> bool {
        let mut s = lock(&self.state);
        let queued = s.admit(item);
        if queued {
            self.wake(&mut s);
        }
        queued
    }

    pub(crate) fn push(&self, ev: SessionEvent) -> bool {
        self.push_item(Item::Event(ev))
    }

    pub(crate) fn push_report(&self, r: Report) -> bool {
        self.push_item(Item::Report(Box::new(r)))
    }

    /// Moves every item of `items` in, in order, under one lock with at most one wake. Each
    /// item meets the same drop policy as [`EventQueue::push`]. Leaves `items` empty with its
    /// capacity, so the next batch does not allocate.
    fn push_all(&self, items: &mut Vec<Item>) {
        let mut s = lock(&self.state);
        let mut queued = false;
        for item in items.drain(..) {
            queued |= s.admit(item);
        }
        if queued {
            self.wake(&mut s);
        }
    }

    /// A batch for the stream loop that flushes into this queue.
    pub(crate) fn batch(self: &Arc<Self>) -> EventBatch {
        EventBatch { q: self.clone(), items: Vec::with_capacity(CAPACITY) }
    }

    /// Blocks for the next item in the queue; None once `Ended` has been taken.
    fn pop(&self) -> Option<Item> {
        let mut s = lock(&self.state);
        loop {
            if let Some(i) = s.items.pop_front() {
                return Some(i);
            }
            if s.closed {
                return None;
            }
            s = self.cv.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(test)]
    fn dropped(&self) -> u64 {
        self.state.lock().unwrap().dropped
    }

    #[cfg(test)]
    fn wakes(&self) -> u64 {
        self.state.lock().unwrap().wakes
    }
}

/// The stream loop's events since its last [`EventBatch::flush`]. Pushes neither lock nor
/// wake, and do not allocate once the Vec has grown to a pass's worth. Dropping it flushes, so
/// every way out of the stream loop delivers what it pushed before anything pushed after.
pub(crate) struct EventBatch {
    q: Arc<EventQueue>,
    items: Vec<Item>,
}

impl EventBatch {
    pub(crate) fn push(&mut self, ev: SessionEvent) {
        self.items.push(Item::Event(ev));
    }

    pub(crate) fn push_report(&mut self, r: Report) {
        self.items.push(Item::Report(Box::new(r)));
    }

    /// Once per stream-loop pass: hands the batch to the event thread with one lock and one
    /// wake. A branch when nothing was pushed.
    pub(crate) fn flush(&mut self) {
        if !self.items.is_empty() {
            self.q.push_all(&mut self.items);
        }
    }
}

impl Drop for EventBatch {
    fn drop(&mut self) {
        self.flush();
    }
}

pub(crate) fn spawn(sink: Arc<dyn EventSink>, mut report: Option<ReportHook>) -> Arc<EventQueue> {
    let q = Arc::new(EventQueue { state: Mutex::default(), cv: Condvar::new() });
    let reader = q.clone();
    let r = std::thread::Builder::new().name("rp-events".into()).spawn(move || {
        crate::qos::set_current(crate::qos::Qos::UserInitiated);
        while let Some(item) = reader.pop() {
            match item {
                Item::Event(ev) => sink.on_event(ev),
                Item::Report(r) => {
                    if let Some(f) = report.as_mut() {
                        f(&r)
                    }
                }
            }
        }
    });
    // Without an event thread nothing could ever be delivered; fail loudly.
    if let Err(e) = r {
        panic!("rp-core: cannot spawn the event thread: {e}");
    }
    q
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SessionError, SessionStats};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_report_carries_the_drop_count_when_queued() {
        let mut s = State { dropped: 5, ..Default::default() };
        assert!(s.admit(Item::Report(Box::default())));
        let Some(Item::Report(r)) = s.items.pop_back() else { panic!("report not queued") };
        assert_eq!(r.events_dropped, 5);
    }

    struct Null;
    impl EventSink for Null {
        fn on_event(&self, _: SessionEvent) {}
    }

    /// Records everything; while its gate is closed, `on_event` blocks.
    struct Recorder {
        gate: Mutex<bool>,
        cv: Condvar,
        seen: Mutex<Vec<SessionEvent>>,
        done: Mutex<Option<mpsc::Sender<()>>>,
    }

    impl EventSink for Recorder {
        fn on_event(&self, ev: SessionEvent) {
            let mut open = self.gate.lock().unwrap();
            while !*open {
                open = self.cv.wait(open).unwrap();
            }
            drop(open);
            let end = matches!(ev, SessionEvent::Ended { .. });
            self.seen.lock().unwrap().push(ev);
            if end && let Some(tx) = self.done.lock().unwrap().take() {
                tx.send(()).unwrap();
            }
        }
    }

    #[test]
    fn full_queue_drops_stats_never_state_events() {
        let (sink, rx) = gated();
        let q = spawn(sink.clone(), None);
        // The event thread takes this one and blocks in the sink.
        assert!(q.push(SessionEvent::Connecting));
        std::thread::sleep(Duration::from_millis(20));
        let stats = SessionEvent::Stats(SessionStats::default());
        let mut accepted = 0;
        for _ in 0..200 {
            accepted += q.push(stats.clone()) as usize;
        }
        assert_eq!(accepted, CAPACITY);
        assert!(q.dropped() >= 200 - CAPACITY as u64);
        // State events go in even though the queue is full.
        assert!(q.push(SessionEvent::Streaming { width: 1920, height: 1080, codec: crate::Codec::H265, hdr: false }));
        assert!(q.push(SessionEvent::Rumble(Default::default())));
        assert!(q.push(SessionEvent::Ended { error: Some(SessionError::ConnectionLost) }));
        // Closed: nothing after Ended.
        assert!(!q.push(SessionEvent::Reconnecting));
        *sink.gate.lock().unwrap() = true;
        sink.cv.notify_all();
        rx.recv_timeout(Duration::from_secs(5)).expect("Ended delivered");
        let seen = sink.seen.lock().unwrap();
        assert_eq!(seen.len(), 1 + CAPACITY + 3);
        assert_eq!(seen[0], SessionEvent::Connecting);
        assert!(matches!(seen[seen.len() - 3], SessionEvent::Streaming { .. }));
        assert!(matches!(seen.last(), Some(SessionEvent::Ended { error: Some(SessionError::ConnectionLost) })));
    }

    fn recorder(open: bool) -> (Arc<Recorder>, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(Recorder {
            gate: Mutex::new(open),
            cv: Condvar::new(),
            seen: Mutex::new(vec![]),
            done: Mutex::new(Some(tx)),
        });
        (sink, rx)
    }

    /// A recorder whose gate starts closed.
    fn gated() -> (Arc<Recorder>, mpsc::Receiver<()>) {
        recorder(false)
    }

    fn rumble(i: u8) -> SessionEvent {
        SessionEvent::Rumble(rp_proto::feedback::Rumble { left: i, right: 0 })
    }

    #[test]
    fn a_batch_keeps_push_order_and_drops_only_stats() {
        let (sink, done) = gated();
        let q = spawn(sink.clone(), None);
        // The event thread takes this one and blocks in the sink.
        assert!(q.push(SessionEvent::Connecting));
        std::thread::sleep(Duration::from_millis(20));
        let mut batch = q.batch();
        batch.push(SessionEvent::Streaming { width: 1280, height: 720, codec: crate::Codec::H265, hdr: false });
        // Backlog of 1: CAPACITY - 1 stats fit, the rest are dropped.
        for _ in 0..200 {
            batch.push(SessionEvent::Stats(SessionStats::default()));
        }
        // State events never drop.
        for i in 0..100 {
            batch.push(rumble(i));
        }
        batch.flush();
        assert_eq!(q.dropped(), 200 - (CAPACITY as u64 - 1));
        // Dropping the batch flushes what is left, ahead of what is pushed after it.
        batch.push(rumble(200));
        drop(batch);
        assert!(q.push(SessionEvent::Reconnecting));
        assert!(q.push(SessionEvent::Ended { error: None }));
        *sink.gate.lock().unwrap() = true;
        sink.cv.notify_all();
        done.recv_timeout(Duration::from_secs(5)).expect("Ended delivered");

        let seen = sink.seen.lock().unwrap();
        let mut want = vec![SessionEvent::Connecting];
        want.push(SessionEvent::Streaming { width: 1280, height: 720, codec: crate::Codec::H265, hdr: false });
        want.extend((1..CAPACITY).map(|_| SessionEvent::Stats(SessionStats::default())));
        want.extend((0..100).map(rumble));
        want.push(rumble(200));
        want.push(SessionEvent::Reconnecting);
        want.push(SessionEvent::Ended { error: None });
        assert_eq!(*seen, want);
    }

    #[test]
    fn a_pass_flushes_in_order_with_one_wake() {
        let (sink, done) = recorder(true);
        let q = spawn(sink.clone(), None);
        let mut batch = q.batch();
        // Nothing pushed: no wake.
        batch.flush();
        assert_eq!(q.wakes(), 0);
        for i in 0..10 {
            batch.push(rumble(i));
        }
        batch.push(SessionEvent::Ended { error: None });
        assert_eq!(q.wakes(), 0, "pushes into the batch do not wake");
        batch.flush();
        assert_eq!(q.wakes(), 1);
        done.recv_timeout(Duration::from_secs(5)).expect("Ended delivered");
        let mut want: Vec<_> = (0..10).map(rumble).collect();
        want.push(SessionEvent::Ended { error: None });
        assert_eq!(*sink.seen.lock().unwrap(), want);
    }

    /// A live stream loop, another thread pushing straight into the queue meanwhile, and an
    /// ungated event thread: every state event arrives, each producer's in its own order.
    #[test]
    fn live_producers_lose_and_reorder_nothing() {
        const N: usize = 5000;
        let numbered = |i: usize| SessionEvent::Rumble(rp_proto::feedback::Rumble { left: (i >> 8) as u8, right: i as u8 });
        // Left 100 and up: never one of `numbered`, whose left stays below 20.
        let direct = |i: usize| SessionEvent::Rumble(rp_proto::feedback::Rumble { left: 100, right: i as u8 });
        let (sink, done) = recorder(true);
        let q = spawn(sink.clone(), None);
        q.push(SessionEvent::Connecting);
        let other = {
            let q = q.clone();
            std::thread::spawn(move || {
                for i in 0..200 {
                    q.push(direct(i));
                }
            })
        };
        let stream = {
            let q = q.clone();
            std::thread::spawn(move || {
                // Two streams, as across a reconnect; the loop flushes each pass.
                for half in [0..N / 2, N / 2..N] {
                    let mut batch = q.batch();
                    for i in half {
                        batch.push(numbered(i));
                        if i % 7 == 0 {
                            batch.flush();
                        }
                    }
                    drop(batch);
                    q.push(SessionEvent::Reconnecting);
                }
            })
        };
        other.join().unwrap();
        stream.join().unwrap();
        q.push(SessionEvent::Ended { error: None });
        done.recv_timeout(Duration::from_secs(10)).expect("Ended delivered");
        let seen = sink.seen.lock().unwrap();
        let (from_other, from_stream): (Vec<_>, Vec<_>) =
            seen.iter().cloned().partition(|e| matches!(e, SessionEvent::Rumble(r) if r.left >= 100));
        assert_eq!(from_other, (0..200).map(direct).collect::<Vec<_>>());
        let mut want = vec![SessionEvent::Connecting];
        want.extend((0..N / 2).map(numbered));
        want.push(SessionEvent::Reconnecting);
        want.extend((N / 2..N).map(numbered));
        want.push(SessionEvent::Reconnecting);
        want.push(SessionEvent::Ended { error: None });
        assert_eq!(from_stream, want);
    }

    #[test]
    fn reports_go_to_the_hook_on_the_event_thread() {
        let (tx, rx) = mpsc::channel();
        let q = spawn(
            Arc::new(Null),
            Some(Box::new(move |r: &Report| {
                tx.send((r.last, std::thread::current().name().map(String::from))).unwrap()
            })),
        );
        q.push_report(Report { last: true, ..Default::default() });
        let (last, name) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(last);
        assert_eq!(name.as_deref(), Some("rp-events"));
        q.push(SessionEvent::Ended { error: None });
    }
}
