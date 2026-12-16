//! Controller state and its feedback wire encoding (sans-IO).
//!
//! Layouts in docs/protocol/takion.md section 5. Everything here is pure:
//! no sockets, no clocks, no heap. The caller supplies monotonic microseconds.
//!
//! Wrapping in Takion (done by the caller, not here): both outputs are fire-and-forget UDP packets
//! on the Takion socket, not DATA chunks. [`OutgoingFeedback::State`] becomes a packet of base type
//! 6 (FEEDBACK_STATE) and [`OutgoingFeedback::History`] one of base type 1 (FEEDBACK_HISTORY); the
//! `payload()` bytes are the plaintext that Takion encrypts in place and MACs.

// ---------------------------------------------------------------------------------------------
// Controller state
// ---------------------------------------------------------------------------------------------

/// The controller's buttons: the one place their wire bits and names are defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    Cross,
    Circle,
    Square,
    Triangle,
    Left,
    Right,
    Up,
    Down,
    L1,
    R1,
    L3,
    R3,
    Options,
    Create,
    Touchpad,
    Ps,
    L2,
    R2,
}

impl Button {
    pub const ALL: [Button; 18] = [Button::Cross, Button::Circle, Button::Square, Button::Triangle, Button::Left, Button::Right, Button::Up, Button::Down, Button::L1, Button::R1, Button::L3, Button::R3, Button::Options, Button::Create, Button::Touchpad, Button::Ps, Button::L2, Button::R2];

    /// The bit in [`ControllerState::buttons`]. The triggers are analog: their ids (bits 16 and 17)
    /// only name them in [`HistoryEvent::button`] and are never set in `buttons`.
    pub const fn bit(self) -> u32 {
        match self {
            Button::Cross => 1 << 0,
            Button::Circle => 1 << 1,
            Button::Square => 1 << 2,
            Button::Triangle => 1 << 3,
            Button::Left => 1 << 4,
            Button::Right => 1 << 5,
            Button::Up => 1 << 6,
            Button::Down => 1 << 7,
            Button::L1 => 1 << 8,
            Button::R1 => 1 << 9,
            Button::L3 => 1 << 10,
            Button::R3 => 1 << 11,
            Button::Options => 1 << 12,
            Button::Create => 1 << 13,
            Button::Touchpad => 1 << 14,
            Button::Ps => 1 << 15,
            Button::L2 => 1 << 16,
            Button::R2 => 1 << 17,
        }
    }

    pub fn is_trigger(self) -> bool {
        matches!(self, Button::L2 | Button::R2)
    }

    /// Lower-case name, as typed on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Button::Cross => "cross",
            Button::Circle => "circle",
            Button::Square => "square",
            Button::Triangle => "triangle",
            Button::Left => "left",
            Button::Right => "right",
            Button::Up => "up",
            Button::Down => "down",
            Button::L1 => "l1",
            Button::R1 => "r1",
            Button::L3 => "l3",
            Button::R3 => "r3",
            Button::Options => "options",
            Button::Create => "create",
            Button::Touchpad => "touchpad",
            Button::Ps => "ps",
            Button::L2 => "l2",
            Button::R2 => "r2",
        }
    }

    /// The button with this [`Self::name`]; `share` is accepted for [`Button::Create`].
    pub fn from_name(name: &str) -> Option<Button> {
        if name == "share" {
            return Some(Button::Create);
        }
        Button::ALL.into_iter().find(|b| b.name() == name)
    }
}

pub const BUTTON_CROSS: u32 = Button::Cross.bit();
pub const BUTTON_MOON: u32 = Button::Circle.bit();
pub const BUTTON_BOX: u32 = Button::Square.bit();
pub const BUTTON_PYRAMID: u32 = Button::Triangle.bit();
pub const BUTTON_DPAD_LEFT: u32 = Button::Left.bit();
pub const BUTTON_DPAD_RIGHT: u32 = Button::Right.bit();
pub const BUTTON_DPAD_UP: u32 = Button::Up.bit();
pub const BUTTON_DPAD_DOWN: u32 = Button::Down.bit();
pub const BUTTON_L1: u32 = Button::L1.bit();
pub const BUTTON_R1: u32 = Button::R1.bit();
pub const BUTTON_L3: u32 = Button::L3.bit();
pub const BUTTON_R3: u32 = Button::R3.bit();
pub const BUTTON_OPTIONS: u32 = Button::Options.bit();
pub const BUTTON_SHARE: u32 = Button::Create.bit();
pub const BUTTON_TOUCHPAD: u32 = Button::Touchpad.bit();
pub const BUTTON_PS: u32 = Button::Ps.bit();
/// Number of digital buttons in `buttons`.
pub const BUTTONS_COUNT: u32 = 16;
/// Analog trigger ids for [`HistoryEvent::button`]; never set in `buttons`.
pub const ANALOG_BUTTON_L2: u32 = Button::L2.bit();
pub const ANALOG_BUTTON_R2: u32 = Button::R2.bit();

/// Maximum simultaneous touches.
pub const TOUCHES_MAX: usize = 2;
const TOUCH_ID_MASK: u8 = 0x7f;

/// One touchpad finger. The wire encodes "up" as `id == -1`; here that is `active == false`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Touch {
    pub active: bool,
    /// 0..=127, only meaningful while `active`.
    pub id: u8,
    pub x: u16,
    pub y: u16,
}

