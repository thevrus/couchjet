import CoreHaptics
import GameController
import SwiftUI

/// How hard the controller shakes: the game's rumble is scaled by this before it drives the motors.
enum VibrationStrength: String, CaseIterable, Identifiable, Sendable {
    case light, medium, strong
    var id: Self { self }
    var title: String {
        switch self {
        case .light: "Light"
        case .medium: "Medium"
        case .strong: "Strong"
        }
    }
    var scale: Float {
        switch self {
        case .light: 0.4
        case .medium: 0.7
        case .strong: 1
        }
    }
    /// The saved choice, Strong when none (so nobody feels a change).
    static var saved: VibrationStrength {
        UserDefaults.standard.string(forKey: SettingKey.vibrationStrength).flatMap(Self.init) ?? .strong
    }
}

/// Live view of game controllers connected to this Mac (GameController framework).
@Observable @MainActor
final class Controllers {
    struct Pad: Identifiable, Equatable {
        let id: ObjectIdentifier
        var name: String
        var isDualSense: Bool
        /// Which button map it uses.
        var kind: ControllerKind
        /// What Settings and toasts call it: the PlayStation pads by model, others by vendor name.
        var displayName: String { isDualSense || kind == .dualShock ? kind.title : name }
        var battery: Float?
        var charging: Bool
    }

    private(set) var pads: [Pad] = []

    var dualSense: Pad? { pads.first(where: \.isDualSense) }
    /// PlayStation pads first, the DualSense ahead of the DualShock 4.
    var primary: Pad? { dualSense ?? pads.first(where: { $0.kind == .dualShock }) ?? pads.first }

    /// Set by the app; the PS button starts the quick-play target through it.
    weak var library: Library?
    /// Open stream windows. The PS button starts a game only when none is open.
    var streamWindows = 0 {
        didSet {
            guard isStreaming != (oldValue > 0) else { return }
            updateMotionSensors()
            // The A that started the game, or a button held as it ends, belongs to the side it
            // was pressed on: it counts again only after it is let go.
            for id in installed { gates[id, default: ButtonGate()].suppressed = ~0 }
            // In a game the pad drives the console; no ring on a sheet over it (the passcode).
            if isStreaming {
                PadFocus.shared.hideRing()
                // A failed menu click mustn't hold back the game's rumble.
                rumbleFailures = 0
                rumbleRetryAt = .now
            }
        }
    }
    var isStreaming: Bool { streamWindows > 0 }
    /// A game is in Picture in Picture: the pad keeps playing it while another app
    /// is in front. Otherwise macOS sends pad input only to the frontmost app.
    @ObservationIgnored private(set) var playsInBackground = false {
        didSet {
            guard playsInBackground != oldValue else { return }
            #if os(macOS)
            GCController.shouldMonitorBackgroundEvents = playsInBackground
            #endif
            if !playsInBackground, !AppActivity.isActive, isStreaming { releaseInput() }
        }
    }
    /// One stream window's Picture in Picture opened or closed (`on` false also when it closes):
    /// the pad plays in the background while any game is in it.
    func updatePlaysInBackground(window: UUID, inPictureInPicture on: Bool) {
        playsInBackground = on || (library?.streamControlsByWindow
            .contains { $0.key != window && $0.value.inPictureInPicture } ?? false)
    }
    /// Pad input reaches the game: Couchjet is in front, or a game floats in Picture in Picture.
    private var takesInput: Bool { AppActivity.isActive || playsInBackground }
    /// A stream window is connecting or playing, not showing that it failed or ended.
    private var hasLiveStream: Bool { library?.streamControlsByWindow.values.contains(where: \.isLive) ?? false }
    /// What the last pad snapshot went to: the game (true) or the UI.
    @ObservationIgnored private var padInGame = false

    private var observers: [NSObjectProtocol] = []
    /// One haptic engine per handle (or one for both), kept for the pad's lifetime as Apple
    /// recommends; its player is remade after a stop or a server reset.
    private struct Motor {
        let engine: CHHapticEngine
        var player: CHHapticPatternPlayer?
        var startedAt = ContinuousClock.now
    }
    private var rumble: [Motor] = []
    private var rumbleOwner: ObjectIdentifier?
    /// The engines are started; false after a stop or reset, so the next rumble starts them.
    private var rumblePlaying = false
    /// No rumble before this, after a failure. Every rumble call is a blocking call into the
    /// haptics server on the main thread; retrying each event (hundreds a second) starved the
    /// picture on iPad.
    @ObservationIgnored private var rumbleRetryAt = ContinuousClock.now
    @ObservationIgnored private var rumbleFailures = 0
    /// The game's current trigger effects, re-applied when the app becomes active again.
    private var lastTriggers: (TriggerEffect, TriggerEffect)?

