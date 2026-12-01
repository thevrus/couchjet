//! The event thread: the only caller of `EventSink::on_event`.
//!
//! Producers push into a bounded queue and never block on the sink. When the queue is full,
//! `Stats` events and reports are dropped; state events (and rumble/trigger updates, whose
//! latest value matters) are always queued. `Ended` closes the queue: it is the last event
//! delivered, and anything pushed after it is ignored.
//!
//! Two ways in, one order out. [`EventQueue::push`] takes a mutex. The stream loop (the rx
//! thread, which pushes rumble from the packet path) holds an [`EventTx`] instead: an SPSC
//! ring it pushes into without a lock. Taking the ring puts [`Item::ToRing`] in the queue and
//! handing it back puts [`Item::Back`] in the ring, so the event thread reads the ring exactly
//! between the two, and the sink sees events in the order the session thread pushed them.

use crate::{EventSink, Report, ReportHook, SessionEvent, lock};
use rtrb::{Consumer, Producer, RingBuffer};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::Thread;

/// Items held before droppable ones are refused.
pub(crate) const CAPACITY: usize = 32;

/// Ring slots. Pushes leave the last one free for [`Item::Back`].
const RING: usize = 2 * CAPACITY;

pub(crate) enum Item {
    Event(SessionEvent),
    Report(Box<Report>),
    /// In the queue: read the ring next, until [`Item::Back`].
    ToRing,
    /// In the ring: the stream loop handed it back; return to the queue.
    Back,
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
}

pub(crate) struct EventQueue {
    state: Mutex<State>,
    cv: Condvar,
    /// The ring's producer while no [`EventTx`] holds it.
    ring: Mutex<Option<Producer<Item>>>,
    /// The event thread, woken by ring pushes.
    consumer: OnceLock<Thread>,
    /// Droppable items the ring refused (a backlog of `CAPACITY` or more).
    ring_drops: AtomicU64,
    /// State items that found the ring full and waited in the [`EventTx`] spill instead.
    ring_spills: AtomicU64,
    /// An [`EventTx`] holds the ring. For the debug check in [`EventQueue::push`]; debug builds only.
    #[cfg(debug_assertions)]
    ring_held: std::sync::atomic::AtomicBool,
}

impl EventQueue {
    /// Returns false if the item was dropped (queue full and droppable, or already closed).
    fn push_item(&self, item: Item) -> bool {
        let mut s = lock(&self.state);
        if s.closed {
            return false;
        }
        if item.droppable() && s.items.len() >= CAPACITY {
            s.dropped += 1;
            return false;
        }
        if matches!(item, Item::Event(SessionEvent::Ended { .. })) {
            s.closed = true;
        }
        s.items.push_back(item);
        self.cv.notify_one();
        true
    }

    /// Rule: no mutex push while an [`EventTx`] holds the ring. The event thread reads only
    /// the ring until the holder hands it back, so this event would wait for the stream to
    /// end (stats would drop, state events pile up meanwhile). Checked in debug builds.
    pub(crate) fn push(&self, ev: SessionEvent) -> bool {
        #[cfg(debug_assertions)]
        self.check_ring_free();
        self.push_item(Item::Event(ev))
    }

    /// The same rule as [`EventQueue::push`].
    pub(crate) fn push_report(&self, r: Report) -> bool {
        #[cfg(debug_assertions)]
        self.check_ring_free();
        self.push_item(Item::Report(Box::new(self.stamp(r))))
    }

    /// Fills in the ring's counters.
    fn stamp(&self, mut r: Report) -> Report {
        r.event_ring_drops = self.ring_drops.load(Ordering::Relaxed);
        r.event_ring_spills = self.ring_spills.load(Ordering::Relaxed);
        r
    }

    #[cfg(debug_assertions)]
    fn check_ring_free(&self) {
        debug_assert!(
            !self.ring_held.load(Ordering::Relaxed),
            "rp-core: EventQueue::push while an EventTx holds the ring; push through the EventTx"
        );
    }

