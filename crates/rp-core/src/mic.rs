//! Mic flow (`docs/rp-core-api.md`): MIC_CONNECT once per session, at start if
//! `cfg.microphone`, otherwise on the first unmute; each is followed by MIC_TOGGLE. Later
//! toggles send only MIC_TOGGLE. Frames are accepted only after MIC_CONNECT and while unmuted.
//! (The two MIC_TOGGLE(unmuted) right after the session id are sent by `rp_proto::ctrl`.)

use crate::lock;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MicCmd {
    Connect,
    Toggle { muted: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MicState {
    connected: bool,
    muted: bool,
}

impl MicState {
    pub(crate) fn new(microphone: bool) -> (Self, Vec<MicCmd>) {
        if microphone {
            (Self { connected: true, muted: false }, vec![MicCmd::Connect, MicCmd::Toggle { muted: false }])
        } else {
            (Self { connected: false, muted: true }, vec![])
        }
    }

    pub(crate) fn set_muted(&mut self, muted: bool) -> Vec<MicCmd> {
        if !self.connected {
            if muted {
                return vec![];
            }
            *self = Self { connected: true, muted: false };
            return vec![MicCmd::Connect, MicCmd::Toggle { muted: false }];
        }
        if muted == self.muted {
            return vec![];
        }
        self.muted = muted;
        vec![MicCmd::Toggle { muted }]
    }

    pub(crate) fn accepts(&self) -> bool {
        self.connected && !self.muted
    }

    /// The console session was re-established (1440p fallback / codec retry): it has never
    /// seen MIC_CONNECT, so replay the current state.
    pub(crate) fn replay(&self) -> Vec<MicCmd> {
        if self.connected { vec![MicCmd::Connect, MicCmd::Toggle { muted: self.muted }] } else { vec![] }
    }
}

/// Mic frames buffered for the rx thread; oldest dropped beyond this.
pub(crate) const MIC_QUEUE: usize = 8;

/// The mic as the app and the stream loop share it: the state, an open flag the loop reads
/// without a lock, and the frames waiting for the rx thread. A frame never outlives a mute.
pub(crate) struct MicLine {
    state: Mutex<MicState>,
    /// `state.accepts()`, readable without the lock.
    open: AtomicBool,
    frames: Mutex<VecDeque<[u8; 40]>>,
}

impl MicLine {
    pub(crate) fn new(state: MicState) -> Self {
        MicLine {
            open: AtomicBool::new(state.accepts()),
            state: Mutex::new(state),
            frames: Mutex::new(VecDeque::with_capacity(MIC_QUEUE)),
        }
    }

    /// Queues a frame, dropping the oldest beyond [`MIC_QUEUE`]; dropped while closed.
    pub(crate) fn push_frame(&self, frame: &[u8; 40]) {
        if !self.is_open() {
            return;
        }
        let mut q = lock(&self.frames);
        // Again under the lock: a mute that landed since the check above has cleared the queue,
        // and this frame must not outlive it (the stream loop keeps a closed mic's queue as is,
        // so it would go out after the next unmute). `set_muted` stores `open` before it takes
        // this lock, so the store is visible here once it has cleared.
        if !self.is_open() {
            return;
        }
        if q.len() >= MIC_QUEUE {
            q.pop_front();
        }
        q.push_back(*frame);
    }

    /// The commands for the console (see [`MicState::set_muted`]). Muting clears the queue.
    pub(crate) fn set_muted(&self, muted: bool) -> Vec<MicCmd> {
        let mut m = lock(&self.state);
        let cmds = m.set_muted(muted);
        self.open.store(m.accepts(), Ordering::Relaxed);
        drop(m);
        if muted {
            lock(&self.frames).clear();
        }
        cmds
    }

    /// Connected and unmuted. Never locks.
    pub(crate) fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    /// Moves the queued frames to the end of `out`. Closed, the queue is empty (muting
    /// clears it, pushes are refused), so this skips the lock.
    pub(crate) fn drain_into(&self, out: &mut Vec<[u8; 40]>) {
        if self.is_open() {
            out.extend(lock(&self.frames).drain(..));
        }
    }

    /// See [`MicState::replay`].
    pub(crate) fn replay(&self) -> Vec<MicCmd> {
        lock(&self.state).replay()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MicCmd::*;

    fn open_mic() -> MicLine {
        MicLine::new(MicState::new(true).0)
    }

    /// A mute between `push_frame`'s first check and its lock: the queue was already
    /// cleared, so the frame must not land in it, or it would go out after the next unmute.
    #[test]
    fn a_frame_racing_a_mute_never_survives_it() {
        let mic = open_mic();
        assert!(mic.is_open());
        std::thread::scope(|sc| {
            let held = lock(&mic.frames);
            // Passes the open check, then waits for the lock.
            let pusher = sc.spawn(|| mic.push_frame(&[7; 40]));
            std::thread::sleep(std::time::Duration::from_millis(50));
            // The mute: closes, then clears (here, an empty queue, under the lock it waits for).
            mic.open.store(false, Ordering::Relaxed);
            drop(held);
            pusher.join().unwrap();
        });
        assert!(lock(&mic.frames).is_empty());
        // Open, frames still queue.
        let _ = mic.set_muted(false);
        mic.push_frame(&[1; 40]);
        let mut out = vec![];
        mic.drain_into(&mut out);
        assert_eq!(out, [[1; 40]]);
        mic.push_frame(&[2; 40]);
        let _ = mic.set_muted(true);
        assert!(lock(&mic.frames).is_empty());
    }

    #[test]
    fn the_queue_keeps_the_newest_frames() {
        let mic = open_mic();
        for i in 0..MIC_QUEUE as u8 + 3 {
            mic.push_frame(&[i; 40]);
        }
        let mut out = vec![];
        mic.drain_into(&mut out);
        assert_eq!(out.len(), MIC_QUEUE);
        assert_eq!(out[0], [3; 40]);
    }

    #[test]
    fn connect_on_first_unmute_then_toggles_only() {
        let (mut m, cmds) = MicState::new(false);
        assert!(cmds.is_empty());
        assert!(!m.accepts(), "frames before MIC_CONNECT are dropped");
        assert_eq!(m.set_muted(true), []);
        assert!(!m.accepts());
        assert_eq!(m.set_muted(false), [Connect, Toggle { muted: false }]);
        assert!(m.accepts());
        assert_eq!(m.set_muted(false), []);
        assert_eq!(m.set_muted(true), [Toggle { muted: true }]);
        assert!(!m.accepts(), "frames while muted are dropped");
        assert_eq!(m.set_muted(false), [Toggle { muted: false }], "no second MIC_CONNECT");
        assert!(m.accepts());
    }

    #[test]
    fn microphone_on_start_connects_immediately() {
        let (mut m, cmds) = MicState::new(true);
        assert_eq!(cmds, [Connect, Toggle { muted: false }]);
        assert!(m.accepts());
        assert_eq!(m.set_muted(true), [Toggle { muted: true }]);
        assert_eq!(m.replay(), [Connect, Toggle { muted: true }]);
        assert_eq!(MicState::new(false).0.replay(), []);
    }

    /// Frames through the session-level filter and one packetizer: frame_index stays continuous
    /// across a mute.
    #[test]
    fn packetizer_index_is_continuous_across_mutes() {
        let (mut m, _) = MicState::new(false);
        let mut pk = rp_proto::mic::MicPacketizer::new(rp_proto::target::Target::Ps5_1);
        let mut sent = vec![];
        let mut feed = |m: &MicState, n: usize, sent: &mut Vec<u16>| {
            for _ in 0..n {
                if m.accepts()
                    && let Some(p) = pk.push(&[7u8; 40])
                {
                    sent.push(u16::from_be_bytes([p.buf[1], p.buf[2]]));
                }
            }
        };
        feed(&m, 3, &mut sent);
        m.set_muted(false);
        feed(&m, 2, &mut sent);
        m.set_muted(true);
        feed(&m, 5, &mut sent);
        m.set_muted(false);
        feed(&m, 2, &mut sent);
        assert_eq!(sent, [0, 1, 2, 3]);
    }
}
