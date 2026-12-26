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
    /// The panel under the game when the device is held upright, and the window's safe area it
    /// was read with (the reader below ignores the safe area). Nil when the controls sit over
    /// the game, which lays out from the reader's own insets.
    var handheld: HandheldReading.Placed? = nil
    /// Leaves the game for the console list, as the stream bar's End does.
    let end: () -> Void
    @AppStorage(SettingKey.touchGlyphs) private var glyphs = TouchGlyphs.playStation
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var pad = TouchPadModel()

    var body: some View {
        GeometryReader { geo in
            let layout = if let handheld {
                TouchLayout(handheld.frame, insets: handheld.insets)
            } else {
                TouchLayout(size: geo.size, insets: geo.safeAreaInsets)
            }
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

/// Where everything sits, in the view's points. Over the game (landscape), controls hang off the
/// two lower corners, where the thumbs rest when holding an iPad, in the order a hand reaches
/// them: the stick under the thumb, the face buttons or the D-pad above it, the shoulders above
/// those. On a panel of their own under the game (`init(panel:)`), they sit as on the pad itself.
struct TouchLayout: Equatable {
    var size: CGSize = .zero
    /// Where a stick's base may go: the whole view, or the panel under the game.
    var bounds = CGRect.zero
    /// On the panel under the game: drawn as the keys of a handheld, not glass over the picture.
    var handheld = false
    var frames: [TouchControl: CGRect] = [:]
    var leftHome: CGPoint = .zero
    var rightHome: CGPoint = .zero
    /// End sits alone in the top-left corner, far from where the thumbs rest. Nil on the panel,
    /// where a tap on the game brings up the stream bar and its End.
    var endCenter: CGPoint?
    /// Scales the layout with the screen: one for an iPad held at its usual size.
    var k: CGFloat = 1
    /// A stick starts wherever the thumb lands in its side's zone, away from the buttons.
    var leftZone = CGRect.zero
    var rightZone = CGRect.zero
    /// The frames grown by the touch slop, smallest first: the first hit is the control.
    private var hits: [(control: TouchControl, rect: CGRect)] = []

    /// A stick's travel from its centre to full tilt, and the base drawn around it.
    var travel: CGFloat = 46
    var baseRadius: CGFloat = 62
    /// On the panel: points to a millimetre of the handheld, and the centre of the face buttons.
    var mm: CGFloat = 0
    /// The face buttons as one target: their centre, each button's distance from it, and the
    /// circle a touch anywhere in picks the nearest of them.
    var faceCenter = CGPoint.zero
    private var faceReach: CGFloat = 0
    private var faceRadius: CGFloat = 0

    init() {}

    /// Over the game, filling the view.
    init(size: CGSize, insets: EdgeInsets) {
        self.size = size
        bounds = CGRect(origin: .zero, size: size)
        // Smaller in a short window (Stage Manager) so the triggers stay on screen.
        let k = min(min(1.15, max(0.85, min(size.width, size.height) / 820)), size.height / 640)
        self.k = k
        travel = 46 * k
        baseRadius = 62 * k
        leftZone = CGRect(x: 0, y: size.height * 0.38, width: size.width * 0.40, height: size.height * 0.62)
        rightZone = CGRect(x: size.width * 0.60, y: size.height * 0.38, width: size.width * 0.40, height: size.height * 0.62)
        let left = insets.leading + 4
        let right = size.width - insets.trailing - 4
        let bottom = size.height - max(insets.bottom, 12)

        leftHome = CGPoint(x: left + 170 * k, y: bottom - 150 * k)
        endCenter = CGPoint(x: left + 30 * k, y: max(insets.top, 12) + 26 * k)
        rightHome = CGPoint(x: right - 270 * k, y: bottom - 140 * k)

        // D-pad above the left stick; face buttons above and outside the right stick.
        put(.dpad, left + 130 * k, bottom - 345 * k, 156 * k)
        let faceX = right - 140 * k
        putFace(around: CGPoint(x: faceX, y: bottom - 300 * k), size: 68 * k, reach: 64 * k)
        // Shoulders on top of each side, the trigger above the bumper as on the pad itself.
        let shoulderW = 96 * k, shoulderH = 48 * k
        put(.l1, left + 130 * k, bottom - 488 * k, shoulderW, shoulderH)
        put(.l2, left + 130 * k, bottom - 548 * k, shoulderW, shoulderH)
        put(.r1, faceX, bottom - 488 * k, shoulderW, shoulderH)
        put(.r2, faceX, bottom - 548 * k, shoulderW, shoulderH)
        // The middle of the pad, low and centred: Create, the touchpad, Options, and PS above.
        let mid = size.width / 2
        let row = bottom - 40 * k
        let spread = max(120 * k, min(150 * k, size.width * 0.17))
        put(.touchpad, mid, row, 176 * k, 50 * k)
        put(.create, mid - spread, row, 48 * k)
        put(.options, mid + spread, row, 48 * k)
        put(.ps, mid, row - 66 * k, 44 * k)
        sortHits()
    }

    /// The panel under `frame`'s picture.
    init(_ frame: HandheldFrame, insets: EdgeInsets) {
        self.init(panel: frame.panelRect, in: frame.size, insets: insets)
    }

    /// On `panel`, the part of a `size` view under the game (an iPad or an unfolded iPhone Duo
    /// held upright), laid out as a portable console: shoulders in the top corners, the touchpad
    /// between them with Create and Options beside it and PS under it, the D-pad's dish and the
    /// face buttons below, and a stick below and inside each. Sizes are the console's own in
    /// millimetres (measured off a straight-on photo, its 95 mm screen as the ruler;
    /// `scripts/render-handheld.py` renders the keys at the same sizes), shown at 1.6 times life
    /// size so the smallest key still clears a thumb (about 10 mm), unless the panel is too small
    /// for it.
    init(panel: CGRect, in size: CGSize, insets: EdgeInsets) {
        self.size = size
        bounds = panel
        handheld = true
        // iPad mini's screen is denser than the others': 326 pixels an inch against 264.
        let physical: CGFloat = min(size.width, size.height) < 800 ? 6.4 : 5.2
        let mm = min(physical * 1.6, panel.width / 120, panel.height / 82)
        self.mm = mm
        k = mm / 8.3
        travel = 6 * mm
        baseRadius = 7 * mm
        // The keys take 72 mm top to bottom: centred in the panel, at least 4 mm from its top.
        let top = panel.minY + max(4 * mm, (panel.height - 72 * mm) / 2)
        let left = panel.minX + insets.leading + 5 * mm
        let right = panel.maxX - insets.trailing - 5 * mm
        let mid = panel.midX
        // Every key takes at least a full touch, however short it is drawn.
        minHit = Self.minTouch

        put(.l2, left + 8 * mm, top + 3.5 * mm, 16 * mm, 6.5 * mm)
        put(.l1, left + 8 * mm, top + 11 * mm, 16 * mm, 6.5 * mm)
        put(.r2, right - 8 * mm, top + 3.5 * mm, 16 * mm, 6.5 * mm)
        put(.r1, right - 8 * mm, top + 11 * mm, 16 * mm, 6.5 * mm)
        put(.touchpad, mid, top + 5 * mm, 26 * mm, 8 * mm)
        put(.create, mid - 20.5 * mm, top + 5 * mm, 9 * mm, 4 * mm)
        put(.options, mid + 20.5 * mm, top + 5 * mm, 9 * mm, 4 * mm)
        put(.ps, mid, top + 14 * mm, 6.5 * mm)

        let row = top + 31 * mm
        put(.dpad, left + 14 * mm, row, 25 * mm)
        putFace(around: CGPoint(x: right - 14 * mm, y: row), size: 7.8 * mm, reach: 9.4 * mm)

        leftHome = CGPoint(x: left + 30 * mm, y: top + 56 * mm)
        rightHome = CGPoint(x: right - 30 * mm, y: top + 56 * mm)
        // Each half of the panel, wherever no key is: on touch there is nothing to feel for, so
        // the stick (left) and the camera (right) take all the room they can.
        leftZone = CGRect(x: panel.minX, y: panel.minY, width: panel.width / 2, height: panel.height)
        rightZone = CGRect(x: mid, y: panel.minY, width: panel.width / 2, height: panel.height)
        sortHits()
    }

    private mutating func put(_ c: TouchControl, _ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat? = nil) {
        let h = h ?? w
        frames[c] = CGRect(x: x - w / 2, y: y - h / 2, width: w, height: h)
    }

    private mutating func putFace(around face: CGPoint, size: CGFloat, reach: CGFloat) {
        faceCenter = face
        faceReach = reach
        faceRadius = reach + size / 2 + Self.slop
        put(.triangle, face.x, face.y - reach, size)
        put(.circle, face.x + reach, face.y, size)
        put(.cross, face.x, face.y + reach, size)
        put(.square, face.x - reach, face.y, size)
    }

    /// The drawn key, grown by `slop` and up to `minHit`, without crossing
    /// into the picture above the panel.
    private func hitRect(_ frame: CGRect) -> CGRect {
        let dx = max(Self.slop, (minHit - frame.width) / 2)
        let dy = max(Self.slop, (minHit - frame.height) / 2)
        var rect = frame.insetBy(dx: -dx, dy: -dy)
        if rect.minY < bounds.minY {
            rect.size.height -= bounds.minY - rect.minY
            rect.origin.y = bounds.minY
        }
        return rect
    }

    /// Every key is drawn inside the panel and its hit target is at least 44 pt, and a touch on
    /// the middle of a key (other than a face button, which the cluster claims) reaches that key.
    var controlsFit: Bool {
        guard handheld, mm > 0 else { return false }
        for (control, frame) in frames {
            let hit = hitRect(frame)
            if hit.width < Self.minTouch || hit.height < Self.minTouch { return false }
            if frame.minX < bounds.minX - 0.5 || frame.maxX > bounds.maxX + 0.5
                || frame.minY < bounds.minY - 0.5 || frame.maxY > bounds.maxY + 0.5 {
                return false
            }
            if Self.faceButtons.contains(control) { continue }
            let center = CGPoint(x: frame.midX, y: frame.midY)
            if self.control(at: center) != control { return false }
        }
        return !frames.isEmpty
    }

    /// Smallest first, so a button beside a big one still gets its own touches.
    private mutating func sortHits() {
        hits = frames.map { ($0.key, hitRect($0.value)) }
            .sorted { $0.rect.width * $0.rect.height < $1.rect.width * $1.rect.height }
    }

    /// Touches land a little outside the drawn shape too.
    static let slop: CGFloat = 8
    /// Apple's smallest touch target.
    static let minTouch: CGFloat = 44
    /// Grow a short key's hit until it is at least this. Zero over the picture, where the drawn
    /// key plus `slop` is the target.
    private var minHit: CGFloat = 0

    func control(at p: CGPoint) -> TouchControl? {
        hits.first { $0.rect.contains(p) }?.control
    }

    /// The face buttons under a touch anywhere in their circle, so the gaps between them press
    /// something too: the nearest one, or the two either side of a thumb between them, as on a
    /// pad. Nil outside the circle.
    func faces(at p: CGPoint) -> Set<TouchControl>? {
        guard faceRadius > 0 else { return nil }
        let dx = p.x - faceCenter.x, dy = p.y - faceCenter.y
        let distance = hypot(dx, dy)
        guard distance <= faceRadius else { return nil }
        // The middle of the cluster is nobody's: the nearest button there is a guess.
        guard distance > faceReach * 0.3 else { return [] }
        let angle = atan2(-dy, dx) * 180 / .pi   // 0 is right, 90 is up
        let ways: [(TouchControl, CGFloat)] = [(.circle, 0), (.triangle, 90), (.square, 180), (.cross, -90)]
        func apart(_ target: CGFloat) -> CGFloat {
            let a = abs(angle - target).truncatingRemainder(dividingBy: 360)
            return a > 180 ? 360 - a : a
        }
        let near = ways.map { ($0.0, apart($0.1)) }.sorted { $0.1 < $1.1 }
        // Within 15 degrees of the diagonal between two, both.
        return near[0].1 > 30 ? [near[0].0, near[1].0] : [near[0].0]
    }

    static let faceButtons: [TouchControl] = [.cross, .circle, .square, .triangle]

    static func == (a: Self, b: Self) -> Bool {
        a.size == b.size && a.frames == b.frames && a.leftHome == b.leftHome && a.rightHome == b.rightHome
            && a.endCenter == b.endCenter && a.leftZone == b.leftZone && a.rightZone == b.rightZone && a.bounds == b.bounds
            && a.handheld == b.handheld && a.mm == b.mm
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
        case faces(Set<TouchControl>)
        /// L2 or R2 on the panel: held, and once the thumb drags off its first spot, aiming too.
        case trigger(TouchControl, Look)
        /// The right half of the panel: the camera follows the finger.
        case look(Look)
        case dpad(UInt32)
        case stick(right: Bool)
        case touchpad(CGPoint, slot: UInt8)
    }

    /// A finger steering the camera: where it started and where it was last.
    private struct Look {
        var start: CGPoint
        var last: CGPoint
        var time: TimeInterval
        var engaged: Bool
    }

    @ObservationIgnored private var grips: [ObjectIdentifier: Grip] = [:]
    private(set) var pressed: Set<TouchControl> = []
    private(set) var dpad: UInt32 = 0
    /// The fingers on the touchpad as the console reads them (0...1 across the pill), by slot.
    private(set) var touchpadFingers: [EngineTouch] = []
    private(set) var left: Stick?
    private(set) var right: Stick?
    /// The finger steering the camera on the panel, for the ring drawn round it.
    private(set) var look: CGPoint?
    /// The right stick as the camera's finger drives it: -1...1, +y down.
    @ObservationIgnored private var aim = CGVector.zero
    @ObservationIgnored private var lookClick = false
    @ObservationIgnored private var aimRest: Task<Void, Never>?
    /// The camera finger's last move, which `aimRest` waits on.
    @ObservationIgnored private var aimMoved = ContinuousClock.now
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
        layout.faces(at: p) != nil || layout.control(at: p) != nil
            || layout.leftZone.contains(p) || layout.rightZone.contains(p)
    }

    func began(_ touch: UITouch, at p: CGPoint) {
        guard enabled else { return }
        let id = ObjectIdentifier(touch)
        if let faces = layout.faces(at: p) {
            grips[id] = .faces(faces)
            return
        }
        switch layout.control(at: p) {
        case .dpad?:
            grips[id] = .dpad(dpadMask(at: p))
        case .touchpad?:
            // A finger keeps its slot for as long as it is down, so two fingers never swap.
            let taken = grips.values.compactMap { if case let .touchpad(_, slot) = $0 { slot } else { nil } }
            guard let slot = (0...1).map(UInt8.init).first(where: { !taken.contains($0) }) else { return }
            grips[id] = .touchpad(p, slot: slot)
        case let control? where layout.handheld && (control == .l2 || control == .r2):
            grips[id] = .trigger(control, Look(start: p, last: p, time: touch.timestamp, engaged: false))
        case let control?:
            grips[id] = .button(control)
        case nil where layout.handheld && layout.rightZone.contains(p):
            // One finger steers the camera; a second on the same side is ignored.
            guard look == nil else { return }
            let now = touch.timestamp
            lookClick = false
            if let tap = lastStickTap[true], now - tap.time < 0.25, hypot(p.x - tap.at.x, p.y - tap.at.y) < 52 * layout.k {
                lookClick = true
            }
            lastStickTap[true] = nil
            stickDown[true] = (now, 0)
            grips[id] = .look(Look(start: p, last: p, time: now, engaged: true))
            look = p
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
        case .faces:
            // A thumb can roll from one face button to the next, as on a pad.
            if let over = layout.faces(at: p) { grips[id] = .faces(over) }
        case let .trigger(control, l):
            var l = l
            // Past 10 points from where it landed, a held trigger aims as well.
            if !l.engaged, hypot(p.x - l.start.x, p.y - l.start.y) > 10 {
                l.engaged = true
                l.last = p
                l.time = touch.timestamp
            } else if l.engaged, look == nil {
                // One finger steers at a time: the camera's own finger outranks a trigger.
                l = steer(l, to: p, at: touch.timestamp)
            }
            grips[id] = .trigger(control, l)
        case let .look(l):
            grips[id] = .look(steer(l, to: p, at: touch.timestamp))
            look = p
            if var down = stickDown[true] {
                down.furthest = max(down.furthest, hypot(p.x - l.start.x, p.y - l.start.y))
                stickDown[true] = down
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
        if case .look = grip {
            if !cancelled, let down = stickDown[true], !lookClick,
               touch.timestamp - down.time < 0.2, down.furthest < layout.travel / 2, let look {
                lastStickTap[true] = (look, touch.timestamp)
            }
            stickDown[true] = nil
            look = nil
            lookClick = false
            if !steering { restAim() }
        }
        if case let .trigger(_, l) = grip, l.engaged, !steering { restAim() }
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
        look = nil
        lookClick = false
        aim = .zero
        aimRest?.cancel()
        aimRest = nil
        stickDown = [:]
        publish()
    }

    /// The whole base stays on screen.
    private func clampBase(_ p: CGPoint) -> CGPoint {
        let r = layout.baseRadius
        let b = layout.bounds
        return CGPoint(x: min(max(p.x, b.minX + r), b.maxX - r), y: min(max(p.y, b.minY + r), b.maxY - r))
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

    /// Drag to look: the right stick leans with the finger's speed, so the camera turns while the
    /// finger moves and stops when it stops, with nothing left drifting. Full tilt at about
    /// 90 mm a second; the smallest movement still clears a game's own dead zone.
    private func steer(_ l: Look, to p: CGPoint, at t: TimeInterval) -> Look {
        let dt = max(t - l.time, 1.0 / 240)
        let full = 90 * layout.mm
        let v = CGVector(dx: (p.x - l.last.x) / dt / full, dy: (p.y - l.last.y) / dt / full)
        let m = hypot(v.dx, v.dy)
        var target = CGVector.zero
        if m > 0.01 {
            let out = 0.12 + 0.88 * min(m, 1)
            target = CGVector(dx: v.dx / m * out, dy: v.dy / m * out)
        }
        // Touch samples are uneven: a little smoothing, so the camera doesn't shudder.
        aim = CGVector(dx: aim.dx * 0.4 + target.dx * 0.6, dy: aim.dy * 0.4 + target.dy * 0.6)
        // The floor holds after the smoothing too.
        let a = hypot(aim.dx, aim.dy)
        if a > 0, a < 0.12 { aim = CGVector(dx: aim.dx / a * 0.12, dy: aim.dy / a * 0.12) }
        restAim(after: .milliseconds(50))
        return Look(start: l.start, last: p, time: t, engaged: true)
    }

    /// Another finger is still steering the camera: the camera's own, or a trigger dragged off.
    private var steering: Bool {
        grips.values.contains {
            switch $0 {
            case .look: true
            case let .trigger(_, l): l.engaged
            default: false
            }
        }
    }

    /// A finger held still sends no moves: after a moment without one, the stick centres.
    /// One wait at a time: each move only pushes its deadline back.
    private func restAim(after delay: Duration = .zero) {
        guard delay > .zero else {
            aimRest?.cancel()
            aimRest = nil
            aim = .zero
            return
        }
        aimMoved = .now
        guard aimRest == nil else { return }
        aimRest = Task { [weak self] in
            while let due = self?.aimMoved.advanced(by: delay) {
                try? await Task.sleep(until: due, clock: .continuous)
                guard !Task.isCancelled, let self else { return }
                if ContinuousClock.now >= self.aimMoved.advanced(by: delay) {
                    self.aimRest = nil
                    self.aim = .zero
                    self.publish()
                    return
                }
            }
        }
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
            case let .button(control), let .trigger(control, _):
                held.insert(control)
                switch control {
                case .l2: l2 = 255
                case .r2: r2 = 255
                default: buttons |= Self.bit(control)
                }
            case let .faces(faces):
                held.formUnion(faces)
                for face in faces { buttons |= Self.bit(face) }
            case .look:
                break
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
        if right?.click == true || lookClick { buttons |= Controllers.r3Bit }
        if pressed != held { pressed = held }
        if self.dpad != dpad { self.dpad = dpad }
        touches.sort { $0.slot < $1.slot }
        if touchpadFingers != touches { touchpadFingers = touches }

        var (lx, ly) = axes(left), (rx, ry) = axes(right)
        if layout.handheld {
            func axis(_ v: CGFloat) -> Int16 { Int16((min(1, max(-1, v)) * 32767).rounded()) }
            (rx, ry) = (axis(aim.dx), axis(-aim.dy))   // +y is up
        }
        // A small radial dead zone, the rest stretched so full tilt is still full.
        Controllers.applyDeadzone(0.05, &lx, &ly)
        // The camera's finger already clears a game's dead zone; rescaling would undo that.
        if !layout.handheld { Controllers.applyDeadzone(0.05, &rx, &ry) }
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
            GlassEffectContainer(spacing: Space.item * layout.k) {
                ZStack(alignment: .topLeading) {
                    if layout.handheld {
                        // The thin ridge that rings the face buttons, under them.
                        Sprite(name: "hh-ring", size: CGSize(width: 26.6 * layout.mm, height: 26.6 * layout.mm), mm: layout.mm)
                            .position(layout.faceCenter)
                    }
                    ForEach(Self.order, id: \.self) { control in
                        if let frame = layout.frames[control] {
                            ButtonView(pad: pad, control: control, glyphs: glyphs, pressed: pad.pressed.contains(control),
                                       frame: frame, k: layout.k, reduceMotion: reduceMotion, handheld: layout.handheld,
                                       mm: layout.mm)
                        }
                    }
                    if let frame = layout.frames[.dpad] {
                        DPadView(mask: pad.dpad, frame: frame, k: layout.k, name: glyphs.name(.dpad), handheld: layout.handheld,
                                 mm: layout.mm)
                    }
                }
                .frame(width: layout.size.width, height: layout.size.height, alignment: .topLeading)
            }
        }
        // Over the game, fades back when nobody has touched it for a while; never disappears.
        .opacity(pad.idle && !layout.handheld ? 0.55 : 1)
        .animation(.easeInOut(duration: pad.idle ? 1.2 : 0.15), value: pad.idle)
    }
}

/// Ends the stream. A plain SwiftUI button over the touch surface, which never claims this
/// corner; it dims with the controls.
/// Nothing where the layout has no End (the handheld panel).
struct EndButton: View {
    let layout: TouchLayout
    let idle: Bool
    let action: () -> Void

    var body: some View {
        if let center = layout.endCenter {
            button(k: layout.k).position(center)
        }
    }

    private func button(k: CGFloat) -> some View {
        Button(action: action) {
            Image(systemName: "xmark")
                .font(.system(size: 16 * k, weight: .semibold))
                .foregroundStyle(ink)
                .legible(true)
                .frame(width: 44 * k, height: 44 * k)
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .glassEffect(smokedGlass.interactive(), in: Circle())
        .accessibilityLabel("End")
        .accessibilityHint("Stops playing and goes back to your consoles")
        .opacity(idle ? 0.55 : 1)
        .animation(.easeInOut(duration: idle ? 1.2 : 0.15), value: idle)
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
    let handheld: Bool
    /// Points to a millimetre of the handheld.
    let mm: CGFloat

    private var size: CGSize {
        let s: CGFloat = pressed && !reduceMotion ? 0.93 : 1
        return CGSize(width: frame.width * s, height: frame.height * s)
    }

    var body: some View {
        if handheld { key } else { glass }
    }

    private var glass: some View {
        let shape = frame.width == frame.height ? AnyShape(Circle()) : AnyShape(Capsule())
        return glyph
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

    /// The control as a key on the handheld's body: a rendered key (`Sprite`), with its symbol
    /// or name printed on it here in light grey.
    @ViewBuilder private var key: some View {
        let state = pressed ? "down" : "up"
        Group {
            switch control {
            case .touchpad:
                // A smooth panel set into the body: its only marks are the fingers on it.
                Sprite(name: "hh-touchpad", size: frame.size, mm: mm)
                    .overlay { TouchpadFingers(pad: pad, size: frame.size, k: k, color: Handheld.print) }
            case .create, .options:
                Sprite(name: "hh-pill-\(state)", size: frame.size, mm: mm)
                    .overlay {
                        Text(glyphs.name(control).uppercased())
                            .font(.system(size: 1.35 * mm, weight: .bold))
                            .tracking(0.04 * mm)
                            .foregroundStyle(Handheld.print)
                            .fixedSize()
                    }
            default:
                let face = TouchLayout.faceButtons.contains(control)
                let name = face ? "face" : control == .ps ? "round" : "shoulder"
                let points = face ? 3.4 : control == .ps ? 3.0 : 2.4
                Sprite(name: "hh-\(name)-\(state)", size: frame.size, mm: mm)
                    .overlay {
                        glyph
                            .font(.system(size: points * mm, weight: face ? .regular : .semibold))
                            .foregroundStyle(Handheld.print)
                            .opacity(pressed ? 0.75 : 1)
                    }
            }
        }
        .background { if pressed { Halo(size: frame.size, round: frame.width == frame.height, mm: mm) } }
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
    let handheld: Bool
    let mm: CGFloat

    var body: some View {
        if handheld { key } else { glass }
    }

    /// Four arrow keys in a round dish, each pushed in on its own, an arrow printed on each.
    private var key: some View {
        ZStack {
            Sprite(name: "hh-dish", size: frame.size, mm: mm)
            ForEach(Self.arms, id: \.bit) { a in
                if mask & a.bit != 0 {
                    Halo(size: CGSize(width: 7 * mm, height: 7 * mm), round: true, mm: mm)
                        .offset(x: a.dx * 7.4 * mm, y: a.dy * 7.4 * mm)
                }
            }
            ForEach(Self.arms, id: \.bit) { a in
                let letter = a.dy < 0 ? "u" : a.dy > 0 ? "d" : a.dx < 0 ? "l" : "r"
                Sprite(name: "hh-arrow-\(letter)-\(mask & a.bit != 0 ? "down" : "up")", size: frame.size, mm: mm)
                Image(systemName: "triangle")
                    .font(.system(size: 2.1 * mm, weight: .semibold))
                    .rotationEffect(.degrees(atan2(a.dx, -a.dy) * 180 / .pi))
                    .foregroundStyle(Handheld.print)
                    .offset(x: a.dx * 7.4 * mm, y: a.dy * 7.4 * mm)
            }
        }
        .position(x: frame.midX, y: frame.midY)
        .accessibilityLabel(name)
    }

    private var glass: some View {
        let arm = frame.width * 0.36
        return ZStack {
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
    var color = inkPressed

    var body: some View {
        let r = 8 * k
        ZStack(alignment: .topLeading) {
            ForEach(pad.touchpadFingers, id: \.slot) { t in
                Circle()
                    .fill(color)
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

// MARK: Handheld

/// The panel under the game, drawn as a portable console: a piano-black shell with a silver
/// band round its sides, glossy black keys printed in light grey (`scripts/render-handheld.py`
/// renders the keys).
enum Handheld {
    /// The rendered shell's own black, under the image where a very tall window runs past it.
    static let shell = Color(red: 0.045, green: 0.045, blue: 0.05)
    static let print = Color(red: 0.7, green: 0.7, blue: 0.72)
}

/// Where things go when the device is held upright: the picture edge to edge, the controls on
/// the body below it, all in the screen's points. `pictureTop` is 0 unless a camera or sensor
/// housing covers the top. `hinge`, when set, is the fold across the inner display in the laptop
/// pose: the picture stays above it and the panel starts below it.
struct HandheldFrame: Equatable {
    var size: CGSize
    var picture: CGRect
    /// How far the shell image moves up so the bottom of its window meets the picture's.
    var shellLift: CGFloat
    /// Where the controls' panel starts.
    var panelTop: CGFloat
    /// The panel's top corners.
    var panelRadius: CGFloat { (size.width * 0.035).rounded() }

    init(screen: CGSize, pictureTop: CGFloat = 0, hinge: CGRect? = nil) {
        size = screen
        let full = (screen.width * 9 / 16).rounded()
        let pictureHeight: CGFloat
        let panel: CGFloat
        if let hinge, hinge.width > hinge.height, hinge.minY > pictureTop {
            pictureHeight = min(full, (hinge.minY - pictureTop).rounded())
            panel = hinge.maxY
        } else {
            pictureHeight = full
            panel = pictureTop + full
        }
        picture = CGRect(x: 0, y: pictureTop, width: screen.width, height: pictureHeight)
        panelTop = panel
        // The window `scripts/render-shell.py` cuts: a margin, a pad, a 16:9 picture and a
        // deeper pad under it.
        let margin = (screen.width * 0.024).rounded(), pad = (screen.width * 0.022).rounded()
        let inner = screen.width - 2 * (margin + pad)
        shellLift = margin + pad + (inner * 9 / 16).rounded() + (pad * 1.7).rounded() - picture.maxY
    }

    /// Where the controls' panel goes.
    var panelRect: CGRect { CGRect(x: 0, y: panelTop, width: size.width, height: size.height - panelTop) }

    /// The handheld frame, or nil when the controls stay over the picture.
    ///
    /// Needs regular width and height (an iPad, or iPhone Duo's inner display: an ordinary
    /// iPhone and the Duo's outer display are compact width) and a window taller than wide. One
    /// at least 744 pt on its short side, an iPad's whole screen, also needs to be clearly tall
    /// with 560 pt of panel. A narrower one is the Duo's inner display only on a phone, and only
    /// when the keys fit. On an iPad it is Split View or a small window.
    static func fitting(_ r: HandheldReading, regularWidth: Bool, regularHeight: Bool) -> HandheldFrame? {
        let screen = r.screen
        guard regularWidth, regularHeight, screen.width > 0, screen.height > screen.width else { return nil }
        let frame = HandheldFrame(screen: screen, pictureTop: r.pictureTop, hinge: r.hinge)
        guard frame.picture.height > 1, frame.panelTop < screen.height - 1 else { return nil }
        if min(screen.width, screen.height) >= 744 {
            guard screen.height > screen.width * 1.2, screen.height - frame.panelTop >= 560 else { return nil }
            return frame
        }
        guard ThisDevice.isPhone else { return nil }
        return TouchLayout(frame, insets: r.insets).controlsFit ? frame : nil
    }

    /// How far down the picture starts so a camera or sensor housing does not cover it. Zero when
    /// nothing does: the status bar is not one of these, so an iPad's picture stays at the top.
    /// `proxy` is the safe-area box. The returned value is in the screen's coordinates.
    static func pictureTop(in proxy: GeometryProxy, insets: EdgeInsets) -> CGFloat {
        guard #available(iOS 27.1, *) else { return 0 }
        let regions = proxy.reservedRegions(kind: .occlusion, options: .includeInactive)
        let bottoms = regions.map { $0.frame.offsetBy(dx: insets.leading, dy: insets.top) }
            .filter { $0.maxY > 0 && $0.minY < 160 }
            .map(\.maxY)
        return bottoms.max() ?? 0
    }

    /// The fold when it runs across the screen, in screen coordinates. Nil when the device is
    /// flat, or when the fold runs vertically (a book). A division is active only while the
    /// device is partly folded.
    static func tabletopHinge(in proxy: GeometryProxy, insets: EdgeInsets) -> CGRect? {
        guard #available(iOS 27.1, *) else { return nil }
        guard let region = proxy.reservedRegions(kind: .division).first(where: { $0.isActive }) else { return nil }
        let frame = region.frame.offsetBy(dx: insets.leading, dy: insets.top)
        return frame.width > frame.height ? frame : nil
    }
}

/// What the handheld layout is decided from, read on a view that keeps the safe area (one that
/// ignores it reads zero insets).
struct HandheldReading: Equatable {
    /// The whole screen, safe area included.
    var screen = CGSize.zero
    var insets = EdgeInsets()
    var pictureTop: CGFloat = 0
    var hinge: CGRect?

    /// A frame and the safe area it was laid out in.
    struct Placed: Equatable {
        var frame: HandheldFrame
        var insets: EdgeInsets
    }

    init() {}

    init(_ geo: GeometryProxy) {
        insets = geo.safeAreaInsets
        screen = CGSize(width: geo.size.width + insets.leading + insets.trailing,
                        height: geo.size.height + insets.top + insets.bottom)
        pictureTop = HandheldFrame.pictureTop(in: geo, insets: insets)
        hinge = HandheldFrame.tabletopHinge(in: geo, insets: insets)
    }

    /// The handheld layout for these size classes, or nil for the controls over the game.
    func placed(regularWidth: Bool, regularHeight: Bool) -> Placed? {
        HandheldFrame.fitting(self, regularWidth: regularWidth, regularHeight: regularHeight)
            .map { Placed(frame: $0, insets: insets) }
    }
}

/// The shell of the handheld, filling the screen, with the window the picture shows through:
/// one image rendered in Blender (`scripts/render-shell.py`), lifted so the picture covers its
/// window and border. Placed by the screen's width alone, so it fits any iPad.
/// Drawn under the picture; decoration only: the keys are `TouchDrawing`.
struct HandheldBody: View {
    let frame: HandheldFrame
    /// The image's height over its width.
    private static let tall: CGFloat = 2.1

    var body: some View {
        let size = frame.size
        ZStack(alignment: .top) {
            Handheld.shell
            Image("hh-body")
                .resizable()
                .interpolation(.high)
                .frame(width: size.width, height: size.width * Self.tall)
                .offset(y: -frame.shellLift)
        }
        .frame(width: size.width, height: size.height, alignment: .top)
        // The panel's top corners round off under the picture.
        .clipShape(UnevenRoundedRectangle(topLeadingRadius: frame.panelRadius, topTrailingRadius: frame.panelRadius,
                                          style: .continuous)
            .offset(y: frame.panelTop))
        .accessibilityHidden(true)
    }
}

/// Where a thumb goes on the panel when none is there: a ring printed on the shell, the
/// camera's with its arrows in it.
private struct RestMark: View {
    let r: CGFloat
    let mm: CGFloat
    let symbol: String?

    var body: some View {
        Circle()
            .strokeBorder(Handheld.print.opacity(0.22), lineWidth: 0.35 * mm)
            .frame(width: r * 2, height: r * 2)
            .overlay {
                if let symbol {
                    Image(systemName: symbol)
                        .font(.system(size: 4 * mm, weight: .light))
                        .foregroundStyle(Handheld.print.opacity(0.3))
                }
            }
    }
}

/// A pressed key's glow, reaching past the thumb on it so a press shows while the key itself
/// is covered.
private struct Halo: View {
    let size: CGSize
    let round: Bool
    let mm: CGFloat

    var body: some View {
        let glow = Color(red: 0.62, green: 0.8, blue: 1)
        let grown = CGSize(width: size.width + 5 * mm, height: size.height + 5 * mm)
        Group {
            if round {
                Circle().strokeBorder(glow, lineWidth: 1.4 * mm)
            } else {
                Capsule().strokeBorder(glow, lineWidth: 1.4 * mm)
            }
        }
        .frame(width: round ? max(grown.width, grown.height) : grown.width,
               height: round ? max(grown.width, grown.height) : grown.height)
        .blur(radius: 1.2 * mm)
        .opacity(0.85)
        .blendMode(.plusLighter)
        .allowsHitTesting(false)
    }
}

/// A key rendered in Blender (`scripts/render-handheld.py`), in its well with its shadows on
/// the body: the image is the key's frame grown by the render's 2 mm margin.
private struct Sprite: View {
    let name: String
    let size: CGSize
    let mm: CGFloat
    var body: some View {
        Image(name)
            .resizable()
            .interpolation(.high)
            .frame(width: size.width + 4 * mm, height: size.height + 4 * mm)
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
            if layout.handheld && right {
                // The camera: no stick, the finger itself. A ring round it while it steers; at rest,
                // a mark printed on the shell where a thumb lands.
                if let look = pad.look {
                    Halo(size: CGSize(width: 12 * layout.mm, height: 12 * layout.mm), round: true, mm: layout.mm)
                        .position(look)
                } else {
                    RestMark(r: r, mm: layout.mm, symbol: "arrow.up.and.down.and.arrow.left.and.right")
                        .position(home)
                }
            } else if layout.handheld {
                // The stick comes up wherever the thumb lands, a recess and the rubber cap in it,
                // the cap leaning with the thumb. At rest, a ring printed on the shell.
                if let stick {
                    let lean = 0.5
                    Sprite(name: "hh-socket", size: CGSize(width: r * 2, height: r * 2), mm: layout.mm)
                        .position(stick.base)
                    Sprite(name: stick.click ? "hh-cap-down" : "hh-cap-up",
                           size: CGSize(width: 10.5 * layout.mm, height: 10.5 * layout.mm), mm: layout.mm)
                        .overlay {
                            if stick.click {
                                Text(label)
                                    .font(.system(size: 2.4 * layout.mm, weight: .bold))
                                    .foregroundStyle(Handheld.print)
                            }
                        }
                        .position(x: stick.base.x + stick.knob.dx * lean, y: stick.base.y + stick.knob.dy * lean)
                } else {
                    RestMark(r: r, mm: layout.mm, symbol: nil)
                        .position(home)
                }
            } else if let stick {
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
        if layout.handheld { look = CGPoint(x: layout.rightHome.x - 20, y: layout.rightHome.y + 10) }
    }
}

#endif
#endif
