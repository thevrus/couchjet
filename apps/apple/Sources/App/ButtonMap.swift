import Foundation
import GameController

/// A physical button on a game controller, as GameController names it. Home (PS, Xbox) is left
/// out: its tap, hold and quick play live in `Controllers`. So are L2 and R2, which are analog
/// and reach the console as they are.
enum PadButton: String, CaseIterable, Sendable {
    case a, b, x, y
    case up, down, left, right
    case l1, r1, l3, r3
    /// `buttonMenu`: Options on a PlayStation pad, Menu on an Xbox pad.
    case menu
    /// `buttonOptions`: Create on a DualSense, Share on a DualShock 4, View on an Xbox pad.
    case options
    /// The DualSense and DualShock 4 touchpad's click.
    case touchpad
    /// The Xbox Series X|S Share button.
    case share
    /// The Xbox Elite paddles, P1 to P4.
    case paddle1, paddle2, paddle3, paddle4

    /// This button's place in a mask of pressed buttons (`Controllers.pressed(on:)`).
    var bit: UInt32 { 1 << UInt32(Self.index[self]!) }
    private static let index = Dictionary(uniqueKeysWithValues: allCases.enumerated().map { ($1, $0) })

    static let paddles: [PadButton] = [.paddle1, .paddle2, .paddle3, .paddle4]

    /// The buttons whose bits are set in `mask`.
    static func all(in mask: UInt32) -> [PadButton] { allCases.filter { mask & $0.bit != 0 } }
}

/// What an input can send to the console: a button, a trigger pulled all the way, the left
/// stick pushed all the way one way, or nothing.
enum PSButton: String, CaseIterable, Sendable {
    case cross, circle, square, triangle
    case up, down, left, right
    case l1, r1, l2, r2, l3, r3
    case options, create, touchpad, ps
    case stickUp, stickDown, stickLeft, stickRight
    case off

    /// rp-proto controller.rs BUTTON_* bits; 0 for the triggers and stick directions, which
    /// are analog (`ButtonMap.state(for:)`).
    var bit: UInt32 {
        switch self {
        case .cross: Controllers.crossBit
        case .circle: Controllers.circleBit
        case .square: Controllers.squareBit
        case .triangle: Controllers.triangleBit
        case .up: Controllers.upBit
        case .down: Controllers.downBit
        case .left: Controllers.leftBit
        case .right: Controllers.rightBit
        case .l1: Controllers.l1Bit
        case .r1: Controllers.r1Bit
        case .l3: Controllers.l3Bit
        case .r3: Controllers.r3Bit
        case .options: Controllers.optionsBit
        case .create: Controllers.createBit
        case .touchpad: Controllers.touchpadBit
        case .ps: Controllers.psBit
        case .l2, .r2, .stickUp, .stickDown, .stickLeft, .stickRight, .off: 0
        }
    }

    var title: String {
        switch self {
        case .cross: "Cross"
        case .circle: "Circle"
        case .square: "Square"
        case .triangle: "Triangle"
        case .up: "D-pad up"
        case .down: "D-pad down"
        case .left: "D-pad left"
        case .right: "D-pad right"
        case .l1: "L1"
        case .r1: "R1"
        case .l2: "L2"
        case .r2: "R2"
        case .l3: "L3 (press left stick)"
        case .r3: "R3 (press right stick)"
        case .options: "Options"
        case .create: "Create"
        case .touchpad: "Touchpad press"
        case .ps: "PS button"
        case .stickUp: "Left stick up"
        case .stickDown: "Left stick down"
        case .stickLeft: "Left stick left"
        case .stickRight: "Left stick right"
        case .off: "Nothing"
        }
    }
}

/// Where a press comes from: a controller button, a key or a mouse button.
enum InputSource: Hashable, Sendable {
    case pad(PadButton)
    case key(KeyboardKey)
    case mouse(MouseButton)

