//! The session's state shared between [`crate::Session`] (any app thread) and the session's own
//! threads. Each part has one owner with its own invariant (and lock); the pairs that must
//! change together (stop and the input thread's wakeup, the end flag and the `Ended` event, a
//! mic change and its ctrl commands) are one call here.

use crate::events::EventQueue;
use crate::input::InputLine;
use crate::mic::{MicLine, MicState};
use crate::netcheck::Link;
use crate::{CtrlCmd, Picture, SessionError, SessionEvent, lock, passcode};
use rp_proto::target::Console;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub(crate) struct Inner {
    life: Lifecycle,
    events: Arc<EventQueue>,
    ctrl: CtrlCmds,
    mic: MicLine,
    /// Controller states for the input thread.
    input: InputLine,
    visible: Visibility,
    /// Mute/volume for the audio sink, which the rx thread owns.
    audio: rp_audio::AudioControl,
    /// The DualSense haptics switch and strength, for the session's `HapticsOut`.
    haptics: rp_audio::HapticsControl,
    /// Set by the shell for the verdict text.
    link: rp_net::AtomicLink,
    console: ConsoleCell,
    /// The console's login passcode request and the person's answer.
    passcode: passcode::Exchange,
    picture: PictureSlot,
}

impl Inner {
    pub(crate) fn new(
        events: Arc<EventQueue>,
        cmd_tx: mpsc::Sender<CtrlCmd>,
        mic: MicState,
        audio: rp_audio::AudioControl,
    ) -> Self {
        Inner {
            life: Lifecycle::default(),
            events,
            ctrl: CtrlCmds(Mutex::new(cmd_tx)),
            mic: MicLine::new(mic),
            input: InputLine::new(),
            visible: Visibility::default(),
            audio,
            haptics: rp_audio::HapticsControl::default(),
            link: rp_net::AtomicLink::default(),
            console: ConsoleCell::default(),
            passcode: passcode::Exchange::default(),
            picture: PictureSlot::default(),
        }
    }

    /// Asks every loop to end, and wakes the input thread so it sees it.
    pub(crate) fn stop(&self) {
        self.life.stop.store(true, Ordering::SeqCst);
        self.input.wake();
    }

    pub(crate) fn stopped(&self) -> bool {
        self.life.stopped()
    }

    /// Sleeps for `d`; false if `stop()` came first.
    pub(crate) fn sleep_unless_stopped(&self, d: Duration) -> bool {
        self.life.sleep_unless_stopped(d)
    }

    /// Pushes the last event, `Ended`.
    pub(crate) fn end(&self, error: Option<SessionError>) {
        self.life.ended.store(true, Ordering::SeqCst);
        self.events.push(SessionEvent::Ended { error });
    }

    /// Stopped, or already ended.
    pub(crate) fn over(&self) -> bool {
        self.life.ended.load(Ordering::SeqCst) || self.stopped()
    }

    pub(crate) fn events(&self) -> &Arc<EventQueue> {
        &self.events
    }

    pub(crate) fn send_ctrl(&self, cmds: impl IntoIterator<Item = CtrlCmd>) {
        self.ctrl.send(cmds)
    }

    /// A new channel for a new ctrl thread; commands sent from now on go to it.
    pub(crate) fn reopen_ctrl(&self) -> mpsc::Receiver<CtrlCmd> {
        self.ctrl.reopen()
    }

    /// Mutes or unmutes the mic and queues the ctrl commands that tell the console.
    pub(crate) fn set_mic_muted(&self, muted: bool) {
        self.send_ctrl(self.mic.set_muted(muted).into_iter().map(CtrlCmd::Mic));
    }

    /// Queues the mic's state again, for a console session that has never seen it.
    pub(crate) fn replay_mic(&self) {
        self.send_ctrl(self.mic.replay().into_iter().map(CtrlCmd::Mic));
    }

    pub(crate) fn mic(&self) -> &MicLine {
        &self.mic
    }

    pub(crate) fn input(&self) -> &InputLine {
        &self.input
    }