impl Touch {
    /// Signed wire id: -1 when up.
    fn id_i8(&self) -> i8 {
        if self.active {
            self.id as i8
        } else {
            -1
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControllerState {
    /// Bitmask of `BUTTON_*`.
    pub buttons: u32,
    pub l2: u8,
    pub r2: u8,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
    pub touch_id_next: u8,
    pub touches: [Touch; TOUCHES_MAX],
    pub gyro: [f32; 3],
    pub accel: [f32; 3],
    /// Quaternion x, y, z, w.
    pub orient: [f32; 4],
}

impl Default for ControllerState {
    /// Idle state: accel (0,1,0), orientation identity.
    fn default() -> Self {
        Self {
            buttons: 0,
            l2: 0,
            r2: 0,
            left_x: 0,
            left_y: 0,
            right_x: 0,
            right_y: 0,
            touch_id_next: 0,
            touches: [Touch::default(); TOUCHES_MAX],
            gyro: [0.0; 3],
            accel: [0.0, 1.0, 0.0],
            orient: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

const F_EPS: f32 = 0.0000001;

fn f_eq(a: f32, b: f32) -> bool {
    !(a < b - F_EPS || a > b + F_EPS)
}

fn fs_eq(a: &[f32], b: &[f32]) -> bool {
    a.iter().zip(b).all(|(a, b)| f_eq(*a, *b))
}

impl ControllerState {
    /// Idle state, the same as [`Default`].
    pub fn idle() -> Self {
        Self::default()
    }

    /// Starts a touch: returns the new touch id, or `None` if both slots are used.
    pub fn start_touch(&mut self, x: u16, y: u16) -> Option<u8> {
        for t in &mut self.touches {
            if !t.active {
                t.active = true;
                t.id = self.touch_id_next;
                self.touch_id_next = self.touch_id_next.wrapping_add(1) & TOUCH_ID_MASK;
                t.x = x;
                t.y = y;
                return Some(t.id);
            }
        }
        None
    }

    /// Ends the touch with this id.
    pub fn stop_touch(&mut self, id: u8) {
        if let Some(t) = self.touches.iter_mut().find(|t| t.active && t.id == id) {
            t.active = false;
        }
    }

    /// Moves the touch with this id (id is masked to 7 bits).
    pub fn set_touch_pos(&mut self, id: u8, x: u16, y: u16) {
        let id = id & TOUCH_ID_MASK;
        if let Some(t) = self.touches.iter_mut().find(|t| t.active && t.id == id) {
            t.x = x;
            t.y = y;
        }
    }

    /// Floats compare with a 1e-7 tolerance, inactive touch
    /// positions are ignored. Differs from `==`, which is exact.
    pub fn equals(&self, o: &Self) -> bool {
        if self.buttons != o.buttons
            || self.l2 != o.l2
            || self.r2 != o.r2
            || !self.sticks_eq(o)
        {
            return false;
        }
        for (a, b) in self.touches.iter().zip(&o.touches) {
            if a.id_i8() != b.id_i8() {
                return false;
            }
            if a.active && (a.x != b.x || a.y != b.y) {
                return false;
            }
        }
        self.motion_eq(o)
    }

    fn sticks_eq(&self, o: &Self) -> bool {
        self.left_x == o.left_x
            && self.left_y == o.left_y
            && self.right_x == o.right_x
            && self.right_y == o.right_y
    }

    fn motion_eq(&self, o: &Self) -> bool {
        fs_eq(&self.gyro, &o.gyro) && fs_eq(&self.accel, &o.accel) && fs_eq(&self.orient, &o.orient)
    }

    /// `controller_state_equals_for_feedback_state`: sticks and motion only.
    fn feedback_state_eq(&self, o: &Self) -> bool {
        self.sticks_eq(o) && self.motion_eq(o)
    }

    /// Union of two controllers. Motion is taken whole from `a` if it
    /// differs from the idle motion values, else whole from `b`.
    pub fn or(a: &Self, b: &Self) -> Self {
        fn max_abs(a: i16, b: i16) -> i16 {
            if (a as i32).abs() > (b as i32).abs() {
                a
            } else {
                b
            }
        }
        let mut out = Self {
            buttons: a.buttons | b.buttons,
            l2: a.l2.max(b.l2),
            r2: a.r2.max(b.r2),
            left_x: max_abs(a.left_x, b.left_x),
            left_y: max_abs(a.left_y, b.left_y),
            right_x: max_abs(a.right_x, b.right_x),
            right_y: max_abs(a.right_y, b.right_y),
            touch_id_next: 0,
            ..Self::default()
        };
        for i in 0..TOUCHES_MAX {
            out.touches[i] = if a.touches[i].active {
                a.touches[i]
            } else if b.touches[i].active {
                b.touches[i]
            } else {
                Touch::default()
            };
        }
        let chooser = !fs_eq(&a.gyro, &[0.0; 3]) || !fs_eq(&a.accel, &[0.0, 1.0, 0.0]);
        let src = if chooser { a } else { b };
        out.gyro = src.gyro;
        out.accel = src.accel;
        out.orient = src.orient;
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Feedback STATE packet payload
// ---------------------------------------------------------------------------------------------

pub const STATE_SIZE_V9: usize = 0x19;
pub const STATE_SIZE_V12: usize = 0x1c;

const GYRO_MIN: f32 = -30.0;
const GYRO_MAX: f32 = 30.0;
const ACCEL_MIN: f32 = -5.0;
const ACCEL_MAX: f32 = 5.0;
const SQRT1_2: f64 = std::f64::consts::FRAC_1_SQRT_2;

/// Absolute sticks and motion.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FeedbackState {
    pub gyro: [f32; 3],
    pub accel: [f32; 3],
    pub orient: [f32; 4],
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
}

impl From<&ControllerState> for FeedbackState {
    fn from(s: &ControllerState) -> Self {
        Self {
            gyro: s.gyro,
            accel: s.accel,
            orient: s.orient,
            left_x: s.left_x,
            left_y: s.left_y,
            right_x: s.right_x,
            right_y: s.right_y,
        }
    }
}

/// `compress_quat`, including its double-precision intermediates.
fn compress_quat(q: &[f32; 4]) -> u32 {
    let mut largest = 0usize;
    for i in 1..4 {
        if (q[i] as f64).abs() > (q[largest] as f64).abs() {
            largest = i;
        }
    }
    let mut r = (if q[largest] < 0.0 { 1u32 } else { 0 }) | ((largest as u32) << 1);
    for i in 0..3 {
        let qi = if i < largest { i } else { i + 1 };
        let mut v = q[qi];
        if (v as f64) < -SQRT1_2 {
            v = (-SQRT1_2) as f32;
        }
        if (v as f64) > SQRT1_2 {
            v = SQRT1_2 as f32;
        }
        v = ((v as f64) + SQRT1_2) as f32;
        v = ((v as f64) * ((0x1ffu32 as f32) as f64 / (2.0 * SQRT1_2))) as f32;
        r |= (v as u32) << (3 + i * 9);
    }
    r
}

fn scale16(v: f32, min: f32, max: f32) -> u16 {
    ((0xffffu32 as f32) * (v - min) / (max - min)) as u16
}

impl FeedbackState {
    /// Writes the v9 state layout.
    pub fn encode_v9(&self, buf: &mut [u8; STATE_SIZE_V9]) {
        buf[0] = 0xa0;
        for i in 0..3 {
            let v = scale16(self.gyro[i], GYRO_MIN, GYRO_MAX);
            buf[1 + i * 2..3 + i * 2].copy_from_slice(&v.to_le_bytes());
        }
        for i in 0..3 {
            let v = scale16(self.accel[i], ACCEL_MIN, ACCEL_MAX);
            buf[7 + i * 2..9 + i * 2].copy_from_slice(&v.to_le_bytes());
        }
        buf[0xd..0x11].copy_from_slice(&compress_quat(&self.orient).to_le_bytes());
        buf[0x11..0x13].copy_from_slice(&(self.left_x as u16).to_be_bytes());
        buf[0x13..0x15].copy_from_slice(&(self.left_y as u16).to_be_bytes());
        buf[0x15..0x17].copy_from_slice(&(self.right_x as u16).to_be_bytes());
        buf[0x17..0x19].copy_from_slice(&(self.right_y as u16).to_be_bytes());
    }

    /// Writes the v12 state layout: v9 plus `00 00 01`.
    pub fn encode_v12(&self, buf: &mut [u8; STATE_SIZE_V12]) {
        let mut v9 = [0u8; STATE_SIZE_V9];
        self.encode_v9(&mut v9);
        buf[..STATE_SIZE_V9].copy_from_slice(&v9);
        buf[0x19] = 0;
        buf[0x1a] = 0;
        buf[0x1b] = 1;
    }
}

// ---------------------------------------------------------------------------------------------
// Feedback HISTORY events and buffer
// ---------------------------------------------------------------------------------------------

/// Largest encoded history event, in bytes.
pub const HISTORY_EVENT_SIZE_MAX: usize = 5;

/// One encoded history event (2, 3 or 5 bytes).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HistoryEvent {
    buf: [u8; HISTORY_EVENT_SIZE_MAX],
    len: u8,
}

impl HistoryEvent {
    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.len as usize]
    }

    /// Button event. `button` is one `BUTTON_*` bit or
    /// `ANALOG_BUTTON_L2/R2`; `state` is 0 released, 0xff pressed, or the analog value.
    /// Returns `None` for an unknown button.
    pub fn button(button: u32, state: u8) -> Option<Self> {
        let mut e = Self { buf: [0x80, 0, 0, 0, 0], len: 2 };
        let id = match button {
            BUTTON_CROSS => 0x88,
            BUTTON_MOON => 0x89,
            BUTTON_BOX => 0x8a,
            BUTTON_PYRAMID => 0x8b,
            BUTTON_DPAD_LEFT => 0x82,
            BUTTON_DPAD_RIGHT => 0x83,
            BUTTON_DPAD_UP => 0x80,
            BUTTON_DPAD_DOWN => 0x81,
            BUTTON_L1 => 0x84,
            BUTTON_R1 => 0x85,
            ANALOG_BUTTON_L2 => 0x86,
            ANALOG_BUTTON_R2 => 0x87,
            // Two-byte buttons: pressed variant has bit 5 set.
            BUTTON_L3 | BUTTON_R3 | BUTTON_OPTIONS | BUTTON_SHARE | BUTTON_TOUCHPAD | BUTTON_PS => {
                let (rel, prs) = match button {
                    BUTTON_L3 => (0x8f, 0xaf),
                    BUTTON_R3 => (0x90, 0xb0),
                    BUTTON_OPTIONS => (0x8c, 0xac),
                    BUTTON_SHARE => (0x8d, 0xad),
                    BUTTON_TOUCHPAD => (0x91, 0xb1),
                    _ => (0x8e, 0xae),
                };
                e.buf[1] = if state != 0 { prs } else { rel };
                return Some(e);
            }
            _ => return None,
        };
        e.buf[1] = id;
        e.buf[2] = state;
        e.len = 3;
        Some(e)
    }

    /// Touchpad event. `x`, `y` 12 bits each (PS4 pad 0..=1920 x 0..=942, PS5 0..=1919 x 0..=1079), `pointer_id` 0..=127.
    pub fn touchpad(down: bool, pointer_id: u8, x: u16, y: u16) -> Self {
        Self {
            buf: [
                if down { 0xd0 } else { 0xc0 },
                pointer_id & 0x7f,
                (x >> 4) as u8,
                (((x & 0xf) << 4) as u8) | ((y >> 8) as u8),
                y as u8,
            ],
            len: 5,
        }
    }
}

/// Capacity of the history ring (`FEEDBACK_HISTORY_BUFFER_SIZE`).
pub const HISTORY_BUFFER_SIZE: usize = 0x10;

/// Fixed ring, newest event first when formatted.
#[derive(Debug, Clone, Copy)]
pub struct HistoryBuffer {
    events: [HistoryEvent; HISTORY_BUFFER_SIZE],
    begin: usize,
    len: usize,
}

impl Default for HistoryBuffer {
    fn default() -> Self {
        Self::new()
    }
}

/// Output buffer too small for `HistoryBuffer::format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufTooSmall;

impl HistoryBuffer {
    pub const fn new() -> Self {
        Self {
            events: [HistoryEvent { buf: [0; HISTORY_EVENT_SIZE_MAX], len: 0 }; HISTORY_BUFFER_SIZE],
            begin: 0,
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Cap the number of events a following `format` emits (the resend window).
    fn truncate(&mut self, n: usize) {
        self.len = self.len.min(n);
    }

    /// Writes the events newest first. Returns bytes written.
    pub fn format(&self, out: &mut [u8]) -> Result<usize, BufTooSmall> {
        let mut written = 0;
        for i in 0..self.len {
            let e = &self.events[(self.begin + i) % HISTORY_BUFFER_SIZE];
            let b = e.bytes();
            if written + b.len() > out.len() {
                return Err(BufTooSmall);
            }
            out[written..written + b.len()].copy_from_slice(b);
            written += b.len();
        }
        Ok(written)
    }

    /// Adds an event: it goes to the front.
    pub fn push(&mut self, e: HistoryEvent) {
        self.begin = (self.begin + HISTORY_BUFFER_SIZE - 1) % HISTORY_BUFFER_SIZE;
        self.len = (self.len + 1).min(HISTORY_BUFFER_SIZE);
        self.events[self.begin] = e;
    }

    fn record_buttons(&mut self, prev: u32, now: u32, pressed: bool, on_push: &mut impl FnMut(&mut Self)) -> bool {
        let mut any = false;
        for i in 0..BUTTONS_COUNT {
            let id = 1u32 << i;
            let (p, n) = (prev & id != 0, now & id != 0);
            if p == n || n != pressed {
                continue;
            }
            if let Some(e) = HistoryEvent::button(id, if n { 0xff } else { 0 }) {
                self.push(e);
                any = true;
                on_push(self);
            }
        }
        any
    }

    fn record_analog(&mut self, button: u32, prev: u8, now: u8, on_push: &mut impl FnMut(&mut Self)) -> bool {
        if prev == now {
            return false;
        }
        match HistoryEvent::button(button, now) {
            Some(e) => {
                self.push(e);
                on_push(self);
                true
            }
            None => false,
        }
    }

    /// Pushes the events for `prev -> now` in the order
    /// a real controller produces them (releases, touch changes, presses, L2, R2).
    /// `on_push` runs after every push, so the sender snapshots a packet per event: each packet adds
    /// one new event, and the older ones it repeats let the console recover events from lost packets. Returns true if any event was pushed.
    pub fn record_state(
        &mut self,
        prev: &ControllerState,
        now: &ControllerState,
        mut on_push: impl FnMut(&mut Self),
    ) -> bool {
        let mut any = self.record_buttons(prev.buttons, now.buttons, false, &mut on_push);

        for i in 0..TOUCHES_MAX {
            let (p, n) = (&prev.touches[i], &now.touches[i]);
            if p.id_i8() != n.id_i8() && p.id_i8() >= 0 {
                self.push(HistoryEvent::touchpad(false, p.id, p.x, p.y));
            } else if n.id_i8() >= 0 && (p.id_i8() != n.id_i8() || p.x != n.x || p.y != n.y) {
                self.push(HistoryEvent::touchpad(true, n.id, n.x, n.y));
            } else {
                continue;
            }
            any = true;
            on_push(self);
        }

        any |= self.record_buttons(prev.buttons, now.buttons, true, &mut on_push);
        any |= self.record_analog(ANALOG_BUTTON_L2, prev.l2, now.l2, &mut on_push);
        any |= self.record_analog(ANALOG_BUTTON_R2, prev.r2, now.r2, &mut on_push);
        any
    }
}

// ---------------------------------------------------------------------------------------------
// FeedbackSender
// ---------------------------------------------------------------------------------------------

/// Keepalive period for STATE packets (`FEEDBACK_STATE_TIMEOUT_MAX_MS`).
pub const STATE_KEEPALIVE_US: u64 = 200_000;
/// Tail re-send offsets after the newest history packet (`feedback_history_tail_ms`).
pub const HISTORY_TAIL_US: [u64; 4] = [20_000, 50_000, 100_000, 200_000];
/// Events repeated in every history packet (`FEEDBACK_HISTORY_RESEND_EVENT_COUNT`).
pub const HISTORY_RESEND_EVENT_COUNT: usize = 8;
/// Queued history packets.
pub const HISTORY_PACKET_QUEUE_SIZE: usize = 0x40;
/// A packet holds at most RESEND+1 events of 5 bytes; rounded up.
pub const HISTORY_PACKET_BUF_SIZE: usize = 48;

/// Which STATE layout to emit (Takion version <= 9 uses v9, otherwise v12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateVersion {
    V9,
    V12,
}

/// A packet payload for the caller to wrap in Takion. See the module docs for the packet types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutgoingFeedback {
    /// Takion type 6. `seq` is the state packet number (wraps u16, +1 per packet).
    State { seq: u16, buf: [u8; STATE_SIZE_V12], len: usize },
    /// Takion type 1. `seq` is the number of the newest event; `event_count` is the number of events
    /// in `payload()` (Takion writes it into header byte 3). Tail re-sends repeat identical fields.
    History { seq: u16, event_count: u8, buf: [u8; HISTORY_PACKET_BUF_SIZE], len: usize },
}

impl OutgoingFeedback {
    /// Plaintext payload bytes (before Takion encryption).
    pub fn payload(&self) -> &[u8] {
        match self {
            Self::State { buf, len, .. } => &buf[..*len],
            Self::History { buf, len, .. } => &buf[..*len],
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct HistoryPacket {
    buf: [u8; HISTORY_PACKET_BUF_SIZE],
    len: usize,
    event_count: u8,
    seq: u16,
}

const EMPTY_PACKET: HistoryPacket =
    HistoryPacket { buf: [0; HISTORY_PACKET_BUF_SIZE], len: 0, event_count: 0, seq: 0 };

impl HistoryPacket {
    fn out(&self) -> OutgoingFeedback {
        OutgoingFeedback::History { seq: self.seq, event_count: self.event_count, buf: self.buf, len: self.len }
    }
}

/// Sans-IO feedback sender. Feed it states with [`set_state`], call
/// [`poll`] whenever time may have advanced (see [`next_wake_us`]) and send what it yields.
/// All storage is inline; nothing allocates.
///
/// [`set_state`]: FeedbackSender::set_state
/// [`poll`]: FeedbackSender::poll
/// [`next_wake_us`]: FeedbackSender::next_wake_us
pub struct FeedbackSender {
    version: StateVersion,
    state: ControllerState,
    /// State last sent in a STATE packet.
    state_sent: ControllerState,
    changed: bool,
    state_seq: u16,
    last_state_us: u64,
    history: HistoryBuffer,
    history_seq: u16,
    queue: [HistoryPacket; HISTORY_PACKET_QUEUE_SIZE],
    queue_begin: usize,
    queue_len: usize,
    last_packet: HistoryPacket,
    last_sent_us: u64,
    /// Index of the next tail re-send; `HISTORY_TAIL_US.len()` means finished.
    tail_next: usize,
}

impl FeedbackSender {
    /// `now_us` starts the first keepalive period.
    pub fn new(version: StateVersion, now_us: u64) -> Self {
        Self {
            version,
            state: ControllerState::idle(),
            state_sent: ControllerState::idle(),
            changed: false,
            state_seq: 0,
            last_state_us: now_us,
            history: HistoryBuffer::new(),
            history_seq: 0,
            queue: [EMPTY_PACKET; HISTORY_PACKET_QUEUE_SIZE],
            queue_begin: 0,
            queue_len: 0,
            last_packet: EMPTY_PACKET,
            last_sent_us: 0,
            tail_next: HISTORY_TAIL_US.len(),
        }
    }

    /// Sets the controller state. History events are recorded immediately;
    /// packets come out of [`poll`](Self::poll).
    pub fn set_state(&mut self, state: &ControllerState, _now_us: u64) {
        if self.state.equals(state) {
            return;
        }
        let prev = self.state;
        self.state = *state;
        let Self { history, history_seq, queue, queue_begin, queue_len, .. } = self;
        history.record_state(&prev, state, |h| {
            *history_seq = history_seq.wrapping_add(1);
            // Snapshot (feedback_sender_flush_history_locked).
            let mut p = EMPTY_PACKET;
            if let Ok(n) = h.format(&mut p.buf) {
                p.len = n;
                p.event_count = h.len() as u8;
                p.seq = history_seq.wrapping_sub(1);
                if *queue_len < HISTORY_PACKET_QUEUE_SIZE {
                    queue[(*queue_begin + *queue_len) % HISTORY_PACKET_QUEUE_SIZE] = p;
                    *queue_len += 1;
                } else {
                    // Queue full: drop the oldest.
                    queue[*queue_begin] = p;
                    *queue_begin = (*queue_begin + 1) % HISTORY_PACKET_QUEUE_SIZE;
                }
                h.truncate(HISTORY_RESEND_EVENT_COUNT);
            }
        });
        self.changed = true;
    }

    /// Earliest `now_us` at which `poll` may yield something: immediately if work is pending,
    /// else the sooner of the state keepalive and the next history tail re-send.
    pub fn next_wake_us(&self, now_us: u64) -> u64 {
        if self.changed || self.queue_len > 0 {
            return now_us;
        }
        let mut t = self.last_state_us.saturating_add(STATE_KEEPALIVE_US);
        if let Some(off) = HISTORY_TAIL_US.get(self.tail_next) {
            t = t.min(self.last_sent_us.saturating_add(*off));
        }
        t.max(now_us)
    }

    /// Everything due at `now_us`: at most one STATE packet first, then queued history packets
    /// (one per event, oldest first), then any tail re-sends that are due. Dropping the iterator
    /// early leaves the rest pending for the next call.
    pub fn poll(&mut self, now_us: u64) -> impl Iterator<Item = OutgoingFeedback> + '_ {
        Poll { s: self, now: now_us, state_done: false }
    }
}

struct Poll<'a> {
    s: &'a mut FeedbackSender,
    now: u64,
    state_done: bool,
}

impl Iterator for Poll<'_> {
    type Item = OutgoingFeedback;

    fn next(&mut self) -> Option<OutgoingFeedback> {
        let now = self.now;
        let s = &mut *self.s;
        if !self.state_done {
            self.state_done = true;
            let mut send = now.saturating_sub(s.last_state_us) >= STATE_KEEPALIVE_US;
            if s.changed {
                s.changed = false;
                send = !s.state.feedback_state_eq(&s.state_sent);
            }
            if send {
                let fs = FeedbackState::from(&s.state);
                let mut buf = [0u8; STATE_SIZE_V12];
                let len = match s.version {
                    StateVersion::V9 => {
                        let mut b = [0u8; STATE_SIZE_V9];
                        fs.encode_v9(&mut b);
                        buf[..STATE_SIZE_V9].copy_from_slice(&b);
                        STATE_SIZE_V9
                    }
                    StateVersion::V12 => {
                        fs.encode_v12(&mut buf);
                        STATE_SIZE_V12
                    }
                };
                let seq = s.state_seq;
                s.state_seq = seq.wrapping_add(1);
                s.state_sent = s.state;
                s.last_state_us = now;
                return Some(OutgoingFeedback::State { seq, buf, len });
            }
        }
        if s.queue_len > 0 {
            let p = s.queue[s.queue_begin];
            s.queue_begin = (s.queue_begin + 1) % HISTORY_PACKET_QUEUE_SIZE;
            s.queue_len -= 1;
            s.last_packet = p;
            s.last_sent_us = now;
            s.tail_next = 0;
            return Some(p.out());
        }
        if let Some(off) = HISTORY_TAIL_US.get(s.tail_next)
            && s.last_packet.len > 0
            && now >= s.last_sent_us.saturating_add(*off)
        {
            s.tail_next += 1;
            return Some(s.last_packet.out());
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_have_distinct_wire_bits_and_names() {
        assert_eq!((Button::Cross.bit(), Button::Ps.bit(), Button::R2.bit()), (1, 1 << 15, 1 << 17));
        let mut seen = 0;
        for b in Button::ALL {
            assert_eq!(seen & b.bit(), 0, "{b:?}");
            seen |= b.bit();
            assert_eq!(Button::from_name(b.name()), Some(b));
        }
        assert_eq!(Button::from_name("share"), Some(Button::Create));
        assert_eq!(Button::from_name("start"), None);
    }
    use crate::packet::KeyState;

    // ---- key state ----

    #[test]
    fn key_state() {
        let mut s = KeyState::new();
        for (low, want) in [
            (0u32, 0u64),
            (0x1337, 0x1337),
            (0xffff_0000, 0xffff_0000),
            (0x1337, 0x1_0000_1337),
            (0xffff_1337, 0xffff_1337),
            (0x5000_0000, 0x1_5000_0000),
            (0xb000_0000, 0x1_b000_0000),
            (0x0000_0000, 0x2_0000_0000),
        ] {
            assert_eq!(s.request_pos(low, true), want, "low {low:#x}");
        }
    }

    #[test]
    fn key_state_nocommit() {
        let mut s = KeyState::new();
        for (low, want) in [
            (0u32, 0u64),
            (0x1337, 0x1337),
            (0xffff_0000, 0xffff_0000),
            (0x1337, 0x1337),
            (0xffff_1337, 0xffff_1337),
            (0x5000_0000, 0x5000_0000),
            (0xb000_0000, 0xb000_0000),
            (0x0000_0000, 0),
        ] {
            assert_eq!(s.request_pos(low, false), want, "low {low:#x}");
        }
    }

    // ---- feedback packets ----

    /// Records one packet per push.
    fn record(prev: &ControllerState, now: &ControllerState) -> Vec<Vec<u8>> {
        let mut h = HistoryBuffer::new();
        let mut packets: Vec<Vec<u8>> = Vec::new();
        h.record_state(prev, now, |h| {
            assert!(packets.len() < 8);
            let mut buf = [0u8; 0x40];
            let n = h.format(&mut buf).expect("format");
            packets.push(buf[..n].to_vec());
        });
        packets
    }

    #[test]
    fn touchpad_click_release_before_touch_up() {
        let mut prev = ControllerState::idle();
        prev.start_touch(100, 200);
        prev.buttons |= BUTTON_TOUCHPAD;
        let now = ControllerState::idle();
        let p = record(&prev, &now);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].len(), 2);
        assert_eq!(p[0][0], 0x80); // click up
        assert_eq!(p[0][1], 0x91);
        assert_eq!(p[1].len(), 5 + 2);
        assert_eq!(p[1][0], 0xc0); // then touch up
    }

    #[test]
    fn touchpad_touch_down_before_click_press() {
        let prev = ControllerState::idle();
        let mut now = ControllerState::idle();
        now.start_touch(100, 200);
        now.buttons |= BUTTON_TOUCHPAD;
        let p = record(&prev, &now);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].len(), 5);
        assert_eq!(p[0][0], 0xd0); // touch down
        assert_eq!(p[1].len(), 2 + 5);
        assert_eq!(p[1][0], 0x80); // then click press
        assert_eq!(p[1][1], 0xb1);
    }

    #[test]
    fn simultaneous_l2_r2_one_packet_each() {
        let prev = ControllerState::idle();
        let mut now = ControllerState::idle();
        now.l2 = 0xff;
        now.r2 = 0xff;
        let p = record(&prev, &now);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].len(), 3);
        assert_eq!(p[0][1], 0x86); // L2
        assert_eq!(p[1].len(), 3 + 3);
        assert_eq!(p[1][1], 0x87); // then R2
    }

