#if os(iOS)
import SwiftUI
import UIKit

/// Which symbols the on-screen buttons wear.
enum TouchGlyphs: String, CaseIterable, Identifiable {
    case playStation, xbox
    var id: Self { self }
    var title: String {
        switch self {
        case .playStation: "PlayStation"
        case .xbox: "Xbox"
        }
    }

    /// The SF Symbol a control wears; nil for the ones that wear their name instead.
    func symbol(_ control: TouchControl) -> String? {
        switch (control, self) {
        case (.cross, .playStation): "xmark"
        case (.circle, .playStation): "circle"
        case (.square, .playStation): "square"
        case (.triangle, .playStation): "triangle"
        case (.options, _): "line.3.horizontal"
        case (.create, .playStation): "camera.viewfinder"   // as in the quick menu
        case (.create, .xbox): "rectangle.on.rectangle"
        case (.ps, .playStation): "playstation.logo"
        case (.ps, .xbox): "xbox.logo"
        default: nil
        }
    }

    /// What VoiceOver says, and what a control without a symbol prints on itself.
    func name(_ control: TouchControl) -> String {
        let xbox = self == .xbox
        return switch control {
        case .cross: xbox ? "A" : "Cross"
        case .circle: xbox ? "B" : "Circle"
        case .square: xbox ? "X" : "Square"
        case .triangle: xbox ? "Y" : "Triangle"
        case .l1: xbox ? "LB" : "L1"
        case .r1: xbox ? "RB" : "R1"
        case .l2: xbox ? "LT" : "L2"
        case .r2: xbox ? "RT" : "R2"
        case .options: xbox ? "Menu" : "Options"
        case .create: xbox ? "View" : "Create"
        case .ps: xbox ? "Xbox button" : "PS button"
        case .touchpad: "Touchpad"
        case .dpad: "Directional buttons"
        }
    }

    /// Shown on a stick's knob while it is clicked in.
    func stickClick(right: Bool) -> String {
        switch self {
        case .playStation: right ? "R3" : "L3"
        case .xbox: right ? "RS" : "LS"
        }
    }
}

/// On-screen controls over the game while no controller is connected.
///
/// One UIKit view takes every finger, so sticks and buttons work together and a finger the
/// system takes away always lets go; SwiftUI only draws. The controls stay out of the upper
/// middle of the screen, where a tap still brings up the stream bar.
struct TouchControls: View {
    let active: Bool
    /// Leaves the game for the console list, as the stream bar's End does.
    let end: () -> Void
    @AppStorage(SettingKey.touchGlyphs) private var glyphs = TouchGlyphs.playStation
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var pad = TouchPadModel()

    var body: some View {
        GeometryReader { geo in
            let layout = TouchLayout(size: geo.size, insets: geo.safeAreaInsets)
            ZStack(alignment: .topLeading) {
                if active {
                    TouchDrawing(pad: pad, layout: layout, glyphs: glyphs, reduceMotion: reduceMotion)
                        .allowsHitTesting(false)
                        .transition(.opacity)
                    TouchSurface(pad: pad)
                    EndButton(layout: layout, idle: pad.idle, action: end)
                        .transition(.opacity)
                }
            }
            .onChange(of: layout, initial: true) { _, layout in pad.layout = layout }
        }
        .ignoresSafeArea()
        // A thumb at the bottom edge drives a stick before it asks for the Home Screen.
        .defersSystemGestures(on: active ? .all : [])
        .animation(.smooth(duration: 0.25), value: active)
        .onChange(of: active, initial: true) { _, on in
            pad.enabled = on
            if !on { pad.releaseAll() }
        }
        .onDisappear { pad.releaseAll() }
    }
}

// MARK: Layout

enum TouchControl: Hashable {
    case cross, circle, square, triangle, l1, r1, l2, r2, create, options, ps, touchpad, dpad
}