    /// The flag the decode thread reads to skip present.
    pub(crate) fn visibility(&self) -> Visibility {
        self.visible.clone()
    }

    pub(crate) fn set_video_visible(&self, visible: bool) {
        self.visible.set(visible)
    }

    pub(crate) fn audio(&self) -> &rp_audio::AudioControl {
        &self.audio
    }

    pub(crate) fn haptics(&self) -> &rp_audio::HapticsControl {
        &self.haptics
    }

    pub(crate) fn set_link(&self, link: Link) {
        self.link.set(link)
    }

    pub(crate) fn link(&self) -> Link {
        self.link.get()
    }

    /// Written once by the session thread, when the reach has learned it.
    pub(crate) fn set_console(&self, console: Console) {
        self.console.set(console)
    }

    pub(crate) fn console(&self) -> Console {
        self.console.get()
    }

    pub(crate) fn passcode(&self) -> &passcode::Exchange {
        &self.passcode
    }

    pub(crate) fn picture(&self) -> &PictureSlot {
        &self.picture
    }
}

/// Stop and end: `stop` is asked for from any thread and every loop checks it; `ended` is set
/// once `Ended` has been pushed.
#[derive(Default)]
struct Lifecycle {
    stop: AtomicBool,
    ended: AtomicBool,
}

impl Lifecycle {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn sleep_unless_stopped(&self, d: Duration) -> bool {
        let until = Instant::now() + d;
        while Instant::now() < until {
            if self.stopped() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50).min(until.saturating_duration_since(Instant::now())));
        }
        !self.stopped()
    }
}

/// UI visibility. While false the sink keeps decoding (references stay current) but skips
/// present; no IDR is needed on return. Read by the decode thread, which owns the sink.
#[derive(Clone)]
pub(crate) struct Visibility(Arc<AtomicBool>);

impl Default for Visibility {
    fn default() -> Self {
        Visibility(Arc::new(AtomicBool::new(true)))
    }
}

impl Visibility {
    fn set(&self, visible: bool) {
        self.0.store(visible, Ordering::Release);
    }

    pub(crate) fn get(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// The session's console model, written once by the session thread and read from any thread.
/// A PS5 until the reach learns otherwise.
#[derive(Default)]
struct ConsoleCell(AtomicBool);

impl ConsoleCell {
    fn set(&self, console: Console) {
        self.0.store(console == Console::Ps4, Ordering::Relaxed);
    }

    fn get(&self) -> Console {
        if self.0.load(Ordering::Relaxed) { Console::Ps4 } else { Console::Ps5 }
    }
}

/// Commands for the ctrl thread of the current stream, queued from any thread.
struct CtrlCmds(Mutex<mpsc::Sender<CtrlCmd>>);

impl CtrlCmds {
    fn send(&self, cmds: impl IntoIterator<Item = CtrlCmd>) {
        let tx = lock(&self.0);
        for c in cmds {
            let _ = tx.send(c);
        }
    }

    fn reopen(&self) -> mpsc::Receiver<CtrlCmd> {
        let (tx, rx) = mpsc::channel();
        *lock(&self.0) = tx;
        rx
    }
}

/// The latest [`crate::Session::change_picture`] not yet applied.
#[derive(Default)]
pub(crate) struct PictureSlot {
    slot: Mutex<Option<Picture>>,
    /// `slot.is_some()`, for the stream loop, which checks it without the lock.
    pending: AtomicBool,
}

impl PictureSlot {
    /// A later request replaces one not yet applied.
    pub(crate) fn request(&self, p: Picture) {
        let mut slot = lock(&self.slot);
        *slot = Some(p);
        self.pending.store(true, Ordering::SeqCst);
    }

    pub(crate) fn take(&self) -> Option<Picture> {
        let mut slot = lock(&self.slot);
        self.pending.store(false, Ordering::SeqCst);
        slot.take()
    }

    /// A request is waiting. Never locks.
    pub(crate) fn pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }
}