    #[test]
    fn no_change_no_packet() {
        let s = ControllerState::idle();
        assert_eq!(record(&s, &s).len(), 0);
    }

    // ---- byte-level encodings (hand-derived) ----

    #[test]
    fn touch_event_bytes() {
        let e = HistoryEvent::touchpad(true, 0x81, 100, 200);
        assert_eq!(e.bytes(), [0xd0, 0x01, 6, 0x40, 200]);
        let e = HistoryEvent::touchpad(false, 3, 1920, 942);
        assert_eq!(e.bytes(), [0xc0, 3, 120, 0x03, 0xae]);
        // PS5 far corner: 1919 = 0x77f, 1079 = 0x437.
        let e = HistoryEvent::touchpad(true, 3, 1919, 1079);
        assert_eq!(e.bytes(), [0xd0, 3, 0x77, 0xf4, 0x37]);
    }

    #[test]
    fn button_event_bytes() {
        assert_eq!(HistoryEvent::button(BUTTON_CROSS, 0xff).unwrap().bytes(), [0x80, 0x88, 0xff]);
        assert_eq!(HistoryEvent::button(BUTTON_DPAD_UP, 0).unwrap().bytes(), [0x80, 0x80, 0]);
        assert_eq!(HistoryEvent::button(ANALOG_BUTTON_R2, 0x42).unwrap().bytes(), [0x80, 0x87, 0x42]);
        assert_eq!(HistoryEvent::button(BUTTON_PS, 0xff).unwrap().bytes(), [0x80, 0xae]);
        assert_eq!(HistoryEvent::button(BUTTON_PS, 0).unwrap().bytes(), [0x80, 0x8e]);
        assert_eq!(HistoryEvent::button(BUTTON_R3, 0xff).unwrap().bytes(), [0x80, 0xb0]);
        assert_eq!(HistoryEvent::button(BUTTON_L3, 0).unwrap().bytes(), [0x80, 0x8f]);
        assert!(HistoryEvent::button(1 << 20, 0).is_none());
        assert!(HistoryEvent::button(BUTTON_CROSS | BUTTON_MOON, 0).is_none());
    }