    /// How it is saved: a prefix and a name, as "pad.a", "key.w" or "mouse.left". A source this
    /// version doesn't know reads as nil.
    var key: String {
        switch self {
        case let .pad(button): "pad.\(button.rawValue)"
        case let .key(key): "key.\(key.rawValue)"
        case let .mouse(button): "mouse.\(button.rawValue)"
        }
    }

    init?(key: String) {
        let parts = key.split(separator: ".", maxSplits: 1).map(String.init)
        guard parts.count == 2 else { return nil }
        switch parts[0] {
        case "pad":
            guard let button = PadButton(rawValue: parts[1]) else { return nil }
            self = .pad(button)
        case "key":
            guard let key = KeyboardKey(rawValue: parts[1]) else { return nil }
            self = .key(key)
        case "mouse":
            guard let button = MouseButton(rawValue: parts[1]) else { return nil }
            self = .mouse(button)
        default:
            return nil
        }
    }

    /// What it sends with no remap: the DualSense layout, Xbox Share and the first Elite paddle
    /// on the touchpad (where Share sits), View on Create.
    var standard: PSButton {
        switch self {
        case let .pad(button):
            switch button {
            case .a: .cross
            case .b: .circle
            case .x: .square
            case .y: .triangle
            case .up: .up
            case .down: .down
            case .left: .left
            case .right: .right
            case .l1: .l1
            case .r1: .r1
            case .l3: .l3
            case .r3: .r3
            case .menu: .options
            case .options: .create
            case .touchpad, .share, .paddle1: .touchpad
            case .paddle2, .paddle3, .paddle4: .off
            }
        case let .key(key):
            key.standard
        case let .mouse(button):
            switch button {
            case .left: .r2
            case .right: .l2
            case .middle: .r3
            }
        }
    }
}

/// The keys Couchjet reads in a game on the Mac, by the name printed on them. Command and
/// Option are left out: Command is for Couchjet's shortcuts, and Option with Command gives the
/// pointer back.
enum KeyboardKey: String, CaseIterable, Sendable {
    case w, a, s, d
    case space, e, q, r, shift, control, tab, escape
    case up, down, left, right
    case one = "1", two = "2"
    case f, c, v, g, x, z, t
    case three = "3", four = "4", five = "5"
    case enter = "return"

    /// A layout common to PC shooters: WASD walks, the mouse looks, Space jumps (Cross),
    /// Control crouches (Circle, as on a PS5 pad in most shooters), Shift sprints (L3).
    var standard: PSButton {
        switch self {
        case .w: .stickUp
        case .a: .stickLeft
        case .s: .stickDown
        case .d: .stickRight
        case .space: .cross
        case .e: .square
        case .q: .triangle
        case .r, .control: .circle
        case .shift: .l3
        case .tab: .touchpad
        case .escape: .options
        case .up: .up
        case .down: .down
        case .left: .left
        case .right: .right
        case .one: .l1
        case .two: .r1
        case .f, .c, .v, .g, .x, .z, .t, .three, .four, .five, .enter: .off
        }
    }

    /// The keys a game uses out of the box, in the order Settings lists them; the rest do
    /// nothing until the player gives them a button.
    static let mapped = allCases.filter { $0.standard != .off }
    static let spare = allCases.filter { $0.standard == .off }

    var title: String {
        switch self {
        case .space: "Space"
        case .shift: "Shift"
        case .control: "Control"
        case .tab: "Tab"
        case .escape: "Esc"
        case .enter: "Return"
        case .up: "Up arrow"
        case .down: "Down arrow"
        case .left: "Left arrow"
        case .right: "Right arrow"
        default: rawValue.uppercased()
        }
    }