/// Where everything sits, in the view's points. Controls hang off the two lower corners,
/// where the thumbs rest when holding an iPad, in the order a hand reaches them: the stick
/// under the thumb, the face buttons or the D-pad above it, the shoulders above those.
struct TouchLayout: Equatable {
    var size: CGSize = .zero
    var frames: [TouchControl: CGRect] = [:]
    var leftHome: CGPoint = .zero
    var rightHome: CGPoint = .zero
    /// End sits alone in the top-left corner, far from where the thumbs rest.
    var endCenter: CGPoint = .zero
    /// The frames grown by the touch slop, smallest first: the first hit is the control.
    private var hits: [(control: TouchControl, rect: CGRect)] = []

    /// Scales the layout with the screen; one for an iPad held at its usual size, smaller in a
    /// short window (Stage Manager) so the triggers stay on screen.
    var k: CGFloat {
        min(min(1.15, max(0.85, min(size.width, size.height) / 820)), size.height / 640)
    }
    /// A stick's travel from its centre to full tilt, and the base drawn around it.
    var travel: CGFloat { 46 * k }
    var baseRadius: CGFloat { 62 * k }
    /// A stick starts wherever the thumb lands in the lower outer part of its side.
    var leftZone: CGRect { CGRect(x: 0, y: size.height * 0.38, width: size.width * 0.40, height: size.height * 0.62) }
    var rightZone: CGRect { CGRect(x: size.width * 0.60, y: size.height * 0.38, width: size.width * 0.40, height: size.height * 0.62) }

    init() {}

    init(size: CGSize, insets: EdgeInsets) {
        self.size = size
        let k = k
        let left = insets.leading + 4
        let right = size.width - insets.trailing - 4
        let bottom = size.height - max(insets.bottom, 12)

        leftHome = CGPoint(x: left + 170 * k, y: bottom - 150 * k)
        endCenter = CGPoint(x: left + 30 * k, y: max(insets.top, 12) + 26 * k)
        rightHome = CGPoint(x: right - 270 * k, y: bottom - 140 * k)

        func put(_ c: TouchControl, _ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat? = nil) {
            let h = h ?? w
            frames[c] = CGRect(x: x - w / 2, y: y - h / 2, width: w, height: h)
        }
        // D-pad above the left stick; face buttons above and outside the right stick.
        put(.dpad, left + 130 * k, bottom - 345 * k, 156 * k)
        let faceSize = 68 * k
        let face = CGPoint(x: right - 140 * k, y: bottom - 300 * k)
        let reach = 64 * k
        put(.triangle, face.x, face.y - reach, faceSize)
        put(.circle, face.x + reach, face.y, faceSize)
        put(.cross, face.x, face.y + reach, faceSize)
        put(.square, face.x - reach, face.y, faceSize)
        // Shoulders on top of each side, the trigger above the bumper as on the pad itself.
        let shoulderW = 96 * k, shoulderH = 48 * k
        put(.l1, left + 130 * k, bottom - 488 * k, shoulderW, shoulderH)
        put(.l2, left + 130 * k, bottom - 548 * k, shoulderW, shoulderH)
        put(.r1, face.x, bottom - 488 * k, shoulderW, shoulderH)
        put(.r2, face.x, bottom - 548 * k, shoulderW, shoulderH)
        // The middle of the pad, low and centred: Create, the touchpad, Options, and PS above.
        let mid = size.width / 2
        let row = bottom - 40 * k
        let spread = max(120 * k, min(150 * k, size.width * 0.17))
        put(.touchpad, mid, row, 176 * k, 50 * k)
        put(.create, mid - spread, row, 48 * k)
        put(.options, mid + spread, row, 48 * k)
        put(.ps, mid, row - 66 * k, 44 * k)

        // Smallest first, so a button beside a big one still gets its own touches.
        hits = frames.map { ($0.key, $0.value.insetBy(dx: -Self.slop, dy: -Self.slop)) }
            .sorted { $0.rect.width * $0.rect.height < $1.rect.width * $1.rect.height }
    }

    /// Touches land a little outside the drawn shape too.
    static let slop: CGFloat = 8

    func control(at p: CGPoint) -> TouchControl? {
        hits.first { $0.rect.contains(p) }?.control
    }