    #[test]
    fn state_v9_idle_bytes() {
        let mut b = [0u8; STATE_SIZE_V9];
        FeedbackState::from(&ControllerState::idle()).encode_v9(&mut b);
        assert_eq!(
            b,
            [
                0xa0, 0xff, 0x7f, 0xff, 0x7f, 0xff, 0x7f, // gyro
                0xff, 0x7f, 0x99, 0x99, 0xff, 0x7f, // accel (0,1,0)
                0xfe, 0xf7, 0xef, 0x1f, // quat identity
                0, 0, 0, 0, 0, 0, 0, 0, // sticks
            ]
        );
    }

    #[test]
    fn state_v12_suffix_and_sticks() {
        let mut s = ControllerState::idle();
        s.left_x = -1;
        s.left_y = 0x1234;
        s.right_x = i16::MIN;
        s.right_y = i16::MAX;
        let mut b = [0u8; STATE_SIZE_V12];
        FeedbackState::from(&s).encode_v12(&mut b);
        assert_eq!(&b[0x11..0x19], [0xff, 0xff, 0x12, 0x34, 0x80, 0x00, 0x7f, 0xff]);
        assert_eq!(&b[0x19..], [0, 0, 1]);
    }

    #[test]
    fn quat_compress_cases() {
        // negative largest component sets bit 0; index in bits 1..=2
        let q = compress_quat(&[0.0, 0.0, 0.0, -1.0]);
        assert_eq!(q & 7, 1 | (3 << 1));
        let q = compress_quat(&[1.0, 0.0, 0.0, 0.0]);
        assert_eq!(q & 7, 0);
        // other components clamp to +-1/sqrt2 -> 0 / 0x1ff
        let q = compress_quat(&[1.0, 5.0, -5.0, 0.0]);
        assert_eq!(q & 7, 1 << 1);
        assert_eq!((q >> 3) & 0x1ff, 0x1ff);
        assert_eq!((q >> 12) & 0x1ff, 0);
    }