    /// GameController's codes for this key; both Shift and both Control keys count.
    var codes: [GCKeyCode] {
        switch self {
        case .w: [.keyW]
        case .a: [.keyA]
        case .s: [.keyS]
        case .d: [.keyD]
        case .space: [.spacebar]
        case .e: [.keyE]
        case .q: [.keyQ]
        case .r: [.keyR]
        case .shift: [.leftShift, .rightShift]
        case .control: [.leftControl, .rightControl]
        case .tab: [.tab]
        case .escape: [.escape]
        case .up: [.upArrow]
        case .down: [.downArrow]
        case .left: [.leftArrow]
        case .right: [.rightArrow]
        case .one: [.one]
        case .two: [.two]
        case .f: [.keyF]
        case .c: [.keyC]
        case .v: [.keyV]
        case .g: [.keyG]
        case .x: [.keyX]
        case .z: [.keyZ]
        case .t: [.keyT]
        case .three: [.three]
        case .four: [.four]
        case .five: [.five]
        case .enter: [.returnOrEnter]
        }
    }

    private static let byCode = Dictionary(
        uniqueKeysWithValues: allCases.flatMap { key in key.codes.map { ($0, key) } })

    init?(code: GCKeyCode) {
        guard let key = Self.byCode[code] else { return nil }
        self = key
    }
}

enum MouseButton: String, CaseIterable, Sendable {
    case left, right, middle

    var title: String {
        switch self {
        case .left: "Left click"
        case .right: "Right click"
        case .middle: "Middle click"
        }
    }
}

/// One stick, -1...1 on each axis with +y up (GameController's convention).
struct Stick: Equatable, Sendable {
    var x: Float = 0
    var y: Float = 0

    var magnitude: Float { (x * x + y * y).squareRoot() }

    /// Held direction keys as a stick: opposite keys cancel, and a diagonal reaches the edge of
    /// the stick's circle, as a real stick pushed into a corner does, not past it.
    static func pushed(up: Bool, down: Bool, left: Bool, right: Bool) -> Stick {
        let x: Float = (right ? 1 : 0) - (left ? 1 : 0)
        let y: Float = (up ? 1 : 0) - (down ? 1 : 0)
        let scale: Float = x != 0 && y != 0 ? 1 / Float(2).squareRoot() : 1
        return Stick(x: x * scale, y: y * scale)
    }
}

/// What one input source holds: button bits, triggers 0...1 and both sticks. The pad and the
/// keyboard and mouse each make one, and `merged(into:)` combines them.
struct PadState: Equatable, Sendable {
    var buttons: UInt32 = 0
    var l2: Float = 0
    var r2: Float = 0
    var left = Stick()
    var right = Stick()

    /// Adds this to `state`: buttons are ORed, each trigger takes the further pull, and each
    /// stick the further push. Further rather than last moved: a source at rest never takes a
    /// stick from one in use (a pad on the desk can't steal the camera from the mouse, nor a
    /// still mouse the pad's), and it needs no clock, so the result doesn't depend on which
    /// source reported last.
    func merged(into state: EngineController) -> EngineController {
        func axis(_ v: Float) -> Int16 { Int16((max(-1, min(1, v)) * 32767).rounded()) }
        func trigger(_ v: Float) -> UInt8 { UInt8((max(0, min(1, v)) * 255).rounded()) }
        func further(_ stick: Stick, _ x: inout Int16, _ y: inout Int16) {
            let fx = Float(x) / 32767, fy = Float(y) / 32767
            guard stick.magnitude > (fx * fx + fy * fy).squareRoot() else { return }
            x = axis(stick.x)
            y = axis(stick.y)
        }
        var out = state
        out.buttons |= buttons
        out.l2 = max(out.l2, trigger(l2))
        out.r2 = max(out.r2, trigger(r2))
        further(left, &out.leftX, &out.leftY)
        further(right, &out.rightX, &out.rightY)
        return out
    }
}