    static let faceButtons: [TouchControl] = [.cross, .circle, .square, .triangle]

    static func == (a: Self, b: Self) -> Bool {
        a.size == b.size && a.frames == b.frames && a.leftHome == b.leftHome && a.rightHome == b.rightHome
            && a.endCenter == b.endCenter
    }
}

// MARK: Input

/// What every finger holds, turned into one controller state for the console.
@Observable @MainActor
final class TouchPadModel {
    @ObservationIgnored var layout = TouchLayout()
    /// Off while the controls fade out: a finger landing then must not press anything.
    @ObservationIgnored var enabled = false {
        didSet { if enabled { updateIdle(holding: false) } }
    }

    struct Stick: Equatable {
        var base: CGPoint
        var knob: CGVector
        var click = false
    }

    private enum Grip {
        case button(TouchControl)
        case dpad(UInt32)
        case stick(right: Bool)
        case touchpad(CGPoint, slot: UInt8)
    }

    @ObservationIgnored private var grips: [ObjectIdentifier: Grip] = [:]
    private(set) var pressed: Set<TouchControl> = []
    private(set) var dpad: UInt32 = 0
    /// The fingers on the touchpad as the console reads them (0...1 across the pill), by slot.
    private(set) var touchpadFingers: [EngineTouch] = []
    private(set) var left: Stick?
    private(set) var right: Stick?
    /// Nobody has touched the controls for a while: they fade back. Never while anything is held.
    private(set) var idle = false

    /// For L3/R3: a short tap on a stick, then a touch that stays down.
    @ObservationIgnored private var lastStickTap: [Bool: (at: CGPoint, time: TimeInterval)] = [:]
    @ObservationIgnored private var stickDown: [Bool: (time: TimeInterval, furthest: CGFloat)] = [:]
    @ObservationIgnored private var lastSent = TouchPadModel.released
    @ObservationIgnored private var idleTimer: Task<Void, Never>?

    private static let released = EngineController(
        buttons: 0, leftX: 0, leftY: 0, rightX: 0, rightY: 0, l2: 0, r2: 0, gyro: [], accel: [], touches: [])

    func claims(_ p: CGPoint) -> Bool {
        layout.control(at: p) != nil || layout.leftZone.contains(p) || layout.rightZone.contains(p)
    }

    func began(_ touch: UITouch, at p: CGPoint) {
        guard enabled else { return }
        let id = ObjectIdentifier(touch)
        switch layout.control(at: p) {
        case .dpad?:
            grips[id] = .dpad(dpadMask(at: p))
        case .touchpad?:
            // A finger keeps its slot for as long as it is down, so two fingers never swap.
            let taken = grips.values.compactMap { if case let .touchpad(_, slot) = $0 { slot } else { nil } }
            guard let slot = (0...1).map(UInt8.init).first(where: { !taken.contains($0) }) else { return }
            grips[id] = .touchpad(p, slot: slot)
        case let control?:
            grips[id] = .button(control)
        case nil:
            let isRight = layout.rightZone.contains(p)
            // One thumb per stick: a second finger on a side already steering is ignored.
            guard (isRight ? right : left) == nil else { return }
            let now = touch.timestamp
            var stick = Stick(base: clampBase(p), knob: .zero)
            if let tap = lastStickTap[isRight], now - tap.time < 0.25, hypot(p.x - tap.at.x, p.y - tap.at.y) < 52 * layout.k {
                stick.click = true
            }
            lastStickTap[isRight] = nil
            stickDown[isRight] = (now, 0)
            grips[id] = .stick(right: isRight)
            if isRight { right = stick } else { left = stick }
            move(stick: isRight, to: p)
        }
    }

    func moved(_ touch: UITouch, to p: CGPoint) {
        let id = ObjectIdentifier(touch)
        guard let grip = grips[id] else { return }
        switch grip {
        case .dpad:
            grips[id] = .dpad(dpadMask(at: p))
        case let .touchpad(_, slot):
            grips[id] = .touchpad(p, slot: slot)
        case let .button(control) where TouchLayout.faceButtons.contains(control):
            // A thumb can roll from one face button to the next, as on a pad.
            if let over = layout.control(at: p), TouchLayout.faceButtons.contains(over), over != control {
                grips[id] = .button(over)
            }
        case .button:
            break
        case let .stick(isRight):
            move(stick: isRight, to: p)
        }
    }