    // ---- controller helpers ----

    #[test]
    fn touch_helpers() {
        let mut s = ControllerState::idle();
        assert_eq!(s.start_touch(1, 2), Some(0));
        assert_eq!(s.start_touch(3, 4), Some(1));
        assert_eq!(s.start_touch(5, 6), None);
        s.set_touch_pos(0x80, 9, 9); // masked to 0
        assert_eq!((s.touches[0].x, s.touches[0].y), (9, 9));
        s.stop_touch(0);
        assert!(!s.touches[0].active);
        assert_eq!(s.start_touch(7, 8), Some(2));
        assert_eq!(s.touches[0].id, 2);
        s.touch_id_next = 0x7f;
        s.stop_touch(1);
        assert_eq!(s.start_touch(0, 0), Some(0x7f));
        assert_eq!(s.touch_id_next, 0);
    }

    #[test]
    fn equals_tolerance_and_or() {
        let a = ControllerState::idle();
        let mut b = a;
        b.gyro[0] = 0.00000001;
        assert!(a.equals(&b));
        assert!(a != b);
        b.gyro[0] = 0.001;
        assert!(!a.equals(&b));

        let mut x = ControllerState::idle();
        let mut y = ControllerState::idle();
        x.buttons = BUTTON_CROSS;
        y.buttons = BUTTON_MOON;
        x.l2 = 5;
        y.l2 = 9;
        x.left_x = -100;
        y.left_x = 50;
        y.gyro = [1.0, 0.0, 0.0];
        y.orient = [0.0, 1.0, 0.0, 0.0];
        y.start_touch(10, 20);
        let o = ControllerState::or(&x, &y);
        assert_eq!(o.buttons, BUTTON_CROSS | BUTTON_MOON);
        assert_eq!((o.l2, o.left_x), (9, -100));
        assert_eq!(o.gyro, [1.0, 0.0, 0.0]); // a is idle, takes b
        assert_eq!(o.orient, [0.0, 1.0, 0.0, 0.0]);
        assert!(o.touches[0].active && o.touches[0].x == 10);
        let o2 = ControllerState::or(&y, &x);
        assert_eq!(o2.gyro, [1.0, 0.0, 0.0]);
    }