    /// The lock-free way in for the stream loop, for as long as the returned [`EventTx`]
    /// lives. Rule: while it holds the ring, nothing pushes through [`EventQueue::push`] (that
    /// event would wait until the ring is handed back); push through the `EventTx`.
    /// If the ring is unavailable (already held, queue closed, no event thread, or the
    /// event thread has not yet read the last holder's `Back`), the [`EventTx`] pushes through
    /// the mutex instead. Taking only an empty ring is what keeps a slot free for `Back`.
    pub(crate) fn ring_tx(self: &Arc<Self>) -> EventTx {
        let mut tx = EventTx { q: self.clone(), ring: None, spill: VecDeque::new() };
        let Some(wake) = self.consumer.get().cloned() else { return tx };
        let mut slot = lock(&self.ring);
        if let Some(p) = slot.take_if(|p| p.slots() == RING) {
            if self.push_item(Item::ToRing) {
                tx.ring = Some((p, wake));
                #[cfg(debug_assertions)]
                self.ring_held.store(true, Ordering::Relaxed);
                tx.spill.reserve(CAPACITY);
            } else {
                *slot = Some(p);
            }
        }
        tx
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
}

/// The stream loop's way in: pushes never lock, block or allocate (short of a spill past
/// `CAPACITY`). Dropping it hands the ring back.
pub(crate) struct EventTx {
    q: Arc<EventQueue>,
    /// None: every push goes through the queue's mutex.
    ring: Option<(Producer<Item>, Thread)>,
    /// State items that found the ring full, oldest first; they go in before anything newer.
    spill: VecDeque<Item>,
}

impl EventTx {
    pub(crate) fn push(&mut self, ev: SessionEvent) {
        self.push_item(Item::Event(ev));
    }

    pub(crate) fn push_report(&mut self, r: Report) {
        let r = self.q.stamp(r);
        self.push_item(Item::Report(Box::new(r)));
    }

    /// Moves spilled items on into the ring as it frees up. Once per stream-loop pass, so a
    /// spilled rumble does not wait for the next push; a branch when nothing is spilled.
    pub(crate) fn flush(&mut self) {
        if self.spill.is_empty() {
            return;
        }
        if let Some((p, wake)) = self.ring.as_mut() {
            let before = self.spill.len();
            flush(p, &mut self.spill);
            if self.spill.len() < before {
                wake.unpark();
            }
        }
    }

    fn push_item(&mut self, item: Item) {
        let Some((p, wake)) = self.ring.as_mut() else {
            self.q.push_item(item);
            return;
        };
        if !self.spill.is_empty() {
            flush(p, &mut self.spill);
        }
        let free = p.slots();
        if item.droppable() {
            // As the queue: refused once the event thread is CAPACITY behind.
            if RING - free >= CAPACITY || !self.spill.is_empty() {
                self.q.ring_drops.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let _ = p.push(item);
        } else if free > 1 && self.spill.is_empty() {
            let _ = p.push(item);
        } else {
            self.q.ring_spills.fetch_add(1, Ordering::Relaxed);
            self.spill.push_back(item);
        }
        wake.unpark();
    }
}

/// Moves spilled items into the ring while it has room, keeping the last slot free.
fn flush(p: &mut Producer<Item>, spill: &mut VecDeque<Item>) {
    while !spill.is_empty()
        && p.slots() > 1
        && let Some(i) = spill.pop_front()
    {
        let _ = p.push(i);
    }
}

impl Drop for EventTx {
    fn drop(&mut self) {
        let Some((mut p, wake)) = self.ring.take() else { return };
        flush(&mut p, &mut self.spill);
        // Into the slot pushes leave free. What still did not fit follows through the queue,
        // ahead of anything the session thread pushes after this.
        let _ = p.push(Item::Back);
        for i in self.spill.drain(..) {
            self.q.push_item(i);
        }
        // After Back and the spill: from here on, mutex pushes are in order again.
        #[cfg(debug_assertions)]
        self.q.ring_held.store(false, Ordering::Relaxed);
        *lock(&self.q.ring) = Some(p);
        wake.unpark();
    }
}

/// The event thread's side: the queue, and the ring between `ToRing` and `Back`.
struct Reader {
    q: Arc<EventQueue>,
    ring: Consumer<Item>,
    in_ring: bool,
}

impl Reader {
    fn next(&mut self) -> Option<Item> {
        loop {
            if self.in_ring {
                match self.ring.pop() {
                    Ok(Item::Back) => self.in_ring = false,
                    Ok(i) => return Some(i),
                    // Every ring push unparks this thread after it lands.
                    Err(_) => std::thread::park(),
                }
            } else {
                match self.q.pop()? {
                    Item::ToRing => self.in_ring = true,
                    i => return Some(i),
                }
            }
        }
    }
}

pub(crate) fn spawn(sink: Arc<dyn EventSink>, mut report: Option<ReportHook>) -> Arc<EventQueue> {
    let (producer, consumer) = RingBuffer::new(RING);
    let q = Arc::new(EventQueue {
        state: Mutex::default(),
        cv: Condvar::new(),
        ring: Mutex::new(Some(producer)),
        consumer: OnceLock::new(),
        ring_drops: AtomicU64::new(0),
        ring_spills: AtomicU64::new(0),
        #[cfg(debug_assertions)]
        ring_held: std::sync::atomic::AtomicBool::new(false),
    });
    let mut reader = Reader { q: q.clone(), ring: consumer, in_ring: false };
    let r = std::thread::Builder::new().name("rp-events".into()).spawn(move || {
        crate::qos::set_current(crate::qos::Qos::UserInitiated);
        while let Some(item) = reader.next() {
            match item {
                Item::Event(ev) => sink.on_event(ev),
                Item::Report(r) => {
                    if let Some(f) = report.as_mut() {
                        f(&r)
                    }
                }
                Item::ToRing | Item::Back => {}
            }
        }
    });
    match r {
        Ok(h) => {
            let _ = q.consumer.set(h.thread().clone());
        }
        // Without an event thread nothing could ever be delivered; fail loudly.
        Err(e) => panic!("rp-core: cannot spawn the event thread: {e}"),
    }
    q
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SessionError, SessionStats};
    use std::sync::mpsc;
    use std::time::Duration;