    func ended(_ touch: UITouch, cancelled: Bool) {
        let id = ObjectIdentifier(touch)
        guard let grip = grips.removeValue(forKey: id) else { return }
        if case let .stick(isRight) = grip {
            let stick = isRight ? right : left
            if !cancelled, let stick, let down = stickDown[isRight], !stick.click,
               touch.timestamp - down.time < 0.2, down.furthest < layout.travel / 2 {
                lastStickTap[isRight] = (stick.base, touch.timestamp)
            }
            stickDown[isRight] = nil
            if isRight { right = nil } else { left = nil }
        }
    }

    func releaseAll() {
        grips = [:]
        lastStickTap = [:]
        left = nil
        right = nil
        stickDown = [:]
        publish()
    }

    /// The whole base stays on screen.
    private func clampBase(_ p: CGPoint) -> CGPoint {
        let r = layout.baseRadius
        return CGPoint(x: min(max(p.x, r), layout.size.width - r), y: min(max(p.y, r), layout.size.height - r))
    }

    /// The knob is the thumb, one to one. Past full tilt the base follows behind it, so turning
    /// back answers at once.
    private func move(stick isRight: Bool, to p: CGPoint) {
        guard var stick = isRight ? right : left else { return }
        var d = CGVector(dx: p.x - stick.base.x, dy: p.y - stick.base.y)
        let length = hypot(d.dx, d.dy)
        let travel = layout.travel
        if length > travel {
            let pull = 1 - travel / length
            stick.base = clampBase(CGPoint(x: stick.base.x + d.dx * pull, y: stick.base.y + d.dy * pull))
            d = CGVector(dx: p.x - stick.base.x, dy: p.y - stick.base.y)
            let now = hypot(d.dx, d.dy)
            if now > travel { d = CGVector(dx: d.dx * travel / now, dy: d.dy * travel / now) }
        }
        stick.knob = d
        if var down = stickDown[isRight] {
            down.furthest = max(down.furthest, length)
            stickDown[isRight] = down
        }
        if isRight { right = stick } else { left = stick }
    }

    /// Eight ways: a thumb between two arms presses both, as a rocker does.
    private func dpadMask(at p: CGPoint) -> UInt32 {
        guard let frame = layout.frames[.dpad] else { return 0 }
        let dx = p.x - frame.midX, dy = p.y - frame.midY
        guard hypot(dx, dy) > frame.width * 0.1 else { return 0 }
        let angle = atan2(-dy, dx) * 180 / .pi   // 0 is right, 90 is up
        func near(_ target: CGFloat) -> Bool {
            var a = abs(angle - target).truncatingRemainder(dividingBy: 360)
            if a > 180 { a = 360 - a }
            return a < 67.5
        }
        var mask: UInt32 = 0
        if near(0) { mask |= Controllers.rightBit }
        if near(90) { mask |= Controllers.upBit }
        if near(180) { mask |= Controllers.leftBit }
        if near(-90) { mask |= Controllers.downBit }
        return mask
    }