    // ---- FeedbackSender cadence ----

    const MS: u64 = 1000;

    fn drain(s: &mut FeedbackSender, now: u64) -> Vec<OutgoingFeedback> {
        s.poll(now).collect()
    }

    /// History packets only (the 200 ms keepalive can coincide with the last tail).
    fn histories(s: &mut FeedbackSender, now: u64) -> Vec<OutgoingFeedback> {
        drain(s, now).into_iter().filter(|o| matches!(o, OutgoingFeedback::History { .. })).collect()
    }

    fn hist(o: &OutgoingFeedback) -> (u16, u8, Vec<u8>) {
        match o {
            OutgoingFeedback::History { seq, event_count, .. } => (*seq, *event_count, o.payload().to_vec()),
            _ => panic!("not history"),
        }
    }

    #[test]
    fn keepalive_every_200ms() {
        let mut s = FeedbackSender::new(StateVersion::V12, 1_000_000);
        assert!(drain(&mut s, 1_000_000).is_empty());
        assert!(drain(&mut s, 1_000_000 + 199_999).is_empty());
        assert_eq!(s.next_wake_us(1_100_000), 1_200_000);
        let o = drain(&mut s, 1_200_000);
        assert_eq!(o.len(), 1);
        assert!(matches!(o[0], OutgoingFeedback::State { seq: 0, len: STATE_SIZE_V12, .. }));
        assert!(drain(&mut s, 1_399_999).is_empty());
        let o = drain(&mut s, 1_400_000);
        assert!(matches!(o[0], OutgoingFeedback::State { seq: 1, .. }));
    }