/// Mouse movement as the right stick. A stick holds a position while a mouse reports movement,
/// so the stick follows the mouse's speed: smoothed over a few reports (a 125 Hz mouse leaves
/// gaps between ticks that would otherwise flicker the stick to centre), then shaped by a curve
/// that starts past the dead zone games keep around centre and eases into the edge. When the
/// mouse stops, the speed decays and the stick is back at centre in about a tenth of a second.
struct MouseLook: Equatable, Sendable {
    /// Smoothed speed in mouse counts per second, +y up.
    private(set) var vx: Float = 0
    private(set) var vy: Float = 0

    /// Speed (counts per second, times the player's speed setting) at which the stick is about
    /// three quarters out: a brisk flick on an 1,000 to 1,600 dpi mouse.
    static let brisk: Float = 1200
    /// Where the stick starts once the mouse moves at all. Games ignore roughly the first tenth
    /// of a stick's travel; below it, slow aiming would do nothing.
    static let start: Float = 0.12
    /// Slower than this (counts per second) is stopped.
    static let still: Float = 15
    /// How quickly the smoothed speed follows the mouse, in seconds.
    static let smoothing: Float = 0.02

    var stick: Stick {
        let speed = (vx * vx + vy * vy).squareRoot()
        guard speed >= Self.still else { return Stick() }
        return Stick(x: vx / speed * Self.curve(speed), y: vy / speed * Self.curve(speed))
    }

    /// How far out the stick is for a (scaled) speed: `start` just above still, the edge only
    /// at full speed, smooth in between.
    static func curve(_ speed: Float) -> Float {
        start + (1 - start) * Float(tanh(Double(speed / brisk)))
    }

    /// Takes the movement `dx`, `dy` (counts, +y up) seen over the last `dt` seconds; `speed`
    /// is the player's multiplier.
    mutating func step(dx: Float, dy: Float, dt: Float, speed: Float) {
        guard dt > 0 else { return }
        let k = 1 - exp(-dt / Self.smoothing)
        vx += (dx * speed / dt - vx) * k
        vy += (dy * speed / dt - vy) * k
        if dx == 0, dy == 0, (vx * vx + vy * vy).squareRoot() < Self.still {
            vx = 0
            vy = 0
        }
    }
}

/// When the keyboard and mouse hold the pointer over a game (Mac). `Controllers` tells it what
/// changed and hides or frees the pointer whenever `held` flips.
struct PointerHold: Equatable, Sendable {
    /// What the game window is doing.
    struct Situation: Equatable, Sendable {
        /// Settings › Buttons › Keyboard & Mouse › Play with keyboard and mouse.
        var enabled = true
        /// The game is on screen: streaming, past the connecting screen, not switching picture.
        var playing = false
        /// In Picture in Picture.
        var small = false
        var menuOpen = false
        /// Its window is the focused one and Couchjet is in front.
        var focused = false
        /// The pointer may be taken without a click. Off while a pad is connected, so a pad
        /// player's mouse and bar work as before until they click the game.
        var takesUnasked = true

        var allowsHold: Bool { enabled && playing && !small && !menuOpen && focused }
        /// The game itself is there to play at full size, whatever has focus.
        fileprivate var gameReady: Bool { enabled && playing && !small && !menuOpen }
    }

    enum Event: Equatable, Sendable {
        case changed(Situation)
        /// A click on the game.
        case click
        /// The release keys, sleep or quitting.
        case letGo
    }

    private(set) var situation = Situation()
    private(set) var held = false

    /// The pointer is taken when the game comes up (or back from the quick menu or Picture in
    /// Picture) in the focused window with no pad connected, or on a click on the game. Focus
    /// coming back alone doesn't take it: someone returning from another app may be reaching
    /// for the bar.
    mutating func handle(_ event: Event) {
        switch event {
        case let .changed(next):
            let wasReady = situation.gameReady
            situation = next
            if !next.allowsHold {
                held = false
            } else if !wasReady, next.takesUnasked {
                held = true
            }
        case .click:
            if situation.allowsHold { held = true }
        case .letGo:
            held = false
        }
    }