    /// Redraws and sends the whole state. The surface calls it once per touch event, after every
    /// finger in it has moved; an unchanged state isn't sent again.
    func publish() {
        var buttons: UInt32 = 0
        var held: Set<TouchControl> = []
        var dpad: UInt32 = 0
        var l2: UInt8 = 0, r2: UInt8 = 0
        var touches: [EngineTouch] = []
        for grip in grips.values {
            switch grip {
            case let .button(control):
                held.insert(control)
                switch control {
                case .l2: l2 = 255
                case .r2: r2 = 255
                default: buttons |= Self.bit(control)
                }
            case let .dpad(mask):
                dpad |= mask
            case let .touchpad(p, slot):
                held.insert(.touchpad)
                buttons |= Controllers.touchpadBit
                if let frame = layout.frames[.touchpad] {
                    touches.append(EngineTouch(
                        slot: slot,
                        x: Float(min(1, max(0, (p.x - frame.minX) / frame.width))),
                        y: Float(min(1, max(0, (p.y - frame.minY) / frame.height)))))
                }
            case .stick:
                break
            }
        }
        buttons |= dpad
        if left?.click == true { buttons |= Controllers.l3Bit }
        if right?.click == true { buttons |= Controllers.r3Bit }
        if pressed != held { pressed = held }
        if self.dpad != dpad { self.dpad = dpad }
        touches.sort { $0.slot < $1.slot }
        if touchpadFingers != touches { touchpadFingers = touches }

        var (lx, ly) = axes(left), (rx, ry) = axes(right)
        // A small radial dead zone, the rest stretched so full tilt is still full.
        Controllers.applyDeadzone(0.05, &lx, &ly)
        Controllers.applyDeadzone(0.05, &rx, &ry)
        let state = EngineController(buttons: buttons, leftX: lx, leftY: ly, rightX: rx, rightY: ry,
                                     l2: l2, r2: r2, gyro: [], accel: [], touches: touches)
        updateIdle(holding: !grips.isEmpty)
        guard state != lastSent else { return }
        lastSent = state
        InputRoute.send(state)
    }

    private func axes(_ stick: Stick?) -> (Int16, Int16) {
        guard let stick else { return (0, 0) }
        func axis(_ v: CGFloat) -> Int16 { Int16((min(1, max(-1, v / layout.travel)) * 32767).rounded()) }
        return (axis(stick.knob.dx), axis(-stick.knob.dy))   // +y is up
    }

    /// Wakes at once on a touch; fades back 6 s after the last finger lifts. One timer per
    /// release, not one per move.
    private func updateIdle(holding: Bool) {
        if holding {
            idleTimer?.cancel()
            idleTimer = nil
            if idle { idle = false }
        } else if idleTimer == nil, !idle {
            idleTimer = Task { [weak self] in
                try? await Task.sleep(for: .seconds(6))
                guard !Task.isCancelled, let self else { return }
                self.idleTimer = nil
                self.idle = true
            }
        }
    }

    private static func bit(_ control: TouchControl) -> UInt32 {
        switch control {
        case .cross: Controllers.crossBit
        case .circle: Controllers.circleBit
        case .square: Controllers.squareBit
        case .triangle: Controllers.triangleBit
        case .l1: Controllers.l1Bit
        case .r1: Controllers.r1Bit
        case .create: Controllers.createBit
        case .options: Controllers.optionsBit
        case .ps: Controllers.psBit
        case .touchpad: Controllers.touchpadBit
        default: 0   // L2 and R2 are analog; the D-pad has its own mask
        }
    }
}

/// Takes the fingers. Anywhere it doesn't claim (the upper middle) falls through to the game's
/// own tap, which brings up the stream bar.
private struct TouchSurface: UIViewRepresentable {
    let pad: TouchPadModel

    func makeUIView(context: Context) -> SurfaceView {
        let view = SurfaceView()
        view.pad = pad
        view.isMultipleTouchEnabled = true
        view.backgroundColor = .clear
        return view
    }

    func updateUIView(_ view: SurfaceView, context: Context) { view.pad = pad }

    final class SurfaceView: UIView {
        var pad: TouchPadModel?

        override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
            pad?.claims(point) ?? false
        }

        /// A press on a control is the game's alone: it doesn't also bring up the stream bar. A tap
        /// elsewhere (the bar's own buttons) still goes through while a thumb holds a stick.
        override func gestureRecognizerShouldBegin(_ recognizer: UIGestureRecognizer) -> Bool {
            recognizer.view === self || !(pad?.claims(recognizer.location(in: self)) ?? false)
        }