    #[test]
    fn stick_change_sends_state_immediately_v9() {
        let mut s = FeedbackSender::new(StateVersion::V9, 0);
        let mut c = ControllerState::idle();
        c.left_x = 1000;
        s.set_state(&c, 5);
        assert_eq!(s.next_wake_us(5), 5);
        let o = drain(&mut s, 5);
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].payload().len(), STATE_SIZE_V9);
        assert_eq!(&o[0].payload()[0x11..0x13], [0x03, 0xe8]);
        // same state again: nothing, and keepalive restarted from the send
        s.set_state(&c, 6);
        assert!(drain(&mut s, 6).is_empty());
        assert!(drain(&mut s, 5 + 199_999).is_empty());
        assert_eq!(drain(&mut s, 5 + 200_000).len(), 1);
    }

    #[test]
    fn button_only_change_sends_history_not_state() {
        let mut s = FeedbackSender::new(StateVersion::V12, 0);
        let mut c = ControllerState::idle();
        c.buttons = BUTTON_CROSS;
        s.set_state(&c, 10 * MS);
        let o = drain(&mut s, 10 * MS);
        assert_eq!(o.len(), 1);
        assert_eq!(hist(&o[0]), (0, 1, vec![0x80, 0x88, 0xff]));
    }

    #[test]
    fn history_tail_resends() {
        let t0 = 10 * MS;
        let mut s = FeedbackSender::new(StateVersion::V12, t0);
        let mut c = ControllerState::idle();
        c.buttons = BUTTON_CROSS;
        s.set_state(&c, t0);
        let first = drain(&mut s, t0);
        assert_eq!(first.len(), 1);
        for off in [20u64, 50, 100, 200] {
            assert!(histories(&mut s, t0 + off * MS - 1).is_empty(), "early at +{off}");
            assert_eq!(histories(&mut s, t0 + off * MS), first, "tail at +{off}");
        }
        // schedule exhausted
        assert!(drain(&mut s, t0 + 1000 * MS).iter().all(|o| matches!(o, OutgoingFeedback::State { .. })));
    }

    #[test]
    fn late_poll_catches_up_tails_one_per_step() {
        let mut s = FeedbackSender::new(StateVersion::V12, 0);
        let mut c = ControllerState::idle();
        c.buttons = BUTTON_CROSS;
        s.set_state(&c, 0);
        assert_eq!(drain(&mut s, 0).len(), 1);
        let o = drain(&mut s, 120 * MS);
        // 20, 50, 100 ms tails are due; the 200 ms one is not
        assert_eq!(o.len(), 3);
        assert!(o.iter().all(|x| matches!(x, OutgoingFeedback::History { seq: 0, .. })));
    }

    #[test]
    fn new_packet_restarts_tail_schedule() {
        let mut s = FeedbackSender::new(StateVersion::V12, 0);
        let mut c = ControllerState::idle();
        c.buttons = BUTTON_CROSS;
        s.set_state(&c, 0);
        drain(&mut s, 0);
        assert_eq!(drain(&mut s, 20 * MS).len(), 1);
        c.buttons = 0;
        s.set_state(&c, 30 * MS);
        let o = drain(&mut s, 30 * MS);
        assert_eq!(o.len(), 1);
        // release: seq 1, newest first = release, then press (window of the buffer)
        assert_eq!(hist(&o[0]), (1, 2, vec![0x80, 0x88, 0x00, 0x80, 0x88, 0xff]));
        assert!(drain(&mut s, 49 * MS).is_empty());
        assert_eq!(drain(&mut s, 50 * MS), o);
        assert_eq!(drain(&mut s, 80 * MS), o);
    }

    #[test]
    fn one_packet_per_event_oldest_first() {
        let mut s = FeedbackSender::new(StateVersion::V12, 0);
        let mut c = ControllerState::idle();
        c.l2 = 0xff;
        c.r2 = 0x10;
        s.set_state(&c, 0);
        let o = drain(&mut s, 0);
        assert_eq!(o.len(), 2);
        assert_eq!(hist(&o[0]), (0, 1, vec![0x80, 0x86, 0xff]));
        assert_eq!(hist(&o[1]), (1, 2, vec![0x80, 0x87, 0x10, 0x80, 0x86, 0xff]));
        // tail repeats only the newest
        assert_eq!(drain(&mut s, 20 * MS), vec![o[1]]);
    }

    #[test]
    fn history_window_capped_at_eight_plus_new() {
        let mut s = FeedbackSender::new(StateVersion::V12, 0);
        let mut c = ControllerState::idle();
        let mut last = Vec::new();
        for i in 0..12u32 {
            c.buttons = if i % 2 == 0 { BUTTON_CROSS } else { 0 };
            s.set_state(&c, 0);
            last = drain(&mut s, 0);
        }
        let (seq, count, payload) = hist(&last[0]);
        assert_eq!(seq, 11);
        assert_eq!(count, 9);
        assert_eq!(payload.len(), 27);
    }

    #[test]
    fn history_seq_and_state_seq_wrap() {
        let mut s = FeedbackSender::new(StateVersion::V12, 0);
        s.history_seq = u16::MAX;
        s.state_seq = u16::MAX;
        let mut c = ControllerState::idle();
        c.buttons = BUTTON_CROSS;
        c.left_x = 5;
        s.set_state(&c, 0);
        let o = drain(&mut s, 0);
        assert!(matches!(o[0], OutgoingFeedback::State { seq: u16::MAX, .. }));
        assert_eq!(hist(&o[1]).0, u16::MAX);
        c.left_x = 6;
        s.set_state(&c, 1);
        assert!(matches!(drain(&mut s, 1)[0], OutgoingFeedback::State { seq: 0, .. }));
    }

    #[test]
    fn queue_overflow_drops_oldest() {
        let mut s = FeedbackSender::new(StateVersion::V12, 0);
        let mut c = ControllerState::idle();
        for i in 0..(HISTORY_PACKET_QUEUE_SIZE as u32 + 6) {
            c.buttons = if i % 2 == 0 { BUTTON_CROSS } else { 0 };
            s.set_state(&c, 0);
        }
        let o: Vec<_> = s.poll(0).collect();
        assert_eq!(o.len(), HISTORY_PACKET_QUEUE_SIZE);
        assert_eq!(hist(&o[0]).0, 6);
        assert_eq!(hist(o.last().unwrap()).0, HISTORY_PACKET_QUEUE_SIZE as u16 + 5);
    }
}