    /// Blocks inside `on_event` until released, then records everything.
    struct SlowSink {
        gate: Mutex<bool>,
        cv: Condvar,
        seen: Mutex<Vec<SessionEvent>>,
        done: Mutex<Option<mpsc::Sender<()>>>,
    }

    impl EventSink for SlowSink {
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
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(SlowSink {
            gate: Mutex::new(false),
            cv: Condvar::new(),
            seen: Mutex::new(vec![]),
            done: Mutex::new(Some(tx)),
        });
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

    fn gated() -> (Arc<SlowSink>, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(SlowSink {
            gate: Mutex::new(false),
            cv: Condvar::new(),
            seen: Mutex::new(vec![]),
            done: Mutex::new(Some(tx)),
        });
        (sink, rx)
    }

    fn rumble(i: u8) -> SessionEvent {
        SessionEvent::Rumble(rp_proto::feedback::Rumble { left: i, right: 0 })
    }

    #[test]
    fn the_ring_keeps_push_order_and_drops_only_stats() {
        let (sink, done) = gated();
        let q = spawn(sink.clone(), None);
        // The event thread takes this one and blocks in the sink.
        assert!(q.push(SessionEvent::Connecting));
        std::thread::sleep(Duration::from_millis(20));
        let mut tx = q.ring_tx();
        assert!(tx.ring.is_some());
        tx.push(SessionEvent::Streaming { width: 1280, height: 720, codec: crate::Codec::H265, hdr: false });
        // Backlog of 1: CAPACITY - 1 stats fit, the rest are dropped.
        for _ in 0..200 {
            tx.push(SessionEvent::Stats(SessionStats::default()));
        }
        // State events never drop: RING - CAPACITY - 1 fit, the rest wait in the spill.
        for i in 0..100 {
            tx.push(rumble(i));
        }
        assert_eq!(q.ring_drops.load(Ordering::Relaxed), 200 - (CAPACITY as u64 - 1));
        assert_eq!(q.ring_spills.load(Ordering::Relaxed), 100 - (RING - CAPACITY - 1) as u64);
        drop(tx);
        // The event thread is still behind: the next stream pushes through the mutex, after
        // what the first one left.
        let mut tx = q.ring_tx();
        assert!(tx.ring.is_none());
        tx.push(rumble(200));
        drop(tx);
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

    fn wait_for(sink: &SlowSink, n: usize) {
        let t = std::time::Instant::now();
        while sink.seen.lock().unwrap().len() < n {
            assert!(t.elapsed() < Duration::from_secs(5), "only {} of {n} delivered", sink.seen.lock().unwrap().len());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn flush_moves_the_spill_on_without_another_push() {
        let (sink, done) = gated();
        let q = spawn(sink.clone(), None);
        assert!(q.push(SessionEvent::Connecting));
        std::thread::sleep(Duration::from_millis(20));
        let mut tx = q.ring_tx();
        for i in 0..100 {
            tx.push(rumble(i));
        }
        assert_eq!(tx.spill.len(), 100 - (RING - 1));
        *sink.gate.lock().unwrap() = true;
        sink.cv.notify_all();
        wait_for(&sink, RING);
        // Still holding the ring: only flush can deliver the rest.
        tx.flush();
        assert!(tx.spill.is_empty());
        wait_for(&sink, 101);
        drop(tx);
        assert!(q.push(SessionEvent::Ended { error: None }));
        done.recv_timeout(Duration::from_secs(5)).expect("Ended delivered");
        let seen = sink.seen.lock().unwrap();
        assert_eq!(seen[1..101], (0..100).map(rumble).collect::<Vec<_>>()[..]);
    }

    /// A live producer and an ungated event thread: every state event arrives, in order.
    #[test]
    fn a_live_producer_loses_and_reorders_nothing() {
        const N: usize = 5000;
        struct Collect(Mutex<Vec<SessionEvent>>, Mutex<Option<mpsc::Sender<()>>>);
        impl EventSink for Collect {
            fn on_event(&self, ev: SessionEvent) {
                let end = matches!(ev, SessionEvent::Ended { .. });
                self.0.lock().unwrap().push(ev);
                if end && let Some(tx) = self.1.lock().unwrap().take() {
                    tx.send(()).unwrap();
                }
            }
        }
        let numbered = |i: usize| SessionEvent::Rumble(rp_proto::feedback::Rumble { left: (i >> 8) as u8, right: i as u8 });
        let (dtx, done) = mpsc::channel();
        let sink = Arc::new(Collect(Mutex::new(vec![]), Mutex::new(Some(dtx))));
        let q = spawn(sink.clone(), None);
        q.push(SessionEvent::Connecting);
        let producer = {
            let q = q.clone();
            std::thread::spawn(move || {
                // Two streams, as across a reconnect; the loop flushes each pass.
                for half in [0..N / 2, N / 2..N] {
                    let mut tx = q.ring_tx();
                    for i in half {
                        tx.push(numbered(i));
                        if i % 7 == 0 {
                            tx.flush();
                        }
                    }
                    drop(tx);
                    q.push(SessionEvent::Reconnecting);
                }
                q.push(SessionEvent::Ended { error: None });
            })
        };
        producer.join().unwrap();
        done.recv_timeout(Duration::from_secs(10)).expect("Ended delivered");
        let mut want = vec![SessionEvent::Connecting];
        want.extend((0..N / 2).map(numbered));
        want.push(SessionEvent::Reconnecting);
        want.extend((N / 2..N).map(numbered));
        want.push(SessionEvent::Reconnecting);
        want.push(SessionEvent::Ended { error: None });
        assert_eq!(*sink.0.lock().unwrap(), want);
    }

    /// The rule on `EventQueue::push`: not while an `EventTx` holds the ring.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "EventQueue::push while an EventTx holds the ring")]
    fn a_mutex_push_while_the_ring_is_held_trips_the_debug_check() {
        struct Null;
        impl EventSink for Null {
            fn on_event(&self, _: SessionEvent) {}
        }
        let q = spawn(Arc::new(Null), None);
        let tx = q.ring_tx();
        assert!(tx.ring.is_some());
        q.push(SessionEvent::Reconnecting);
    }

    /// What the rule prevents, in release builds: a mutex push made while the ring is held
    /// reaches the sink only after the `EventTx` is dropped.
    #[cfg(not(debug_assertions))]
    #[test]
    fn a_mutex_push_while_the_ring_is_held_waits_for_the_hand_back() {
        let (sink, done) = gated();
        *sink.gate.lock().unwrap() = true;
        let q = spawn(sink.clone(), None);
        let mut tx = q.ring_tx();
        assert!(tx.ring.is_some());
        q.push(SessionEvent::Reconnecting);
        tx.push(rumble(1));
        wait_for(&sink, 1);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(*sink.seen.lock().unwrap(), vec![rumble(1)]);
        drop(tx);
        wait_for(&sink, 2);
        q.push(SessionEvent::Ended { error: None });
        done.recv_timeout(Duration::from_secs(5)).expect("Ended delivered");
        assert_eq!(sink.seen.lock().unwrap()[..2], [rumble(1), SessionEvent::Reconnecting]);
    }

    #[test]
    fn reports_carry_the_ring_counters() {
        struct Null;
        impl EventSink for Null {
            fn on_event(&self, _: SessionEvent) {}
        }
        let (rtx, rrx) = mpsc::channel();
        let q = spawn(Arc::new(Null), Some(Box::new(move |r: &Report| rtx.send(r.event_ring_drops).unwrap())));
        q.ring_drops.fetch_add(3, Ordering::Relaxed);
        let mut tx = q.ring_tx();
        tx.push_report(Report::default());
        assert_eq!(rrx.recv_timeout(Duration::from_secs(5)).unwrap(), 3);
        drop(tx);
        // Once the event thread has read `Back`, the next stream gets the ring again.
        let t = std::time::Instant::now();
        while q.ring_tx().ring.is_none() {
            assert!(t.elapsed() < Duration::from_secs(5), "ring never came back");
            std::thread::sleep(Duration::from_millis(1));
        }
        q.push(SessionEvent::Ended { error: None });
    }

    #[test]
    fn reports_go_to_the_hook_on_the_event_thread() {
        struct Null;
        impl EventSink for Null {
            fn on_event(&self, _: SessionEvent) {}
        }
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