        override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
            guard let pad else { return }
            for t in touches { pad.began(t, at: t.location(in: self)) }
            pad.publish()
        }

        override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
            guard let pad else { return }
            for t in touches { pad.moved(t, to: t.location(in: self)) }
            pad.publish()
        }

        override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
            guard let pad else { return }
            for t in touches { pad.ended(t, cancelled: false) }
            pad.publish()
        }

        override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
            guard let pad else { return }
            for t in touches { pad.ended(t, cancelled: true) }
            pad.publish()
        }
    }
}

// MARK: Drawing

/// Clear glass with a little smoke in it, so white symbols read over a bright sky as well as a
/// night scene.
private let smokedGlass = Glass.clear.tint(.black.opacity(0.34))
/// A pressed control fills with light, which shows around the thumb that covers it.
private let litGlass = Glass.clear.tint(.white.opacity(0.85))
private let ink = Color.white.opacity(0.94)
private let inkPressed = Color.black.opacity(0.85)

private extension View {
    /// A tight dark edge under white symbols, for a bright frame behind the glass.
    func legible(_ on: Bool) -> some View {
        shadow(color: .black.opacity(on ? 0.35 : 0), radius: 1, y: 0.5)
    }
}

/// Draws the controls; takes no touches (`TouchSurface` does). Internal for `TouchDemo`.
struct TouchDrawing: View {
    let pad: TouchPadModel
    let layout: TouchLayout
    let glyphs: TouchGlyphs
    let reduceMotion: Bool

    private static let order: [TouchControl] = [.l2, .l1, .r2, .r1, .triangle, .circle, .cross, .square,
                                                .create, .touchpad, .options, .ps]

    var body: some View {
        ZStack(alignment: .topLeading) {
            // Outside the container: knob and base stay two pieces of glass, not one blob.
            StickView(pad: pad, right: false, layout: layout, label: glyphs.stickClick(right: false))
            StickView(pad: pad, right: true, layout: layout, label: glyphs.stickClick(right: true))
            GlassEffectContainer(spacing: 8 * layout.k) {
                ZStack(alignment: .topLeading) {
                    ForEach(Self.order, id: \.self) { control in
                        if let frame = layout.frames[control] {
                            ButtonView(pad: pad, control: control, glyphs: glyphs, pressed: pad.pressed.contains(control),
                                       frame: frame, k: layout.k, reduceMotion: reduceMotion)
                        }
                    }
                    if let frame = layout.frames[.dpad] {
                        DPadView(mask: pad.dpad, frame: frame, k: layout.k, name: glyphs.name(.dpad))
                    }
                }
                .frame(width: layout.size.width, height: layout.size.height, alignment: .topLeading)
            }
        }
        // Fades back when nobody has touched it for a while; never disappears.
        .opacity(pad.idle ? 0.55 : 1)
        .animation(.easeInOut(duration: pad.idle ? 1.2 : 0.15), value: pad.idle)
    }
}

/// Ends the stream. A plain SwiftUI button over the touch surface, which never claims this
/// corner; it dims with the controls.
struct EndButton: View {
    let layout: TouchLayout
    let idle: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: "xmark")
                .font(.system(size: 16 * layout.k, weight: .semibold))
                .foregroundStyle(ink)
                .legible(true)
                .frame(width: 44 * layout.k, height: 44 * layout.k)
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .glassEffect(smokedGlass.interactive(), in: Circle())
        .accessibilityLabel("End")
        .accessibilityHint("Stops playing and goes back to your consoles")
        .opacity(idle ? 0.55 : 1)
        .animation(.easeInOut(duration: idle ? 1.2 : 0.15), value: idle)
        .position(layout.endCenter)
    }
}

private struct ButtonView: View {
    let pad: TouchPadModel
    let control: TouchControl
    let glyphs: TouchGlyphs
    let pressed: Bool
    let frame: CGRect
    let k: CGFloat
    let reduceMotion: Bool

    private var size: CGSize {
        let s: CGFloat = pressed && !reduceMotion ? 0.93 : 1
        return CGSize(width: frame.width * s, height: frame.height * s)
    }