    /// Keys that give the pointer back, as GameController reports them: Option with Command (the
    /// documented pair), and the system's own ⌘Space (Spotlight) and ⌘⇧3/4/5 (screenshots),
    /// which need the pointer and never reach Couchjet's windows.
    static func letsGo(_ key: GCKeyCode, pressed: Bool, option: Bool, command: Bool, shift: Bool) -> Bool {
        if option, command { return true }
        guard pressed, command else { return false }
        if key == .spacebar { return true }
        return shift && [GCKeyCode.three, .four, .five].contains(key)
    }
}

/// What each input sends to the console: the layer between physical input and the console's
/// buttons, triggers and left stick. It is a plain value, saved per controller kind (keyboard
/// and mouse are a kind of their own), and `Controllers` applies it in one place
/// (`consoleState`).
struct ButtonMap: Equatable, Codable, Sendable {
    /// Only what differs from `InputSource.standard`, so a better default reaches everyone who
    /// didn't change that button.
    private var changes: [InputSource: PSButton] = [:]

    static let standard = ButtonMap()

    init() {}

    /// Saved as {"pad.a": "circle"}. An entry this version can't read (a newer source or
    /// button, or a damaged value) is skipped; the rest of the map still loads.
    init(from decoder: Decoder) throws {
        let saved = try decoder.container(keyedBy: Name.self)
        for name in saved.allKeys {
            guard let source = InputSource(key: name.stringValue),
                  let value = try? saved.decode(String.self, forKey: name),
                  let target = PSButton(rawValue: value) else { continue }
            self[source] = target
        }
    }

    /// Any key of the saved object, read one by one so a bad entry drops only itself.
    private struct Name: CodingKey {
        let stringValue: String
        init?(stringValue: String) { self.stringValue = stringValue }
        var intValue: Int? { nil }
        init?(intValue: Int) { nil }
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(Dictionary(uniqueKeysWithValues: changes.map { ($0.key.key, $0.value.rawValue) }))
    }

    var isStandard: Bool { changes.isEmpty }

    subscript(source: InputSource) -> PSButton {
        get { changes[source] ?? source.standard }
        set { changes[source] = newValue == source.standard ? nil : newValue }
    }

    /// A, B, X and Y sent to the PlayStation buttons in the matching place on a Nintendo-style pad.
    static let nintendoPairs: [PadButton: PSButton] = [.a: .circle, .b: .cross, .x: .triangle, .y: .square]

    /// True exactly when all four face buttons are on their swapped targets.
    var isNintendoSwapped: Bool {
        Self.nintendoPairs.allSatisfy { self[.pad($0.key)] == $0.value }
    }

    /// The four face buttons swapped or back to standard, every other remap kept.
    func nintendoSwapped(_ on: Bool) -> ButtonMap {
        var map = self
        for (button, target) in Self.nintendoPairs {
            map[.pad(button)] = on ? target : InputSource.pad(button).standard
        }
        return map
    }

    /// The console's button bits for the inputs held down.
    func buttons(for pressed: some Sequence<InputSource>) -> UInt32 {
        state(for: pressed).buttons
    }

    /// What the inputs held down send: button bits, triggers pulled all the way, and the left
    /// stick pushed by the stick directions.
    func state(for pressed: some Sequence<InputSource>) -> PadState {
        var state = PadState()
        var up = false, down = false, left = false, right = false
        for source in pressed {
            switch self[source] {
            case .l2: state.l2 = 1
            case .r2: state.r2 = 1
            case .stickUp: up = true
            case .stickDown: down = true
            case .stickLeft: left = true
            case .stickRight: right = true
            case let target: state.buttons |= target.bit
            }
        }
        state.left = .pushed(up: up, down: down, left: left, right: right)
        return state
    }