    init() {
        for name in [Notification.Name.GCControllerDidConnect, .GCControllerDidDisconnect] {
            observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.refresh() }
            })
        }
        // Input stops while another app is frontmost (GCController.shouldMonitorBackgroundEvents);
        // re-send the game's last trigger effect on return in case the pad dropped it.
        observers.append(NotificationCenter.default.addObserver(
            forName: AppActivity.didBecomeActive, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.isStreaming, let (left, right) = self.lastTriggers else { return }
                self.apply(.triggers(left: left, right: right))
            }
        })
        // Pads stop reporting while another app is in front: let go of everything first, so no
        // button or stick stays held on the console.
        observers.append(NotificationCenter.default.addObserver(
            forName: AppActivity.didResignActive, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                // Runs before StreamView turns on Picture in Picture for the same switch, so held
                // buttons drop for a moment then too; the next pad report presses them again.
                if self?.isStreaming == true, self?.playsInBackground == false { self?.releaseInput() }
            }
        })
        #if os(macOS)
        menuKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard Self.isMenuKey(event), let window = event.window else { return event }
            nonisolated(unsafe) let target = window
            let repeated = event.isARepeat
            // Only in a game's own window, so F10 in Settings or the library stays theirs. There
            // it is always taken, even before the game is up, so it never beeps.
            let inGame = MainActor.assumeIsolated {
                guard let controls = self?.library?.streamControlsByWindow.values.first(where: { $0.isWindow(target) })
                else { return false }
                if !repeated, controls.canQuickMenu { controls.toggleQuickMenu() }
                return true
            }
            return inGame ? nil : event
        }
        #endif
        refresh()
        // Battery has no change notification; a slow poll is enough for a percentage.
        bluetoothBattery.onChange = { [weak self] in self?.refresh() }
        Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(30))
                self?.refresh()
            }
        }
    }

    #if os(macOS)
    /// F10 (fn-F10 on a Mac keyboard, where F10 alone is Mute) opens or closes the quick menu,
    /// beside ⌘K, as the overlay key PC players know. No game key: `KeyboardKey` has no F keys.
    @ObservationIgnored private var menuKeyMonitor: Any?

    /// F10 with no modifier but the function flag every F key carries.
    nonisolated static func isMenuKey(_ event: NSEvent) -> Bool {
        let f10: UInt16 = 0x6D   // kVK_F10
        return event.keyCode == f10
            && event.modifierFlags.intersection([.command, .option, .control, .shift]).isEmpty
    }
    #endif

    /// Reads the charge GameController can't (Xbox pads over Bluetooth); only started once such a pad shows up.
    private let bluetoothBattery = BluetoothBattery()

    func refresh() {
        let controllers = GCController.controllers()
        let unreadable = controllers.contains { ($0.battery?.batteryState ?? .unknown) == .unknown }
        if unreadable { bluetoothBattery.poll() }
        let next = controllers.map { c in
            Pad(
                id: ObjectIdentifier(c),
                name: c.vendorName ?? "Controller",
                isDualSense: c.extendedGamepad is GCDualSenseGamepad,
                kind: c.extendedGamepad.map(ControllerKind.init) ?? .other,
                // Xbox pads over Bluetooth report 0 with an unknown state; BluetoothBattery reads their charge instead.
                battery: c.battery.flatMap { $0.batteryState == .unknown ? nil : $0.batteryLevel }
                    ?? c.vendorName.flatMap { bluetoothBattery.levels[$0] },
                charging: c.battery?.batteryState == .charging)
        }
        if next != pads { pads = next }
        // Once per controller: re-installing would reset the PS button's release guard.
        for c in GCController.controllers() where installed.insert(ObjectIdentifier(c)).inserted {
            installInput(on: c)
        }
        updateMotionSensors()
        installed.formIntersection(next.map(\.id))
        gates = gates.filter { installed.contains($0.key) }
        for (id, task) in repeats where !installed.contains(id) {
            task.cancel()
            repeats[id] = nil
        }
        // The pad driving the console changed or left: let go of whatever it held.
        let source = feedbackPad.map(ObjectIdentifier.init)
        if source != inputSource {
            inputSource = source
            if isStreaming { releaseInput() }
        }
        // The controller holding the rumble engines went away.
        if let owner = rumbleOwner, !next.contains(where: { $0.id == owner }) { stopRumble(release: true) }
    }

    // MARK: Input to the console

    /// Controllers whose handlers are installed.
    private var installed: Set<ObjectIdentifier> = []

    /// Which of a pad's pressed buttons count, kept between its snapshots. `seen` and
    /// `unsuppressed` take physical buttons (`PadButton` bits), before any remap; `edges` takes
    /// the console bits library navigation acts on.
    private struct ButtonGate {
        /// Buttons seen released since the pad connected. A pad can report a button "pressed" as
        /// it connects (the PS button did); it counts only after a release, so a stale press
        /// never reaches the console.
        var seenReleased: UInt32 = 0
        /// Down when a stream opened or closed: the A that started the game, or a button held as
        /// it ends, belongs to the side it was pressed on and counts again only after release.
        var suppressed: UInt32 = 0
        /// What library navigation saw last, so a press acts once, not on every change.
        var previous: UInt32 = 0

        mutating func seen(_ buttons: UInt32) -> UInt32 {
            seenReleased |= ~buttons
            return buttons & seenReleased
        }

        mutating func unsuppressed(_ buttons: UInt32) -> UInt32 {
            suppressed &= buttons
            return buttons & ~suppressed
        }

        /// Buttons down now that weren't at the last call.
        mutating func edges(_ held: UInt32) -> UInt32 {
            defer { previous = held }
            return held & ~previous
        }
    }

    /// Per installed pad. Written on every pad event; no view reads it.
    @ObservationIgnored private var gates: [ObjectIdentifier: ButtonGate] = [:]
    /// The one pad that drives the console (the same one that gets rumble). Snapshots from two
    /// pads would overwrite each other's held buttons.
    private var inputSource: ObjectIdentifier?

    /// Every change on the source pad goes to the playing stream as a full state snapshot, on
    /// the main queue (GameController's default handler queue), with no polling or buffering.
    private func installInput(on controller: GCController) {
        guard let pad = controller.extendedGamepad else { return }
        let id = ObjectIdentifier(controller)
        let name = Self.padName(controller)
        let kind = ControllerKind(pad)
        // Share is the touchpad on an Xbox pad; keep macOS from taking screenshots with it.
        (pad as? GCXboxGamepad)?.buttonShare?.preferredSystemGestureState = .disabled
        let send: @MainActor (GCExtendedGamepad) -> Void = { [weak self] pad in
            guard let self else { return }
            var pressed = self.gates[id, default: ButtonGate()].seen(Self.pressed(on: pad))
            guard self.takesInput else { return }
            // The pad drives the game only while one is live; a stream that failed or ended hands
            // it to its Try Again and Close. A button held across the switch counts again only
            // after it is let go, so Circle held in the game doesn't close the failure screen.
            let live = self.isStreaming && self.hasLiveStream
            if live != self.padInGame {
                self.padInGame = live
                for pad in self.installed { self.gates[pad, default: ButtonGate()].suppressed = ~0 }
                if live { PadFocus.shared.hideRing() }
            }
            // Not where holding Menu is PS: there Menu belongs to `menuAsPS`.
            if live, self.inputSource == id, !self.homeKeptBySystem.contains(id) {
                self.watchMenuChord(pressed, on: id)
            }
            pressed = self.gates[id, default: ButtonGate()].unsuppressed(pressed)
            guard live else {
                let buttons = Self.consoleButtons(pressed, map: self.buttonMap(for: kind), inGame: false)
                return self.navigate(Self.state(of: pad, buttons: buttons), from: id)
            }
            guard self.inputSource == id else { return }
            InputRoute.send(self.composed(pad, pressed: pressed, kind: kind, padName: name))
        }
        pad.valueChangedHandler = { pad, _ in MainActor.assumeIsolated { send(pad) } }
        // Motion has its own handler, at the sensor rate; the snapshot carries it either way.
        controller.motion?.valueChangedHandler = { [weak pad] _ in
            MainActor.assumeIsolated { if let pad { send(pad) } }
        }
        installHomeButton(on: controller) { [weak pad] in if let pad { send(pad) } }
    }

    /// The PlayStation pads' gyro and accelerometer cost battery and Bluetooth bandwidth, so they run
    /// only while a stream window is open.
    private func updateMotionSensors() {
        for c in GCController.controllers() {
            guard let motion = c.motion, motion.sensorsRequireManualActivation,
                  motion.sensorsActive != isStreaming else { continue }
            motion.sensorsActive = isStreaming
            streamLog.info("motion \(c.vendorName ?? "pad", privacy: .public) sensors=\(self.isStreaming, privacy: .public)")
            guard isStreaming else { continue }
            // One reading at rest, so a person can check the axes against the console (lying
            // flat should read accel about [0, 1, 0]).
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak motion] in
                guard let motion, let pad = motion.controller?.extendedGamepad else { return }
                let s = Self.state(of: pad, buttons: 0)
                streamLog.info("motion sample accel=\(s.accel, privacy: .public) gyro=\(s.gyro, privacy: .public) rotation=\(motion.hasRotationRate, privacy: .public)")
            }
        }
    }

    /// Lets go of everything, so nothing stays held while the app is in the background.
    func releaseInput() {
        psHold?.cancel()
        psHold = nil
        menuChordHold?.cancel()
        menuChordHold = nil
        menuChordDown = 0
        endMenuChordWait()
        menuChordTapEnd?.cancel()
        menuChordTapEnd = nil
        menuChordTap = 0
        psTapEnd?.cancel()
        psTapping = false
        menuHold?.cancel()
        menuHold = nil
        menuTapEnd?.cancel()
        menuDown = false
        menuIsPS = false
        menuTapping = false
        screenEnds.values.forEach { $0.cancel() }
        screenEnds = [:]
        screenButtons = 0
        #if os(macOS)
        // A key held through this counts again only once it is pressed again.
        heldKeys = []
        heldMouse = []
        look = MouseLook()
        #endif
        keyboardMouse = PadState()
        InputRoute.send(EngineController(
            buttons: 0, leftX: 0, leftY: 0, rightX: 0, rightY: 0, l2: 0, r2: 0, gyro: [], accel: [], touches: []))
    }

    /// The physical buttons down on `pad`, as `PadButton` bits. What each one sends to the
    /// console is `InputSource.standard` (Xbox Share and the first Elite paddle are the
    /// touchpad), unless the player remapped it (`consoleButtons`).
    static func pressed(on pad: GCExtendedGamepad) -> UInt32 {
        var b: UInt32 = 0
        func set(_ button: PadButton, _ input: GCControllerButtonInput?) {
            if input?.isPressed == true { b |= button.bit }
        }
        set(.a, pad.buttonA)
        set(.b, pad.buttonB)
        set(.x, pad.buttonX)
        set(.y, pad.buttonY)
        set(.left, pad.dpad.left)
        set(.right, pad.dpad.right)
        set(.up, pad.dpad.up)
        set(.down, pad.dpad.down)
        set(.l1, pad.leftShoulder)
        set(.r1, pad.rightShoulder)
        set(.l3, pad.leftThumbstickButton)
        set(.r3, pad.rightThumbstickButton)
        set(.menu, pad.buttonMenu)
        set(.options, pad.buttonOptions)
        set(.touchpad, (pad as? GCDualSenseGamepad)?.touchpadButton ?? (pad as? GCDualShockGamepad)?.touchpadButton)
        if let xbox = pad as? GCXboxGamepad {
            set(.share, xbox.buttonShare)
            // Paddles are only reported on the controller's default profile (GCXboxGamepad.h).
            set(.paddle1, xbox.paddleButton1)
            set(.paddle2, xbox.paddleButton2)
            set(.paddle3, xbox.paddleButton3)
            set(.paddle4, xbox.paddleButton4)
        }
        return b
    }

    /// The one place physical buttons become the console's (`ButtonMap`). In a game they go
    /// through `map`, the player's map for this kind of controller; in the menus through the
    /// usual layout, so a remap can never take Cross or Circle away from Settings. `menuApart`
    /// leaves Menu out, for `menuAsPS` to send.
    nonisolated static func consoleButtons(
        _ pressed: UInt32, map: ButtonMap, inGame: Bool, menuApart: Bool = false
    ) -> UInt32 {
        consoleState(pressed, map: map, inGame: inGame, menuApart: menuApart).buttons
    }

    /// `consoleButtons` with what the map sends besides buttons: a trigger pulled or the left
    /// stick pushed by a button remapped to one.
    nonisolated static func consoleState(
        _ pressed: UInt32, map: ButtonMap, inGame: Bool, menuApart: Bool = false
    ) -> PadState {
        let pressed = menuApart ? pressed & ~PadButton.menu.bit : pressed
        return (inGame ? map : .standard).state(for: PadButton.all(in: pressed).map(InputSource.pad))
    }

    /// What the keyboard and mouse send through `map`: the keys and buttons held, the mouse's
    /// movement as the right stick. While Command is down the keys send nothing, so ⌘W or ⌘Q
    /// never moves or presses anything in the game on its way to Couchjet's menus.
    nonisolated static func keyboardMouseState(
        keys: Set<KeyboardKey>, mouse: Set<MouseButton>, command: Bool, look: MouseLook, map: ButtonMap
    ) -> PadState {
        let held = (command ? [] : keys.map(InputSource.key)) + mouse.map(InputSource.mouse)
        var state = map.state(for: held)
        state.right = look.stick
        return state
    }

    /// One finger on the touchpad. GameController reports it as -1...1 with +y up and exactly
    /// 0,0 when no finger is down; the engine wants 0...1 from the top-left. The same for the
    /// DualSense and the DualShock 4 on purpose: GameController already normalises each pad's
    /// own surface (the DS4's 1920x942 grid is wider than the DualSense's 1920x1080), and the
    /// engine scales 0...1 to the console's grid (`touch_max` in rp-ffi), so the full pad
    /// surface maps to the full console touchpad. A DS4 swipe edge to edge is an edge to edge
    /// swipe on the console, with no unit conversion here.
    nonisolated static func touch(slot: Int, x: Float, y: Float) -> EngineTouch? {
        guard x != 0 || y != 0 else { return nil }
        return EngineTouch(slot: UInt8(slot), x: (x + 1) / 2, y: (1 - y) / 2)
    }

    /// `pad`'s sticks, triggers, touchpad and motion, with `buttons` as the console's button bits.
    /// PS isn't read here: `composed` adds it once the home button's tap is known
    /// (`homeReleased`), or from Menu held on a pad whose home button the system keeps.
    static func state(of pad: GCExtendedGamepad, buttons: UInt32) -> EngineController {
        let b = buttons
        func axis(_ v: Float) -> Int16 { Int16((max(-1, min(1, v)) * 32767).rounded()) }
        func trigger(_ v: Float) -> UInt8 { UInt8((max(0, min(1, v)) * 255).rounded()) }
        var touches: [EngineTouch] = []
        let fingers: [GCControllerDirectionPad]
        switch pad {
        case let ds as GCDualSenseGamepad: fingers = [ds.touchpadPrimary, ds.touchpadSecondary]
        case let ds4 as GCDualShockGamepad: fingers = [ds4.touchpadPrimary, ds4.touchpadSecondary]
        default: fingers = []
        }
        for (slot, finger) in fingers.enumerated() {
            if let touch = touch(slot: slot, x: finger.xAxis.value, y: finger.yAxis.value) { touches.append(touch) }
        }
        // GameController's acceleration is gravity's direction (at rest -1 on the up axis); the
        // console wants the reaction (+1 up). Rotation follows the right-hand rule in both.
        var gyro: [Float] = [], accel: [Float] = []
        if let m = pad.controller?.motion, m.sensorsActive || !m.sensorsRequireManualActivation {
            if m.hasRotationRate { gyro = [Float(m.rotationRate.x), Float(m.rotationRate.y), Float(m.rotationRate.z)] }
            accel = [Float(-m.acceleration.x), Float(-m.acceleration.y), Float(-m.acceleration.z)]
        }
        return EngineController(
            buttons: b,
            leftX: axis(pad.leftThumbstick.xAxis.value), leftY: axis(pad.leftThumbstick.yAxis.value),
            rightX: axis(pad.rightThumbstick.xAxis.value), rightY: axis(pad.rightThumbstick.yAxis.value),
            l2: trigger(pad.leftTrigger.value), r2: trigger(pad.rightTrigger.value),
            gyro: gyro, accel: accel, touches: touches)
    }

    // MARK: PS button

    nonisolated static let crossBit: UInt32 = 1 << 0
    nonisolated static let circleBit: UInt32 = 1 << 1
    nonisolated static let squareBit: UInt32 = 1 << 2
    nonisolated static let triangleBit: UInt32 = 1 << 3
    nonisolated static let leftBit: UInt32 = 1 << 4
    nonisolated static let rightBit: UInt32 = 1 << 5
    nonisolated static let upBit: UInt32 = 1 << 6
    nonisolated static let downBit: UInt32 = 1 << 7
    nonisolated static let l1Bit: UInt32 = 1 << 8
    nonisolated static let r1Bit: UInt32 = 1 << 9
    nonisolated static let l3Bit: UInt32 = 1 << 10
    nonisolated static let r3Bit: UInt32 = 1 << 11
    nonisolated static let optionsBit: UInt32 = 1 << 12
    nonisolated static let createBit: UInt32 = 1 << 13
    nonisolated static let touchpadBit: UInt32 = 1 << 14
    nonisolated static let psBit: UInt32 = 1 << 15
    /// While streaming, holding PS this long shows or hides the stream bar.
    private static let psHoldTime = Duration.milliseconds(600)
    /// Pads whose home button the system keeps even when asked not to; on these, holding Menu
    /// stands in for PS (`menuAsPS`).
    @ObservationIgnored private var homeKeptBySystem: Set<ObjectIdentifier> = []
    /// Holding Menu this long on such a pad is PS; a shorter press is Options.
    private static let menuHoldTime = Duration.seconds(1)
    private var menuDown = false
    /// Runs while Menu is down and hasn't been held long enough to be PS yet.
    private var menuHold: Task<Void, Never>?
    /// Menu was held past `menuHoldTime`: PS until it is let go.
    private var menuIsPS = false
    /// A short Menu press is being passed on to the console as Options.
    private var menuTapping = false
    private var menuTapEnd: Task<Void, Never>?
    /// Create and Options held together this long open or close the quick menu (View and Menu on
    /// an Xbox pad), as a pad-only player's way in. Pressed within `menuChordWaitTime` of each
    /// other, neither reaches the console: one pressed alone waits that long before it is sent.
    private static let menuChordTime = Duration.milliseconds(500)
    private static let menuChordWaitTime = Duration.milliseconds(80)
    private static let menuChord = PadButton.options.bit | PadButton.menu.bit
    /// Runs while the chord is held and hasn't fired yet.
    private var menuChordHold: Task<Void, Never>?
    /// The chord's buttons down at the last snapshot.
    private var menuChordDown: UInt32 = 0
    /// One of them, just pressed alone, held back while it waits for the other.
    private var menuChordWait: UInt32 = 0
    private var menuChordWaitEnd: Task<Void, Never>?
    /// Let go while it waited: a short press, sent now as a 100 ms tap, as `tap` sends.
    private var menuChordTap: UInt32 = 0
    private var menuChordTapEnd: Task<Void, Never>?

    /// Whether holding Create and Options opens the quick menu with the pad driving the game: not
    /// where holding Menu is PS (`menuAsPS`).
    var menuChordWorks: Bool { inputSource.map { !homeKeptBySystem.contains($0) } ?? false }
    /// Runs while PS is down in a stream and the hold hasn't fired yet.
    private var psHold: Task<Void, Never>?
    /// A short press is being passed on to the console.
    private var psTapping = false
    private var psTapEnd: Task<Void, Never>?

    /// `resend` pushes the pad's current state to the stream.
    private func installHomeButton(on controller: GCController, resend: @escaping @MainActor () -> Void) {
        guard let home = controller.extendedGamepad?.buttonHome else { return }
        let id = ObjectIdentifier(controller)
        // Keep the system from also reacting to the PS button (API available since macOS 11).
        // iPadOS 27 ignores this for the Xbox button (still bound, no presses arrive; 2026-11-29),
        // which is why holding Menu is PS on such a pad (`menuAsPS`).
        home.preferredSystemGestureState = .disabled
        streamLog.info("home button \(Self.padName(controller), privacy: .public) systemGesture=\(home.isBoundToSystemGesture, privacy: .public)")
        #if os(iOS)
        if home.isBoundToSystemGesture { homeKeptBySystem.insert(id) }
        #endif
        // A pad can report "pressed" as it connects or as the app launches, which opened a stream
        // nobody asked for. Only a press that follows a release seen here counts.
        nonisolated(unsafe) var armed = false
        home.pressedChangedHandler = { [weak self] _, _, pressed in
            guard pressed else {
                armed = true
                MainActor.assumeIsolated { self?.homeReleased(on: id, resend: resend) }
                return
            }
            guard armed else { return }
            armed = false
            MainActor.assumeIsolated { self?.homePressed(on: id) }
        }
    }

    private func homePressed(on id: ObjectIdentifier) {
        guard takesInput else { return }
        guard isStreaming else { return quickPlay() }
        guard inputSource == id else { return }
        psHold?.cancel()
        psHold = Task { [weak self] in
            try? await Task.sleep(for: Self.psHoldTime)
            guard let self, !Task.isCancelled else { return }
            self.psHold = nil
            self.library?.streamControls?.toggleBar()
        }
    }

    /// `menuChord` on the source pad's physical buttons. One pressed alone waits briefly
    /// (`menuChordWait`, left out by `composed`). Both down starts the hold and keeps both from the
    /// console through the gate until each is let go; letting either go first cancels it. Both
    /// already held back means this press of the chord has started (or fired).
    private func watchMenuChord(_ pressed: UInt32, on id: ObjectIdentifier) {
        let down = pressed & Self.menuChord
        let pressedNow = down & ~menuChordDown
        let letGo = menuChordDown & ~down
        menuChordDown = down
        if down == Self.menuChord {
            endMenuChordWait()
            guard gates[id, default: ButtonGate()].suppressed & Self.menuChord != Self.menuChord else { return }
            gates[id, default: ButtonGate()].suppressed |= Self.menuChord
            menuChordHold = Task { [weak self] in
                try? await Task.sleep(for: Self.menuChordTime)
                guard let self, !Task.isCancelled else { return }
                self.menuChordHold = nil
                // Still the game this pad drives.
                guard self.isStreaming, self.hasLiveStream, self.inputSource == id else { return }
                self.library?.streamControls?.toggleQuickMenu()
            }
            return
        }
        menuChordHold?.cancel()
        menuChordHold = nil
        if letGo & menuChordWait != 0 {
            tapMenuChord(letGo & menuChordWait)
            menuChordWait &= ~letGo
        }
        // A button held over from before the stream stays the gate's, not the wait's.
        let fresh = pressedNow & ~gates[id, default: ButtonGate()].suppressed
        guard fresh != 0 else { return }
        menuChordWait |= fresh
        menuChordWaitEnd?.cancel()
        menuChordWaitEnd = Task { [weak self] in
            try? await Task.sleep(for: Self.menuChordWaitTime)
            guard let self, !Task.isCancelled else { return }
            self.endMenuChordWait()
            self.pushScreenButtons()
        }
    }

    private func endMenuChordWait() {
        menuChordWait = 0
        menuChordWaitEnd?.cancel()
        menuChordWaitEnd = nil
    }

    private func tapMenuChord(_ buttons: UInt32) {
        menuChordTap |= buttons
        menuChordTapEnd?.cancel()
        menuChordTapEnd = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(100))
            guard let self, !Task.isCancelled else { return }
            self.menuChordTap = 0
            self.menuChordTapEnd = nil
            self.pushScreenButtons()
        }
    }

    /// Released before the hold fired: it was a tap, so the console gets a short press now.
    private func homeReleased(on id: ObjectIdentifier, resend: @escaping @MainActor () -> Void) {
        guard inputSource == id, let hold = psHold else { return }
        hold.cancel()
        psHold = nil
        psTapEnd?.cancel()   // an earlier tap's timer must not cut this one short
        psTapping = true
        resend()
        psTapEnd = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(100))
            guard let self, !Task.isCancelled else { return }
            self.psTapping = false
            resend()
        }
    }

    // MARK: Library navigation

    /// Any pad, any model, in whichever window or sheet is in front (`PadFocus`): the d-pad or
    /// left stick moves the ring, Cross (A on Xbox) uses what it is on, Circle (B) closes a sheet
    /// or Settings, Options (Menu) opens Settings. L1 and R1 step through the consoles.
    private func navigate(_ pad: EngineController, from id: ObjectIdentifier) {
        var held = pad.buttons
        // The stick counts once it is past half way (+y is up).
        if pad.leftY > Int16.max / 2 { held |= Self.upBit }
        if pad.leftY < Int16.min / 2 { held |= Self.downBit }
        if pad.leftX < Int16.min / 2 { held |= Self.leftBit }
        if pad.leftX > Int16.max / 2 { held |= Self.rightBit }
        let pressed = gates[id, default: ButtonGate()].edges(held)
        guard pressed != 0 else { return }
        let focus = PadFocus.shared
        if let pad = GCController.controllers().first(where: { ObjectIdentifier($0) == id })?.extendedGamepad {
            focus.use(pad)
        }
        for (bit, direction) in Self.directions where pressed & bit != 0 {
            focus.move(direction)
            repeatMove(bit, direction, on: id)
        }
        if pressed & Self.crossBit != 0, focus.activate() { click(on: id) }
        if pressed & Self.circleBit != 0 { focus.back() }
        if pressed & Self.optionsBit != 0 { focus.showSettings() }
        if let library, library.isLibraryFrontmost {
            if pressed & Self.l1Bit != 0 { library.moveSelection(by: -1) }
            if pressed & Self.r1Bit != 0 { library.moveSelection(by: 1) }
        }
    }

    private static let directions: [(UInt32, PadFocus.Direction)] =
        [(upBit, .up), (downBit, .down), (leftBit, .left), (rightBit, .right)]

    /// A direction held down keeps moving, as a held arrow key does: after a pause, then steadily.
    @ObservationIgnored private var repeats: [ObjectIdentifier: Task<Void, Never>] = [:]

    private func repeatMove(_ bit: UInt32, _ direction: PadFocus.Direction, on id: ObjectIdentifier) {
        repeats[id]?.cancel()   // the newest direction pressed is the one that repeats
        repeats[id] = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(420))
            // Still held, per the last state navigation saw. A game starting or the app going to
            // the back stops navigation, and with it the repeat.
            while let self, !Task.isCancelled, !self.padInGame, AppActivity.isActive,
                  let gate = self.gates[id], gate.previous & bit != 0 {
                PadFocus.shared.move(direction)
                try? await Task.sleep(for: .milliseconds(110))
            }
        }
    }

    // MARK: On-screen buttons

    /// Buttons pressed from the quick menu, merged into every pad snapshot while they're down.
    private var screenButtons: UInt32 = 0
    private var screenEnds: [UInt32: Task<Void, Never>] = [:]

    /// A short press (down, 100 ms, up) of `button`, for a player without a pad. The pad's own
    /// state rides along, so held inputs aren't wiped.
    func tap(_ button: UInt32) {
        guard isStreaming else { return }
        screenEnds[button]?.cancel()   // a second tap restarts the press
        screenButtons |= button
        pushScreenButtons()
        screenEnds[button] = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(100))
            guard let self, !Task.isCancelled else { return }
            self.screenEnds[button] = nil
            self.screenButtons &= ~button
            self.pushScreenButtons()
        }
    }

    /// iPadOS can keep the Xbox button to itself, so on such a pad Menu held for a second is PS,
    /// held until Menu is let go (a longer hold opens the PS5 home screen). A shorter press goes
    /// to the console when it is let go, as `tap`: what Menu is mapped to (Options unless the
    /// player changed it), a trigger or stick direction included, for the same 100 ms. Chords
    /// weren't usable: View + Menu came through as Menu alone (2026-11-29), and games use
    /// L3 + R3. `down` is the physical Menu button, so no remap can leave such a pad without PS.
    /// Returns what to add to the snapshot.
    private func menuAsPS(down: Bool, tap: PadState) -> PadState {
        if down != menuDown {
            menuDown = down
            if down {
                menuHold = Task { [weak self] in
                    try? await Task.sleep(for: Self.menuHoldTime)
                    guard let self, !Task.isCancelled else { return }
                    self.menuHold = nil
                    self.menuIsPS = true
                    self.pushScreenButtons()
                }
            } else if menuIsPS {
                menuIsPS = false
            } else {
                menuHold?.cancel()
                menuHold = nil
                menuTapEnd?.cancel()
                menuTapping = true
                menuTapEnd = Task { [weak self] in
                    try? await Task.sleep(for: .milliseconds(100))
                    guard let self, !Task.isCancelled else { return }
                    self.menuTapping = false
                    self.pushScreenButtons()
                }
            }
        }
        var added = menuTapping ? tap : PadState()
        if menuIsPS { added.buttons |= Self.psBit }
        return added
    }

    private func pushScreenButtons() {
        var state = EngineController(
            buttons: 0, leftX: 0, leftY: 0, rightX: 0, rightY: 0, l2: 0, r2: 0, gyro: [], accel: [], touches: [])
        if let source = GCController.controllers().first(where: { ObjectIdentifier($0) == inputSource }),
           let pad = source.extendedGamepad {
            // Through the same gate as `send`, so a button held across a stream switch or a remap
            // doesn't come back on a tap or a Menu timer before it is let go.
            let id = ObjectIdentifier(source)
            var pressed = gates[id, default: ButtonGate()].seen(Self.pressed(on: pad))
            pressed = gates[id, default: ButtonGate()].unsuppressed(pressed)
            state = composed(pad, pressed: pressed, kind: ControllerKind(pad), padName: Self.padName(source))
        } else {
            state.buttons |= screenButtons
            state = keyboardMouse.merged(into: state)
        }
        InputRoute.send(state)
    }

    /// What reaches the console for a snapshot of `pressed` physical buttons: them through the
    /// player's map, the PS button held back until it is known to be a tap, on-screen buttons
    /// merged in, and the pad's dead zone applied.
    private func composed(
        _ pad: GCExtendedGamepad, pressed: UInt32, kind: ControllerKind, padName: String
    ) -> EngineController {
        let map = buttonMap(for: kind)
        let menuHoldsPS = inputSource.map(homeKeptBySystem.contains) ?? false
        // A Create or Options press waiting to see if it is the quick menu's chord stays back,
        // and one let go while it waited goes as a tap.
        let mapped = Self.consoleState(pressed & ~menuChordWait, map: map, inGame: true, menuApart: menuHoldsPS)
        let chordTap = menuChordTap == 0 ? PadState() : map.state(for: PadButton.all(in: menuChordTap).map(InputSource.pad))
        var state = Self.state(of: pad, buttons: mapped.buttons)
        if psTapping { state.buttons |= Self.psBit }
        let menu = menuHoldsPS
            ? menuAsPS(down: pressed & PadButton.menu.bit != 0, tap: map.state(for: [.pad(.menu)]))
            : PadState()
        state.buttons |= screenButtons
        if deadzonePad == padName {
            Self.applyDeadzone(deadzone.left, &state.leftX, &state.leftY)
            Self.applyDeadzone(deadzone.right, &state.rightX, &state.rightY)
        }
        return keyboardMouse.merged(into: chordTap.merged(into: menu.merged(into: mapped.merged(into: state))))
    }

    private func quickPlay() {
        guard let target = library?.quickPlayTarget else { return }
        library?.requestPlay(target.id)
    }

    // MARK: Feedback from the game

    private var feedbackPad: GCController? {
        // Only full gamepads can drive the console; a remote or a micro gamepad listed first
        // would otherwise block an Xbox pad behind it.
        let all = GCController.controllers().filter { $0.extendedGamepad != nil }
        return all.first { $0.extendedGamepad is GCDualSenseGamepad }
            ?? all.first { $0.extendedGamepad is GCDualShockGamepad } ?? all.first
    }

    private func enabled(_ key: String) -> Bool {
        UserDefaults.standard.object(forKey: key) as? Bool ?? true
    }

    func apply(_ event: SessionEvent) {
        switch event {
        case let .rumble(low, high):
            guard enabled(SettingKey.haptics) else { return stopRumble() }
            setRumble(low: low, high: high)
        case let .triggers(left, right):
            lastTriggers = (left, right)
            guard let pad = feedbackPad?.extendedGamepad as? GCDualSenseGamepad else { return }
            // Switched off mid-game: release whatever effect is still applied.
            let on = enabled(SettingKey.adaptiveTriggers)
            Self.set(pad.leftTrigger, on ? left : .off)
            Self.set(pad.rightTrigger, on ? right : .off)
        default:
            break
        }
    }

    /// Stops rumble and releases the triggers. Call when streaming ends.
    func resetFeedback() {
        lastTriggers = nil
        stopRumble()
        if let pad = feedbackPad?.extendedGamepad as? GCDualSenseGamepad {
            pad.leftTrigger.setModeOff()
            pad.rightTrigger.setModeOff()
        }
    }

    private static func set(_ trigger: GCDualSenseAdaptiveTrigger, _ effect: TriggerEffect) {
        switch effect {
        case .off:
            trigger.setModeOff()
        case let .feedback(start, strength):
            trigger.setModeFeedbackWithStartPosition(start, resistiveStrength: strength)
        case let .weapon(start, end, strength):
            trigger.setModeWeaponWithStartPosition(start, endPosition: end, resistiveStrength: strength)
        case let .vibration(start, amplitude, frequency):
            trigger.setModeVibrationWithStartPosition(start, amplitude: amplitude, frequency: frequency)
        case let .feedbackZones(strengths):
            var s = GCDualSenseAdaptiveTrigger.PositionalResistiveStrengths()
            withUnsafeMutableBytes(of: &s.values) { Self.fill($0, from: strengths) }
            trigger.setModeFeedback(resistiveStrengths: s)
        case let .vibrationZones(amplitudes, frequency):
            var a = GCDualSenseAdaptiveTrigger.PositionalAmplitudes()
            withUnsafeMutableBytes(of: &a.values) { Self.fill($0, from: amplitudes) }
            trigger.setModeVibration(amplitudes: a, frequency: frequency)
        }
    }

    /// Copies up to `discretePositionCount` levels into an imported C float array (a tuple in Swift).
    private static func fill(_ raw: UnsafeMutableRawBufferPointer, from levels: [Float]) {
        let dst = raw.bindMemory(to: Float.self)
        for i in dst.indices { dst[i] = i < levels.count ? levels[i] : 0 }
    }

    // MARK: Stick drift check

    /// How far each stick reads off center with nobody touching it, 0...1 (1 = pushed all the way).
    struct Drift: Equatable {
        var left: Float
        var right: Float
        /// Off-center readings below this are normal wear; above it a game may move by itself.
        static let noticeable: Float = 0.1
    }

    /// True while the drift check is sampling.
    private(set) var isCheckingDrift = false
    /// Result of the last drift check; `nil` before any check.
    private(set) var drift: Drift?

    /// Gives the person a second to let go, then records the largest resting offset of each stick
    /// for two seconds, sampled at about 60 Hz.
    func checkDrift() async {
        guard !isCheckingDrift, let pad = feedbackPad?.extendedGamepad else { return }
        isCheckingDrift = true
        drift = nil
        defer { isCheckingDrift = false }
        try? await Task.sleep(for: .seconds(1))
        var worst = Drift(left: 0, right: 0)
        let end = ContinuousClock.now + .seconds(2)
        while ContinuousClock.now < end, !Task.isCancelled {
            worst.left = max(worst.left, Self.offset(pad.leftThumbstick))
            worst.right = max(worst.right, Self.offset(pad.rightThumbstick))
            try? await Task.sleep(for: .milliseconds(16))
        }
        // A pad that disconnected mid-check reads zero; don't report that as "no drift".
        guard !Task.isCancelled, feedbackPad?.extendedGamepad === pad else { return }
        drift = worst
        // A worn stick rarely rests this far out; someone was still holding it. Keep the old fix.
        guard !wasTouched, let measured = pad.controller.map(Self.padName) else { return }
        let next = Drift(left: Self.deadzone(for: worst.left), right: Self.deadzone(for: worst.right))
        let clean = next == Drift(left: 0, right: 0)
        // A clean pad of another model leaves the saved fix for the drifting model alone.
        if clean, let saved = deadzonePad, saved != measured { return }
        deadzone = next
        deadzonePad = clean ? nil : measured
    }

    /// GameController has no per-unit ID, so a fix follows the model: every pad of that model gets it.
    private static func padName(_ controller: GCController) -> String {
        controller.vendorName ?? "Controller"
    }

    /// The last check saw a stick pushed too far to be drift.
    var wasTouched: Bool { (drift.map { max($0.left, $0.right) } ?? 0) > 0.5 }

    /// Larger than this, the stick loses too much travel; it needs cleaning or a repair.
    static let maxDeadzone: Float = 0.3

    /// Stick travel near center that the console never sees, 0...1 per stick (0 = off). Set by the
    /// drift check so a worn stick stops moving games on its own; it reads the raw pad, so a new
    /// check measures the stick itself and replaces these. Saved across launches.
    private(set) var deadzone = Drift(
        left: Controllers.savedDeadzone(SettingKey.deadzoneLeft),
        right: Controllers.savedDeadzone(SettingKey.deadzoneRight)
    ) {
        didSet {
            UserDefaults.standard.set(deadzone.left, forKey: SettingKey.deadzoneLeft)
            UserDefaults.standard.set(deadzone.right, forKey: SettingKey.deadzoneRight)
        }
    }

    /// Model name of the controller the deadzone was measured on; other models get no deadzone.
    private(set) var deadzonePad = UserDefaults.standard.string(forKey: SettingKey.deadzonePad) {
        didSet { UserDefaults.standard.set(deadzonePad, forKey: SettingKey.deadzonePad) }
    }

    private static func savedDeadzone(_ key: String) -> Float {
        min(maxDeadzone, max(0, UserDefaults.standard.float(forKey: key)))
    }

    /// Turns the drift fix off for both sticks and forgets the last check, so the note clears too.
    func resetDeadzone() {
        deadzone = Drift(left: 0, right: 0)
        deadzonePad = nil
        drift = nil
    }

    /// The measured resting offset plus a 15% margin, or 0 when the drift is normal wear.
    private static func deadzone(for offset: Float) -> Float {
        offset < Drift.noticeable ? 0 : min(maxDeadzone, offset * 1.15)
    }

    /// Radial deadzone: readings inside `dz` become center, the rest is stretched so the stick
    /// still reaches the edge and small moves just past the deadzone stay small.
    static func applyDeadzone(_ dz: Float, _ x: inout Int16, _ y: inout Int16) {
        guard dz > 0 else { return }
        let fx = Float(x) / 32767, fy = Float(y) / 32767
        let r = (fx * fx + fy * fy).squareRoot()
        guard r > dz else { x = 0; y = 0; return }
        let k = (r - dz) / (1 - dz) / r
        func axis(_ v: Float) -> Int16 { Int16((max(-1, min(1, v * k)) * 32767).rounded()) }
        x = axis(fx)
        y = axis(fy)
    }

    private static func offset(_ stick: GCControllerDirectionPad) -> Float {
        min(1, (stick.xAxis.value * stick.xAxis.value + stick.yAxis.value * stick.yAxis.value).squareRoot())
    }

    // MARK: Keyboard and mouse

    /// What the keyboard and mouse hold now, merged into every snapshot sent (`composed`).
    /// Always empty on iPad.
    @ObservationIgnored private var keyboardMouse = PadState()

    #if os(macOS)
    /// The pointer is held and hidden over a stream window, and keys and the mouse play the
    /// game. Only while that window is the focused, full-size game: anything else (another app or
    /// window in front, Picture in Picture, the quick menu, the game ending) lets go.
    private(set) var pointerCaptured = false
    /// When to hold the pointer (`PointerHold`); `pointerCaptured` follows its `held`.
    @ObservationIgnored private var hold = PointerHold()
    /// The stream window `hold` is about: the focused one, or the last one that was.
    @ObservationIgnored private weak var holdWindow: NSWindow?
    @ObservationIgnored private var heldKeys: Set<KeyboardKey> = []
    @ObservationIgnored private var heldMouse: Set<MouseButton> = []
    @ObservationIgnored private var commandDown = false
    @ObservationIgnored private var look = MouseLook()
    /// Mouse movement since the last look tick, counts with +y up.
    @ObservationIgnored private var moved = (x: Float(0), y: Float(0))
    @ObservationIgnored private var lookTicks: Task<Void, Never>?
    @ObservationIgnored private var keyboardMouseHooks: [Any] = []

    /// What the game in `window` is doing: up and playing, in Picture in Picture, under the
    /// quick menu. A stream window in the background doesn't steer the pointer.
    func updatePointer(in window: NSWindow, playing: Bool, small: Bool, menuOpen: Bool) {
        installKeyboardMouse()
        // The first game reports even unfocused, so `hold` learns it is ready behind another
        // window and then waits for a click.
        guard window.isKeyWindow || window === holdWindow || holdWindow == nil else { return }
        holdWindow = window
        apply(.changed(PointerHold.Situation(
            // Off until turned on, in Settings or the quick menu.
            enabled: UserDefaults.standard.object(forKey: SettingKey.keyboardMouse) as? Bool ?? false,
            playing: playing && isStreaming && hasLiveStream,
            small: small, menuOpen: menuOpen, focused: window.isKeyWindow && NSApp.isActive,
            takesUnasked: GCController.controllers().isEmpty)))
    }

    /// A click on the game in `window`.
    func clickedGame(in window: NSWindow, playing: Bool, small: Bool, menuOpen: Bool) {
        updatePointer(in: window, playing: playing, small: small, menuOpen: menuOpen)
        if window === holdWindow { apply(.click) }
    }

    /// The game in `window` went away (window closed, game ended).
    func releasePointer(from window: NSWindow?) {
        guard let window, window === holdWindow else { return }
        var next = hold.situation
        next.playing = false
        apply(.changed(next))
    }

    /// Focus moved: another window or app came in front, or the game's window came back.
    /// `lost` says focus is going even if AppKit doesn't report it yet.
    private func focusChanged(lost: Bool = false) {
        var next = hold.situation
        next.focused = !lost && holdWindow?.isKeyWindow == true && NSApp.isActive
        apply(.changed(next))
    }

    private func apply(_ event: PointerHold.Event) {
        hold.handle(event)
        if hold.held, !pointerCaptured {
            guard let window = holdWindow else { return hold.handle(.letGo) }
            lockPointer(over: window)
        } else if !hold.held, pointerCaptured {
            freePointer()
        }
    }

    /// Hides the pointer over `window` and hands keys and the mouse to the game.
    private func lockPointer(over window: NSWindow) {
        // The pointer waits in the middle of the game, where it comes back when let go.
        if let primary = NSScreen.screens.first {
            let f = window.frame
            CGWarpMouseCursorPosition(CGPoint(x: f.midX, y: primary.frame.maxY - f.midY))
        }
        CGAssociateMouseAndMouseCursorPosition(0)
        NSCursor.hide()
        heldKeys = []
        heldMouse = []
        look = MouseLook()
        moved = (0, 0)
        pointerCaptured = true
        startLookTicks()
    }

    /// Gives the pointer back and lets go of every key and mouse button on the console.
    private func freePointer() {
        pointerCaptured = false
        lookTicks?.cancel()
        lookTicks = nil
        CGAssociateMouseAndMouseCursorPosition(1)
        NSCursor.unhide()
        heldKeys = []
        heldMouse = []
        look = MouseLook()
        updateKeyboardMouse()
    }

    /// Once: GameController's keyboard and mouse handlers, the window and app notices that end a
    /// capture, and an event monitor that keeps keys and clicks from reaching Couchjet's own
    /// windows while captured. GameController reads the devices beside AppKit's events, so
    /// swallowing the events doesn't stop the game from getting them.
    private func installKeyboardMouse() {
        guard keyboardMouseHooks.isEmpty else { return }
        for name in [Notification.Name.GCKeyboardDidConnect, .GCMouseDidConnect] {
            keyboardMouseHooks.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.hookDevices() }
            })
        }
        // Focus: any window becoming or ceasing to be key, Couchjet in front or not.
        let focus: [(NotificationCenter, Notification.Name, lost: Bool)] = [
            (.default, NSWindow.didBecomeKeyNotification, false),
            (.default, NSWindow.didResignKeyNotification, true),
            (.default, NSApplication.didBecomeActiveNotification, false),
            (.default, NSApplication.didResignActiveNotification, true),
        ]
        for (center, name, lost) in focus {
            keyboardMouseHooks.append(center.addObserver(forName: name, object: nil, queue: .main) { [weak self] note in
                let window = (note.object as? NSWindow).map(ObjectIdentifier.init)
                MainActor.assumeIsolated {
                    guard let self else { return }
                    // A window that isn't the game's losing focus says nothing about the game's.
                    let mine = window == nil || window == self.holdWindow.map(ObjectIdentifier.init)
                    self.focusChanged(lost: lost && mine)
                }
            })
        }
        // Sleep, a fast user switch, the screens going dark, quitting, and a keyboard or mouse
        // going away (a dead mouse mustn't leave R2 held) all give it back.
        let away: [(NotificationCenter, Notification.Name)] = [
            (NSWorkspace.shared.notificationCenter, NSWorkspace.willSleepNotification),
            (NSWorkspace.shared.notificationCenter, NSWorkspace.screensDidSleepNotification),
            (NSWorkspace.shared.notificationCenter, NSWorkspace.sessionDidResignActiveNotification),
            (.default, NSApplication.willTerminateNotification),
            (.default, .GCKeyboardDidDisconnect),
            (.default, .GCMouseDidDisconnect),
        ]
        for (center, name) in away {
            keyboardMouseHooks.append(center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.apply(.letGo) }
            })
        }
        // Another Space (Mission Control and trackpad swipes don't take focus, and a swipe has
        // no key to catch), but only when the game isn't on it: the game's own move into or out
        // of full screen changes Space too.
        keyboardMouseHooks.append(NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.activeSpaceDidChangeNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.holdWindow?.isOnActiveSpace != true else { return }
                self.apply(.letGo)
            }
        })
        keyboardMouseHooks.append(NotificationCenter.default.addObserver(
            forName: NSWindow.willCloseNotification, object: nil, queue: .main
        ) { [weak self] note in
            let window = (note.object as? NSWindow).map(ObjectIdentifier.init)
            MainActor.assumeIsolated {
                guard let self, window == self.holdWindow.map(ObjectIdentifier.init) else { return }
                self.apply(.letGo)
            }
        })
        let watched: NSEvent.EventTypeMask = [
            .keyDown, .keyUp, .flagsChanged, .leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp,
            .otherMouseDown, .otherMouseUp, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged, .scrollWheel,
        ]
        if let monitor = NSEvent.addLocalMonitorForEvents(matching: watched, handler: { [weak self] event in
            // Option with Command gives the pointer back even without a GameController keyboard.
            // Modifier changes always pass on, so AppKit's idea of what is held stays right.
            if event.type == .flagsChanged {
                if event.modifierFlags.contains([.option, .command]) {
                    MainActor.assumeIsolated { if self?.pointerCaptured == true { self?.apply(.letGo) } }
                }
                return event
            }
            // ⌘ shortcuts (⌘Q, ⌘W, ⌘K and the rest) still reach the menus.
            // F10 too: the quick menu's other key (`isMenuKey`), whichever monitor runs first.
            let shortcut = (event.type == .keyDown || event.type == .keyUp)
                && (event.modifierFlags.contains(.command) || Self.isMenuKey(event))
            let captured = MainActor.assumeIsolated { self?.pointerCaptured == true }
            return captured && !shortcut ? nil : event
        }) {
            keyboardMouseHooks.append(monitor)
        }
        hookDevices()
    }

    /// Hands every keyboard and mouse connected to the handlers; they act only while captured.
    private func hookDevices() {
        GCKeyboard.coalesced?.keyboardInput?.keyChangedHandler = { [weak self] keyboard, _, code, pressed in
            MainActor.assumeIsolated { self?.keyChanged(keyboard, code: code, pressed: pressed) }
        }
        for mouse in GCMouse.mice() {
            guard let input = mouse.mouseInput else { continue }
            input.mouseMovedHandler = { [weak self] _, dx, dy in
                MainActor.assumeIsolated {
                    guard let self, self.pointerCaptured else { return }
                    self.moved.x += dx
                    self.moved.y += dy
                }
            }
            let buttons: [(MouseButton, GCControllerButtonInput?)] =
                [(.left, input.leftButton), (.right, input.rightButton), (.middle, input.middleButton)]
            for (button, element) in buttons {
                element?.pressedChangedHandler = { [weak self] _, _, pressed in
                    MainActor.assumeIsolated {
                        guard let self, self.pointerCaptured else { return }
                        if pressed { self.heldMouse.insert(button) } else { self.heldMouse.remove(button) }
                        self.updateKeyboardMouse()
                    }
                }
            }
        }
    }

    private func keyChanged(_ keyboard: GCKeyboardInput, code: GCKeyCode, pressed: Bool) {
        guard pointerCaptured else { return }
        func down(_ codes: GCKeyCode...) -> Bool {
            codes.contains { keyboard.button(forKeyCode: $0)?.isPressed == true }
        }
        let command = down(.leftGUI, .rightGUI)
        if PointerHold.letsGo(code, pressed: pressed, option: down(.leftAlt, .rightAlt), command: command,
                              shift: down(.leftShift, .rightShift)) {
            return apply(.letGo)
        }
        commandDown = command
        if let key = KeyboardKey(code: code) {
            if pressed { heldKeys.insert(key) } else { heldKeys.remove(key) }
        }
        updateKeyboardMouse()
    }

    /// The mouse's movement turns into the right stick about 125 times a second; a snapshot goes
    /// out only when the stick changed.
    private func startLookTicks() {
        lookTicks?.cancel()
        lookTicks = Task { [weak self] in
            var last = ContinuousClock.now
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(8))
                guard let self, self.pointerCaptured, !Task.isCancelled else { return }
                let now = ContinuousClock.now
                let dt = Float((now - last) / .seconds(1))
                last = now
                let before = self.look.stick
                let speed = UserDefaults.standard.object(forKey: SettingKey.mouseSpeed) as? Double ?? 1
                self.look.step(dx: self.moved.x, dy: self.moved.y, dt: dt, speed: Float(speed))
                self.moved = (0, 0)
                if self.look.stick != before { self.updateKeyboardMouse() }
            }
        }
    }

    private func updateKeyboardMouse() {
        let next = Self.keyboardMouseState(
            keys: heldKeys, mouse: heldMouse, command: commandDown, look: look, map: buttonMap(for: .keyboardMouse))
        guard next != keyboardMouse else { return }
        keyboardMouse = next
        // Through the pad's snapshot, so a pad held at the same time keeps its buttons and sticks.
        if isStreaming, hasLiveStream { pushScreenButtons() }
    }
    #endif

    // MARK: Button remap

    /// What each button sends in a game, per kind of controller. Saved across launches.
    private(set) var buttonMaps: [ControllerKind: ButtonMap] =
        Dictionary(uniqueKeysWithValues: ControllerKind.allCases.map { ($0, ButtonMap.saved(for: $0)) })

    func buttonMap(for kind: ControllerKind) -> ButtonMap { buttonMaps[kind] ?? .standard }

    func remap(_ source: InputSource, to target: PSButton, on kind: ControllerKind) {
        var map = buttonMap(for: kind)
        map[source] = target
        setButtonMap(map, for: kind)
    }

    func resetButtons(on kind: ControllerKind) { setButtonMap(.standard, for: kind) }

    private func setButtonMap(_ map: ButtonMap, for kind: ControllerKind) {
        guard map != buttonMap(for: kind) else { return }
        buttonMaps[kind] = map
        map.save(for: kind)
        // Mid-game (Settings beside the stream on the Mac), a button held through the change
        // counts again only once it is let go, so it never fires under its new meaning; then
        // everything is let go on the console, so nothing stays down under the old one.
        if isStreaming {
            for pad in installed { gates[pad, default: ButtonGate()].suppressed = ~0 }
            releaseInput()
        }
    }

    // MARK: Trigger check

    /// True while the Settings check is holding the triggers.
    private(set) var isCheckingTriggers = false
    /// After a check: whether the controller reported the effect as applied. `nil` before any check.
    private(set) var triggersResponded: Bool?

    /// Lets someone feel the adaptive triggers without a game: the right trigger clicks like a
    /// gun, the left one stiffens, and the pad buzzes briefly. Lasts 5 s. Apple's forums report
    /// trigger calls silently doing nothing on some Macs, so this also reads back the mode.
    func checkTriggers() {
        guard !isStreaming, !isCheckingTriggers,
              let pad = feedbackPad?.extendedGamepad as? GCDualSenseGamepad else { return }
        isCheckingTriggers = true
        triggersResponded = nil
        Self.set(pad.rightTrigger, .weapon(start: 0.3, end: 0.6, strength: 1))
        Self.set(pad.leftTrigger, .feedback(start: 0.1, strength: 0.8))
        if enabled(SettingKey.haptics) { setRumble(low: 0.5, high: 0.5) }
        Task { [weak self] in
            // The mode doesn't update immediately after a set (GCDualSenseAdaptiveTrigger.h).
            try? await Task.sleep(for: .milliseconds(400))
            guard let self else { return }
            self.triggersResponded = pad.rightTrigger.mode != .off || pad.leftTrigger.mode != .off
            // A stream may start mid-check (PS button); from then on the game owns the feedback.
            if !self.isStreaming { self.stopRumble() }
            try? await Task.sleep(for: .seconds(4.6))
            if self.isStreaming {
                if let (left, right) = self.lastTriggers { self.apply(.triggers(left: left, right: right)) }
            } else {
                pad.leftTrigger.setModeOff()
                pad.rightTrigger.setModeOff()
            }
            self.isCheckingTriggers = false
        }
    }

    /// A 30 s buzz at full strength (the longest continuous event); `hapticIntensityControl`
    /// scales it. Remade before it runs out. A plain player, not an advanced looping one: on
    /// controller engines that one makes the haptics server drop the connection
    /// (developer.apple.com/forums/thread/773615, and seen on iPad).
    private static let rumblePattern = try? CHHapticPattern(events: [CHHapticEvent(
        eventType: .hapticContinuous,
        parameters: [CHHapticEventParameter(parameterID: .hapticIntensity, value: 1)],
        relativeTime: 0, duration: 30)], parameters: [])

    private func setRumble(low rawLow: Float, high rawHigh: Float) {
        let scale = VibrationStrength.saved.scale
        let low = rawLow * scale, high = rawHigh * scale
        guard low > 0 || high > 0 else { return stopRumble() }
        guard let pad = feedbackPad, let pattern = Self.rumblePattern else { return }
        guard ensureMotors(for: pad) else { return }
        do {
            try startMotors()
            for i in rumble.indices {
                let level = rumble.count == 1 ? max(low, high) : (i == 0 ? low : high)
                if rumble[i].player == nil || ContinuousClock.now - rumble[i].startedAt > .seconds(25) {
                    try? rumble[i].player?.stop(atTime: CHHapticTimeImmediate)
                    let player = try rumble[i].engine.makePlayer(with: pattern)
                    try player.start(atTime: CHHapticTimeImmediate)
                    rumble[i].player = player
                    rumble[i].startedAt = .now
                }
                let intensity = CHHapticDynamicParameter(parameterID: .hapticIntensityControl, value: level, relativeTime: 0)
                try rumble[i].player?.sendParameters([intensity], atTime: CHHapticTimeImmediate)
            }
            rumbleFailures = 0
        } catch {
            rumbleFailed(String(describing: error))
        }
    }

    /// The pad's engines, made once and kept, shared by `setRumble` and `click`. False while
    /// backing off after a failure or when the pad has no engine.
    private func ensureMotors(for pad: GCController) -> Bool {
        if rumbleOwner != ObjectIdentifier(pad) {
            stopRumble(release: true)
            // A new pad starts without the old one's back-off.
            rumbleFailures = 0
            rumbleRetryAt = .now
            rumbleOwner = ObjectIdentifier(pad)
        }
        guard ContinuousClock.now >= rumbleRetryAt else { return false }
        if rumble.isEmpty {
            guard let haptics = pad.haptics else { return false }
            // Two motors where the pad has them apart; else one for both handles.
            let split = haptics.supportedLocalities.isSuperset(of: [.leftHandle, .rightHandle])
            for locality in split ? [GCHapticsLocality.leftHandle, .rightHandle] : [.handles] {
                guard let engine = haptics.createEngine(withLocality: locality) else { continue }
                engine.playsHapticsOnly = true
                // Set before start. After a reset Apple says to restart the engine and remake
                // the players; the engine itself stays.
                engine.resetHandler = { [weak self] in
                    Task { @MainActor in self?.rumbleReset() }
                }
                // A stopped engine's players are dead too, so it is handled as a reset.
                engine.stoppedHandler = { [weak self] _ in
                    Task { @MainActor in self?.rumbleReset() }
                }
                rumble.append(Motor(engine: engine))
            }
            guard !rumble.isEmpty else {
                rumbleFailed("no engine for \(haptics.supportedLocalities)")
                return false
            }
        }
        return true
    }

    /// Starts the engines `ensureMotors` made, once until the next stop.
    private func startMotors() throws {
        guard !rumblePlaying else { return }
        for m in rumble { try m.engine.start() }
        rumblePlaying = true
    }

    /// A light tap in the hands when Cross uses a control in the menus: one transient on the
    /// rumble's own engines, so the pad never holds a second engine. Only on the pad that pressed
    /// (the one the rumble uses); silent in a game, after a rumble failure, and with Vibration off.
    private func click(on id: ObjectIdentifier) {
        guard enabled(SettingKey.haptics), !isStreaming, let pad = feedbackPad, ObjectIdentifier(pad) == id,
              let pattern = Self.clickPattern
        else { return }
        guard ensureMotors(for: pad) else { return }
        do {
            try startMotors()
            // One-shot players: the transient ends by itself, and Motor.player stays the rumble's.
            for m in rumble { try m.engine.makePlayer(with: pattern).start(atTime: CHHapticTimeImmediate) }
        } catch {
            rumbleFailed(String(describing: error))
        }
    }

    /// The shortest event a controller plays, "the click from toggling a switch" (WWDC20 10614).
    private static let clickPattern = try? CHHapticPattern(events: [CHHapticEvent(
        eventType: .hapticTransient,
        parameters: [
            CHHapticEventParameter(parameterID: .hapticIntensity, value: 0.6),
            CHHapticEventParameter(parameterID: .hapticSharpness, value: 0.5),
        ],
        relativeTime: 0)], parameters: [])

    /// The server restarted: the players are gone, the engines need starting again.
    private func rumbleReset() {
        for i in rumble.indices { rumble[i].player = nil }
        rumblePlaying = false
    }

    /// Drops the engines and waits before the next try: 2 s, then 30 s after three in a row.
    private func rumbleFailed(_ reason: String) {
        // The same pad keeps its back-off: only a different pad starts afresh.
        let owner = rumbleOwner
        stopRumble(release: true)
        rumbleOwner = owner
        rumbleFailures += 1
        let wait: Duration = rumbleFailures >= 3 ? .seconds(30) : .seconds(2)
        rumbleRetryAt = .now + wait
        streamLog.error("rumble failed (\(self.rumbleFailures, privacy: .public)): \(reason, privacy: .public); next try in \(wait, privacy: .public)")
    }

    /// Stops the buzz; the engines stay for the next rumble unless `release` is set.
    private func stopRumble(release: Bool = false) {
        for i in rumble.indices {
            try? rumble[i].player?.stop(atTime: CHHapticTimeImmediate)
            rumble[i].player = nil
        }
        if release {
            for m in rumble { m.engine.stop() }
            rumble.removeAll()
            rumbleOwner = nil
            rumblePlaying = false
        }
    }

    #if os(macOS)
    /// iPadOS has no link into its Bluetooth settings, so this is Mac only.
    static func openBluetoothSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.BluetoothSettings") {
            NSWorkspace.shared.open(url)
        }
    }
    #endif
}