    var body: some View {
        let shape = frame.width == frame.height ? AnyShape(Circle()) : AnyShape(Capsule())
        glyph
            .font(.system(size: (frame.height >= 60 * k ? 26 : 17) * k, weight: .semibold))
            .foregroundStyle(pressed ? inkPressed : ink)
            .legible(!pressed)
            // Pressed, the frame shrinks rather than taking a scaleEffect: the glass container
            // draws the glass itself, so a scale left it off-centre from the symbol on it.
            .frame(width: size.width, height: size.height)
            .glassEffect(pressed ? litGlass : smokedGlass, in: shape)
            .animation(.spring(duration: pressed ? 0.1 : 0.16, bounce: 0), value: pressed)
            .position(x: frame.midX, y: frame.midY)
            .accessibilityLabel(glyphs.name(control))
    }

    @ViewBuilder private var glyph: some View {
        if let symbol = glyphs.symbol(control) {
            Image(systemName: symbol)
        } else if control == .touchpad {
            // The glass pill is the touchpad: its only marks are the fingers on it.
            TouchpadFingers(pad: pad, size: size, k: k)
        } else {
            Text(glyphs.name(control))
        }
    }
}

private struct PlusShape: Shape {
    func path(in rect: CGRect) -> Path {
        let arm = rect.width * 0.36
        let r = arm * 0.3
        let upright = Path(roundedRect: CGRect(x: rect.midX - arm / 2, y: rect.minY, width: arm, height: rect.height), cornerRadius: r)
        let level = Path(roundedRect: CGRect(x: rect.minX, y: rect.midY - arm / 2, width: rect.width, height: arm), cornerRadius: r)
        return upright.union(level)
    }
}

private struct LitArms: Shape {
    let mask: UInt32
    let arm: CGFloat

    func path(in rect: CGRect) -> Path {
        var lit = Path()
        let half = arm / 2
        let arms: [(UInt32, CGRect)] = [
            (Controllers.upBit, CGRect(x: rect.midX - half, y: rect.minY, width: arm, height: rect.height / 2 + half)),
            (Controllers.downBit, CGRect(x: rect.midX - half, y: rect.midY - half, width: arm, height: rect.height / 2 + half)),
            (Controllers.leftBit, CGRect(x: rect.minX, y: rect.midY - half, width: rect.width / 2 + half, height: arm)),
            (Controllers.rightBit, CGRect(x: rect.midX - half, y: rect.midY - half, width: rect.width / 2 + half, height: arm)),
        ]
        for (bit, r) in arms where mask & bit != 0 { lit = lit.union(Path(r)) }
        return lit
    }
}

private struct DPadView: View {
    let mask: UInt32
    let frame: CGRect
    let k: CGFloat
    let name: String

    var body: some View {
        let arm = frame.width * 0.36
        ZStack {
            // Light fills each pressed arm from the hub out, as one shape so a diagonal has no seam.
            LitArms(mask: mask, arm: arm).fill(.white.opacity(0.85))
            ForEach(Self.arms, id: \.bit) { a in
                let lit = mask & a.bit != 0
                Image(systemName: a.symbol)
                    .font(.system(size: 16 * k, weight: .bold))
                    .foregroundStyle(lit ? inkPressed : ink)
                    .legible(!lit)
                    .offset(x: a.dx * (frame.width / 2 - 22 * k), y: a.dy * (frame.height / 2 - 22 * k))
            }
        }
        .frame(width: frame.width, height: frame.height)
        .clipShape(PlusShape())
        .glassEffect(smokedGlass, in: PlusShape())
        .animation(.spring(duration: 0.12, bounce: 0), value: mask)
        .position(x: frame.midX, y: frame.midY)
        .accessibilityLabel(name)
    }

    private struct Arm {
        let bit: UInt32
        let dx: CGFloat
        let dy: CGFloat
        let symbol: String
    }

    private static let arms = [
        Arm(bit: Controllers.upBit, dx: 0, dy: -1, symbol: "chevron.up"),
        Arm(bit: Controllers.rightBit, dx: 1, dy: 0, symbol: "chevron.right"),
        Arm(bit: Controllers.downBit, dx: 0, dy: 1, symbol: "chevron.down"),
        Arm(bit: Controllers.leftBit, dx: -1, dy: 0, symbol: "chevron.left"),
    ]
}