    static func saved(for kind: ControllerKind, in defaults: UserDefaults = .standard) -> ButtonMap {
        // A DualShock 4 counted as "other" before it had its own kind, so its map may still be there.
        let data = defaults.data(forKey: SettingKey.buttonMap(kind))
            ?? (kind == .dualShock ? defaults.data(forKey: SettingKey.buttonMap(.other)) : nil)
        guard let data,
              let map = try? JSONDecoder().decode(ButtonMap.self, from: data) else { return .standard }
        return map
    }

    func save(for kind: ControllerKind, in defaults: UserDefaults = .standard) {
        let key = SettingKey.buttonMap(kind)
        if isStandard { return defaults.removeObject(forKey: key) }
        defaults.set(try? JSONEncoder().encode(self), forKey: key)
    }
}

/// The kinds of controller that keep their own button map; the Mac's keyboard and mouse are
/// one more.
enum ControllerKind: String, CaseIterable, Identifiable, Sendable {
    case dualSense, dualShock, xbox, other, keyboardMouse

    /// The kinds Settings offers here: keyboard and mouse play is Mac only.
    static var onThisDevice: [ControllerKind] {
        #if os(macOS)
        allCases
        #else
        allCases.filter { $0 != .keyboardMouse }
        #endif
    }

    init(_ pad: GCExtendedGamepad) {
        self = switch pad {
        case is GCDualSenseGamepad: .dualSense
        case is GCDualShockGamepad: .dualShock
        case is GCXboxGamepad: .xbox
        default: .other
        }
    }

    var id: Self { self }

    var title: String {
        switch self {
        case .dualSense: "DualSense"
        case .dualShock: "DualShock 4"
        case .xbox: "Xbox"
        case .other: "Other controllers"
        case .keyboardMouse: "Keyboard & Mouse"
        }
    }

    /// The buttons this kind has, in the order Settings lists them (none on keyboard and mouse).
    var buttons: [PadButton] {
        let common: [PadButton] = [.a, .b, .x, .y, .up, .down, .left, .right, .l1, .r1, .l3, .r3, .menu, .options]
        switch self {
        case .dualSense, .dualShock: return common + [.touchpad]
        case .xbox: return common + [.share, .paddle1, .paddle2, .paddle3, .paddle4]
        case .other: return common
        case .keyboardMouse: return []
        }
    }

    /// The name printed on this kind of controller.
    func name(of button: PadButton) -> String {
        switch (self, button) {
        case (.dualSense, .a), (.dualShock, .a): "Cross"
        case (.dualSense, .b), (.dualShock, .b): "Circle"
        case (.dualSense, .x), (.dualShock, .x): "Square"
        case (.dualSense, .y), (.dualShock, .y): "Triangle"
        case (.dualSense, .menu), (.dualShock, .menu): "Options"
        case (.dualSense, .options): "Create"
        case (.dualShock, .options): "Share"
        case (.dualSense, .l1), (.dualShock, .l1): "L1"
        case (.dualSense, .r1), (.dualShock, .r1): "R1"
        case (.dualSense, .l3), (.dualShock, .l3): "L3 (press left stick)"
        case (.dualSense, .r3), (.dualShock, .r3): "R3 (press right stick)"
        case (_, .a): "A"
        case (_, .b): "B"
        case (_, .x): "X"
        case (_, .y): "Y"
        case (_, .l1): "LB"
        case (_, .r1): "RB"
        case (_, .l3): "Press left stick"
        case (_, .r3): "Press right stick"
        case (_, .menu): "Menu"
        case (_, .options): "View"
        case (_, .up): "D-pad up"
        case (_, .down): "D-pad down"
        case (_, .left): "D-pad left"
        case (_, .right): "D-pad right"
        case (_, .touchpad): "Touchpad press"
        case (_, .share): "Share"
        case (_, .paddle1): "Paddle P1"
        case (_, .paddle2): "Paddle P2"
        case (_, .paddle3): "Paddle P3"
        case (_, .paddle4): "Paddle P4"
        }
    }
}