/// A dark mark under each finger on the lit touchpad pill, so a thumb covering it still shows
/// where the console reads the finger. Reads only the fingers, so a sliding finger redraws only this.
private struct TouchpadFingers: View {
    let pad: TouchPadModel
    let size: CGSize
    let k: CGFloat

    var body: some View {
        let r = 8 * k
        ZStack(alignment: .topLeading) {
            ForEach(pad.touchpadFingers, id: \.slot) { t in
                Circle()
                    .fill(inkPressed)
                    .frame(width: r * 2, height: r * 2)
                    .position(inside(CGPoint(x: CGFloat(t.x) * size.width, y: CGFloat(t.y) * size.height),
                                     keeping: r + 3 * k))
            }
        }
        .frame(width: size.width, height: size.height, alignment: .topLeading)
        .accessibilityHidden(true)
    }

    /// `p` moved just enough that a mark `r` from it stays whole inside the capsule, rounded ends too.
    private func inside(_ p: CGPoint, keeping r: CGFloat) -> CGPoint {
        let cap = size.height / 2
        let spine = CGPoint(x: min(max(p.x, cap), size.width - cap), y: cap)
        let dx = p.x - spine.x, dy = p.y - spine.y
        let reach = cap - r, d = hypot(dx, dy)
        guard d > reach else { return p }
        return CGPoint(x: spine.x + dx / d * reach, y: spine.y + dy / d * reach)
    }
}

/// At rest, a faint ring shows where the thumb usually lands. Under the thumb, a glass base and
/// a lit knob that is the thumb itself. Reads its own stick, so a moving thumb redraws only this.
private struct StickView: View {
    let pad: TouchPadModel
    let right: Bool
    let layout: TouchLayout
    let label: String

    var body: some View {
        let r = layout.baseRadius
        let knob = r * 0.5
        let stick = right ? pad.right : pad.left
        let home = right ? layout.rightHome : layout.leftHome
        ZStack(alignment: .topLeading) {
            if let stick {
                Color.clear
                    .frame(width: r * 2, height: r * 2)
                    .glassEffect(smokedGlass, in: Circle())
                    .position(stick.base)
                Text(stick.click ? label : "")
                    .font(.system(size: 15 * layout.k, weight: .semibold))
                    .foregroundStyle(inkPressed)
                    .frame(width: knob * 2, height: knob * 2)
                    .glassEffect(.clear.tint(.white.opacity(stick.click ? 0.9 : 0.5)), in: Circle())
                    .position(x: stick.base.x + stick.knob.dx, y: stick.base.y + stick.knob.dy)
            } else {
                // A dark ring under the light one, so the resting place shows over a bright sky too.
                Circle()
                    .strokeBorder(.black.opacity(0.22), lineWidth: 3 * layout.k)
                    .overlay(Circle().strokeBorder(.white.opacity(0.4), lineWidth: 1.5 * layout.k))
                    .frame(width: r * 2, height: r * 2)
                    .position(home)
                Circle()
                    .fill(.white.opacity(0.18))
                    .frame(width: knob * 2, height: knob * 2)
                    .position(home)
            }
        }
        .frame(width: layout.size.width, height: layout.size.height, alignment: .topLeading)
        .accessibilityHidden(true)
    }
}

#if DEBUG
extension TouchPadModel {
    /// For `TouchDemo`: Cross, R2 and the touchpad (left half) held, the D-pad up and right, the
    /// left stick pushed up-left.
    func demo() {
        pressed = [.cross, .r2, .touchpad]
        touchpadFingers = [EngineTouch(slot: 0, x: 0.3, y: 0.5)]
        dpad = Controllers.upBit | Controllers.rightBit
        left = Stick(base: CGPoint(x: layout.leftHome.x + 10, y: layout.leftHome.y - 6),
                     knob: CGVector(dx: -28 * layout.k, dy: -34 * layout.k))
    }
}

#endif
#endif
