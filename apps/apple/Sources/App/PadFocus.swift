import GameController
import SwiftUI
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// Moving around the app with a game controller. A ring marks the control that Cross (A on
/// Xbox) will use; the d-pad or left stick moves it to the nearest control in that direction.
/// GameController reports only button presses and SwiftUI has no controller focus here, so the
/// app keeps its own: each window and sheet is a `padFocusScope`, its controls are
/// `padTarget`s, and the newest scope in front takes the pad.
@Observable @MainActor
final class PadFocus {
    static let shared = PadFocus()

    enum Direction { case up, down, left, right }

    /// The ring appears with the first pad press and goes away on a click or a key press, so
    /// it never sits on screen for someone using the mouse.
    private(set) var showsRing = false
    /// Button symbols of the pad last used, for the hints under the ring (Cross or A).
    private(set) var glyphs = Glyphs()
    /// Opens Settings. Set by the library window, where the opener lives.
    @ObservationIgnored var openSettings: (() -> Void)?
    /// Scopes in the order they last came to the front; the last active one is in charge.
    @ObservationIgnored private var scopes: [PadScope] = []
    @ObservationIgnored private var monitor: Any?

    private init() {
        #if os(macOS)
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .keyDown]) { event in
            MainActor.assumeIsolated { PadFocus.shared.hideRing() }
            return event
        }
        #endif
    }

    /// A sheet in front beats its window even if the window came forward last (switching back
    /// to the app reactivates both, in no fixed order).
    private var current: PadScope? {
        scopes.enumerated().filter(\.element.isActive).max {
            ($0.element.level.rawValue, $0.element.appeared, $0.offset)
                < ($1.element.level.rawValue, $1.element.appeared, $1.offset)
        }?.element
    }

    /// The scope the pad is in now; a window under a sheet isn't, though it can stay active.
    func isCurrent(_ scope: PadScope) -> Bool { current === scope }

    /// Options (Menu on Xbox): Settings, from a window with nothing over it.
    func showSettings() {
        guard current?.level == .window else { return }
        openSettings?()
    }

    /// Also called when a game starts: the pad drives the console then, so a ring left on a
    /// sheet over the game (the passcode) would mark something the pad can't reach.
    func hideRing() {
        if showsRing { showsRing = false }   // every click and key passes here; don't churn views
    }

    /// The pad just pressed; its own button symbols go in the hints.
    func use(_ pad: GCExtendedGamepad) {
        let next = Glyphs(pad)
        if next != glyphs { glyphs = next }
    }

    fileprivate func bringForward(_ scope: PadScope) {
        scopes.removeAll { $0 === scope }
        scopes.append(scope)
    }

    fileprivate func remove(_ scope: PadScope) {
        scopes.removeAll { $0 === scope }
    }

    /// The first press only shows where the ring is; after that it moves. Left and right change
    /// the value of a control that has one (a picker, a slider) instead of moving off it.
    func move(_ direction: Direction) {
        guard let scope = current else { return }
        guard reveal(in: scope) else { return }
        if direction == .left || direction == .right, let id = scope.focus, scope.targets[id]?.adjusts == true {
            scope.send(.adjust(direction == .left ? -1 : 1), to: id)
        } else {
            scope.move(direction)
        }
    }

    /// Uses the control under the ring. Before the ring is showing, only the screen's main
    /// action (Play) goes through, so one press still starts a game.
    /// True when a control was used, for the click in the hands.
    func activate() -> Bool {
        guard let scope = current else { return false }
        let shown = showsRing
        showsRing = true
        guard let id = scope.validFocus(), let target = scope.targets[id], target.isEnabled,
              shown || target.isPrimary else { return false }
        scope.send(.activate, to: id)
        return true
    }

    /// Circle (B on Xbox): close the sheet or Settings, where there is one to close.
    func back() {
        current?.goBack()
    }

    /// True when the ring was already up on a control here. A window or sheet that just came
    /// to the front shows the ring on its starting control first, like a fresh one.
    private func reveal(in scope: PadScope) -> Bool {
        let shown = showsRing && scope.focus.flatMap({ scope.targets[$0] }) != nil
        showsRing = true
        if !shown { _ = scope.validFocus() }
        return shown
    }
}

/// SF Symbols names of the buttons the hints mention, as the pad itself names them, in their
/// filled form: a solid button with its mark cut out, the way the system shows a pad's buttons.
struct Glyphs: Equatable {
    var select = "xmark.circle.fill"
    var back = "circle.circle.fill"
    var menu = "line.3.horizontal.circle.fill"
    var previous = "l1.rectangle.roundedbottom.fill"
    var next = "r1.rectangle.roundedbottom.fill"
}

extension Glyphs {
    init(_ pad: GCExtendedGamepad) {
        let base = Glyphs()
        func filled(_ element: GCControllerElement, _ fallback: String) -> String {
            guard let name = element.sfSymbolsName else { return fallback }
            let fill = name + ".fill"
            #if os(macOS)
            return NSImage(systemSymbolName: fill, accessibilityDescription: nil) != nil ? fill : name
            #else
            return UIImage(systemName: fill) != nil ? fill : name
            #endif
        }
        select = filled(pad.buttonA, base.select)
        back = filled(pad.buttonB, base.back)
        menu = filled(pad.buttonMenu, base.menu)
        previous = filled(pad.leftShoulder, base.previous)
        next = filled(pad.rightShoulder, base.next)
    }
}

/// The controls of one window or sheet, where they are, and which one has the ring.
@Observable @MainActor
final class PadScope {
    /// A sheet (and Settings) sits above a window.
    enum Level: Int { case window, sheet }

    struct Target {
        /// In window coordinates.
        var frame: CGRect
        var shape: PadShape
        /// Where the ring starts.
        var isDefault: Bool
        /// The screen's main action; a press goes through before the ring is showing.
        var isPrimary: Bool
        var adjusts: Bool
        var isEnabled: Bool
        /// Controls of one list share a group. Coming over from outside it, the ring lands on
        /// the group's selected item (the console showing), not the nearest row.
        var group: String?
        var isSelected: Bool
        /// The view instance that placed it. When a list is rebuilt (a pop animation), the new
        /// row can place itself before the old one disappears; only the owner removes it.
        var owner: UUID
    }

    /// One press for one control, numbered so each target runs every press meant for it once.
    struct Event: Equatable {
        enum Kind: Equatable { case activate, adjust(Int) }
        let target: String
        let kind: Kind
        let serial: Int
    }

    let level: Level
    fileprivate(set) var targets: [String: Target] = [:]
    fileprivate(set) var focus: String?
    /// Recent presses. A list, not one slot: two in the same instant (left then Cross, or two
    /// pads) would otherwise leave targets seeing only the second.
    private(set) var events: [Event] = []
    private(set) var serial = 0
    /// Counts Back presses; the scope's view runs its own close action on each.
    private(set) var backs = 0
    /// Counts Cross presses that used a control; the ring flashes on each.
    private(set) var presses = 0
    /// The scope view in window coordinates: the ring is drawn in its space, and controls to
    /// either side of it (a collapsed sidebar) are skipped. Ones above or below are scrolled to.
    var bounds: CGRect = .zero
    /// Scrolls the control with this id into view. Set by the scope view.
    @ObservationIgnored var scrollTo: ((String, UnitPoint?) -> Void)?
    var isActive = false {
        didSet {
            guard isActive != oldValue else { return }
            if isActive { PadFocus.shared.bringForward(self) }
        }
    }

    /// When this scope came on screen, counting up. A sheet opened over another sheet (PSN
    /// sign-in over setup) came later and outranks it, whichever reactivates last and wherever
    /// its `.sheet` is attached.
    @ObservationIgnored fileprivate(set) var appeared = 0
    @ObservationIgnored private static var appearances = 0

    fileprivate func markAppeared() {
        Self.appearances += 1
        appeared = Self.appearances
    }

    init(level: Level) { self.level = level }

    func place(_ id: String, _ target: Target) {
        targets[id] = target
        // The ring was waiting for a place to land (the screen changed under it).
        if focus == nil, target.isDefault, PadFocus.shared.showsRing { focus = id }
    }

    /// With no ring, the highlight is the focus: when the selection moves without the pad (L1
    /// and R1, a click), the focus follows it, so Cross uses the row that is lit. Called only
    /// when a row's selection changes, never for a move or resize, so it can't undo a pad move.
    /// Assigned directly: the list already shows the row, no scroll is needed.
    fileprivate func followSelection(to id: String) {
        guard let target = targets[id], target.shape == .selection, target.isSelected,
              let focus, focus != id, let old = targets[focus],
              old.shape == .selection, old.group == target.group else { return }
        self.focus = id
    }

    func remove(_ id: String, owner: UUID) {
        guard targets[id]?.owner == owner else { return }
        targets[id] = nil
        if focus == id { focus = nil }
    }

    fileprivate func send(_ kind: Event.Kind, to id: String) {
        serial += 1
        if kind == .activate { presses += 1 }
        events.append(Event(target: id, kind: kind, serial: serial))
        if events.count > 8 { events.removeFirst(events.count - 8) }
    }

    fileprivate func goBack() { backs += 1 }

    /// The focused control, or the default one (else the top-left one) when it went away.
    fileprivate func validFocus() -> String? {
        if let focus, targets[focus] != nil { return focus }
        let usable = targets.filter(\.value.isEnabled).filter { isReachable($0.value) }
        let start = usable.first { $0.value.isDefault }?.key
            ?? usable.min { ($0.value.frame.minY, $0.value.frame.minX) < ($1.value.frame.minY, $1.value.frame.minX) }?.key
        if let start { setFocus(start) }
        return start
    }

    private func isReachable(_ target: Target) -> Bool {
        bounds.isEmpty || (target.frame.maxX > bounds.minX && target.frame.minX < bounds.maxX)
    }

    private func setFocus(_ id: String) {
        guard id != focus else { return }
        focus = id
        scrollTo?(id, nil)
    }

    /// The nearest usable control past the focused one's edge, favoring ones in line with it.
    fileprivate func move(_ direction: PadFocus.Direction, retry: Bool = true) {
        guard let id = validFocus(), let start = targets[id] else { return }
        let from = start.frame
        func gap(_ a: ClosedRange<CGFloat>, _ b: ClosedRange<CGFloat>) -> CGFloat {
            max(0, max(a.lowerBound, b.lowerBound) - min(a.upperBound, b.upperBound))
        }
        var best: (id: String, score: CGFloat)?
        let vertical = direction == .up || direction == .down
        for (other, target) in targets where other != id && target.isEnabled && isReachable(target) {
            // A group is a column (a sidebar list): up and down stay in it, left and right leave
            // it. Its rows can be as narrow as their labels, so without this the next row, a
            // little wider, would count as "to the right", and Down from the last row would
            // jump into the page beside it.
            if start.group != nil || target.group != nil, (target.group == start.group) != vertical { continue }
            let to = target.frame
            let ahead: CGFloat, across: CGFloat
            switch direction {
            case .up: ahead = from.midY - to.midY; across = gap(from.minX...from.maxX, to.minX...to.maxX)
            case .down: ahead = to.midY - from.midY; across = gap(from.minX...from.maxX, to.minX...to.maxX)
            case .left: ahead = from.midX - to.midX; across = gap(from.minY...from.maxY, to.minY...to.maxY)
            case .right: ahead = to.midX - from.midX; across = gap(from.minY...from.maxY, to.minY...to.maxY)
            }
            // Wholly past the edge, give or take a few points: a button at the right end of a
            // row is not "left" of the full-width row above it just because its middle is.
            let past: CGFloat = switch direction {
            case .up: from.minY - to.maxY
            case .down: to.minY - from.maxY
            case .left: from.minX - to.maxX
            case .right: to.minX - from.maxX
            }
            guard ahead > 1, past > -4 else { continue }
            // Sideways within a page only to a control in line (Play beside "…"); with none,
            // left goes to the list beside the page, never to a row higher up.
            if !vertical, start.group == nil, target.group == nil, across > 0 { continue }
            let score = ahead + across * 3
            if best.map({ score < $0.score }) ?? true { best = (other, score) }
        }
        guard let best else {
            // A long list or form builds rows only as they scroll in. At the last built row,
            // scroll it to the far edge so the next ones exist, then look once more.
            // Only near that edge: anything else (Play, mid-page) has nothing more to find.
            let edge: CGFloat = 120
            let nearEdge = direction == .down ? from.maxY > bounds.maxY - edge
                : direction == .up ? from.minY < bounds.minY + edge : false
            guard retry, nearEdge, let scrollTo else { return }
            scrollTo(id, direction == .down ? .top : .bottom)
            Task { @MainActor [weak self] in
                try? await Task.sleep(for: .milliseconds(150))
                // Only if the ring is still there: a press in the meantime moved on.
                guard let self, self.focus == id else { return }
                self.move(direction, retry: false)
            }
            return
        }
        // Entering a list from outside it lands on its selected item.
        if let group = targets[best.id]?.group, group != start.group,
           let selected = targets.first(where: { $0.value.group == group && $0.value.isSelected && $0.value.isEnabled })?.key {
            return setFocus(selected)
        }
        setFocus(best.id)
    }
}

extension View {
    /// Makes this view a window or sheet the pad can move around in. `back` runs on Circle (B);
    /// `switches` says L1 and R1 change the console here, for the hints.
    func padFocusScope(_ level: PadScope.Level = .window, switches: Bool = false, back: (() -> Void)? = nil) -> some View {
        modifier(PadFocusScope(back: back, switches: switches, level: level))
    }

    /// Makes this control reachable from the pad. Put it before any `.disabled`, so a disabled
    /// control is skipped. `adjust` gets -1 or +1 from left and right; `onFocus` runs when the
    /// ring lands here. The shape defaults to `.capsule`, or `.rect` for a control with `adjust`
    /// (a picker or slider row).
    func padTarget(
        _ id: String, shape: PadShape? = nil, isDefault: Bool = false, isPrimary: Bool = false,
        group: String? = nil, isSelected: Bool = false, adjust: ((Int) -> Void)? = nil,
        onFocus: (() -> Void)? = nil, action: @escaping () -> Void
    ) -> some View {
        modifier(PadTarget(
            id: id, shape: shape ?? (adjust == nil ? .capsule : .rect), isDefault: isDefault, isPrimary: isPrimary,
            group: group, isSelected: isSelected, adjust: adjust, onFocus: onFocus, action: action))
    }
}

extension View {
    /// A toggle row: Cross flips it.
    func padToggle(_ id: String, _ isOn: Binding<Bool>) -> some View {
        padTarget(id, shape: .rect) { isOn.wrappedValue.toggle() }
    }

    /// A picker row: left and right step through `choices`, Cross steps forward, wrapping.
    func padChoice<T: Equatable>(_ id: String, _ value: Binding<T>, in choices: [T]) -> some View {
        func step(_ by: Int) {
            guard !choices.isEmpty else { return }
            let i = choices.firstIndex(of: value.wrappedValue) ?? 0
            value.wrappedValue = choices[((i + by) % choices.count + choices.count) % choices.count]
        }
        return padTarget(id, adjust: step) { step(1) }
    }
}

private struct PadFocusScope: ViewModifier {
    let back: (() -> Void)?
    let switches: Bool
    @State private var scope: PadScope
    @Environment(\.appearsActive) private var appearsActive
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    init(back: (() -> Void)?, switches: Bool, level: PadScope.Level) {
        self.back = back
        self.switches = switches
        _scope = State(initialValue: PadScope(level: level))
    }

    func body(content: Content) -> some View {
        ScrollViewReader { proxy in
            content
                .environment(scope)
                .overlay(alignment: .topLeading) { PadRing(scope: scope) }
                // Over a window's roomy bottom edge; below a sheet's content, where it would
                // otherwise cover the buttons (a sheet grows to fit it).
                .overlay(alignment: .bottom) {
                    if scope.level == .window { PadHints(scope: scope, canGoBack: back != nil, switches: switches) }
                }
                .safeAreaInset(edge: .bottom, spacing: Space.none) {
                    if scope.level == .sheet { PadHints(scope: scope, canGoBack: back != nil, switches: switches) }
                }
                .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { scope.bounds = $0 }
                .onChange(of: appearsActive, initial: true) { _, active in scope.isActive = active }
                .onChange(of: scope.backs) { back?() }
                #if os(iOS)
                // A touch means the person put the pad down; no click monitor exists here.
                .background(TouchWatcher())
                #endif
                .onAppear {
                    // Reopened without a change of `appearsActive` (Settings closed and opened).
                    scope.markAppeared()
                    scope.isActive = appearsActive
                    scope.scrollTo = { [reduceMotion] id, anchor in
                        withAnimation(reduceMotion ? nil : .smooth) { proxy.scrollTo(id, anchor: anchor) }
                    }
                }
                .onDisappear {
                    scope.isActive = false
                    PadFocus.shared.remove(scope)
                }
        }
    }
}

/// The ring follows the control's outline at an even distance, so their corners stay concentric.
enum PadShape {
    /// A button. It is given the capsule outline (the system's own in its newest design) so
    /// that the ring around it is known to match.
    case capsule
    /// Already round (a capsule or circle by its own style); left as it is.
    case round
    /// A row, or a button drawn as text: a rounded rectangle, concentric with the rounded
    /// grouped card a settings row sits in.
    case rect
    /// A regular-size push button, left as the system draws it: a rounded rectangle on macOS,
    /// a capsule on iPadOS.
    case button
    /// A row of a sidebar or other selectable list that selects itself when the ring lands on
    /// it. The list's own selection highlight marks it, as it does for the arrow keys, so no
    /// ring is drawn over it.
    case selection
}

private struct PadTarget: ViewModifier {
    let id: String
    let shape: PadShape
    let isDefault: Bool
    let isPrimary: Bool
    let group: String?
    let isSelected: Bool
    let adjust: ((Int) -> Void)?
    let onFocus: (() -> Void)?
    let action: () -> Void
    @Environment(PadScope.self) private var scope: PadScope?
    @Environment(\.isEnabled) private var isEnabled
    /// The last press number this control has looked at.
    @State private var handled = 0
    /// This instance, so a newer one with the same id isn't removed when this one goes.
    @State private var owner = UUID()
    @State private var frame: CGRect?

    func body(content: Content) -> some View {
        content
            .buttonBorderShape(shape == .capsule ? .capsule : .automatic)
            .id(id)   // for ScrollViewReader
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: {
                frame = $0
                place($0)
            }
            .onChange(of: isEnabled) { place(scope?.targets[id]?.frame) }
            .onChange(of: isSelected) {
                place(scope?.targets[id]?.frame)
                scope?.followSelection(to: id)
            }
            .onAppear {
                handled = scope?.serial ?? 0   // presses from before it existed aren't its
                place(frame)   // back on screen with the same frame: no geometry change to place it
            }
            .onChange(of: scope?.serial) {
                guard let scope else { return }
                for event in scope.events where event.serial > handled && event.target == id {
                    switch event.kind {
                    case .activate: if isEnabled { action() }
                    case let .adjust(step): if isEnabled { adjust?(step) }
                    }
                }
                handled = scope.serial
            }
            // Its own channel, so a move and a press in the same instant both arrive.
            .onChange(of: scope?.focus == id) { _, focused in if focused { onFocus?() } }
            .onDisappear { scope?.remove(id, owner: owner) }
    }

    private func place(_ frame: CGRect?) {
        guard let scope, let frame else { return }
        scope.place(id, .init(
            frame: frame, shape: shape, isDefault: isDefault, isPrimary: isPrimary,
            adjusts: adjust != nil, isEnabled: isEnabled, group: group, isSelected: isSelected,
            owner: owner))
    }
}

/// The system focus ring's look (the accent color, a few points outside the control, no fill), so
/// the pad's focus reads like the keyboard's. It slides from control to control and lights up for
/// a moment when Cross uses the control.
private struct PadRing: View {
    let scope: PadScope
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    /// Clear of the control on every side; a little wider at the ends of a row so its label
    /// never runs into the ring.
    private static let gap: CGFloat = 5
    private static let rowEnds: CGFloat = 6
    /// A row ring's corners: concentric with a grouped card's (13 on macOS 26), 4 points in.
    private static let rowRadius: CGFloat = 9
    #if os(macOS)
    /// A regular push button's corners on macOS 26, measured.
    private static let buttonRadius: CGFloat = 6
    #endif

    private static func outline(_ shape: PadShape, height: CGFloat) -> RoundedRectangle {
        // Circular corners for a capsule: continuous ones kink at its ends.
        let capsule = RoundedRectangle(cornerRadius: height / 2, style: .circular)
        switch shape {
        case .rect: return RoundedRectangle(cornerRadius: rowRadius, style: .continuous)
        case .capsule, .round, .selection: return capsule
        case .button:
            #if os(macOS)
            return RoundedRectangle(cornerRadius: buttonRadius + gap, style: .continuous)
            #else
            return capsule
            #endif
        }
    }

    var body: some View {
        if PadFocus.shared.showsRing, scope.isActive, let id = scope.focus, let target = scope.targets[id],
           target.shape != .selection {
            let frame = target.frame
                .offsetBy(dx: -scope.bounds.minX, dy: -scope.bounds.minY)
                .insetBy(dx: -(target.shape == .rect ? Self.rowEnds : Self.gap), dy: -Self.gap)
            let shape = Self.outline(target.shape, height: frame.height)
            shape.strokeBorder(.tint, lineWidth: 3.5)
                // A light, not a movement, so it stays with Reduce Motion on.
                .keyframeAnimator(initialValue: 0.0, trigger: scope.presses) { ring, flash in
                    ring.background { shape.fill(.tint.opacity(flash)) }
                } keyframes: { _ in
                    LinearKeyframe(0.3, duration: 0.05)
                    CubicKeyframe(0, duration: 0.3)
                }
                .frame(width: frame.width, height: frame.height)
                .offset(x: frame.minX, y: frame.minY)
                .animation(reduceMotion ? nil : .spring(duration: 0.2, bounce: 0), value: frame)
                // While a scroll brings the control in, the ring stays inside the window or sheet.
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                .clipped()
                .allowsHitTesting(false)
                .accessibilityHidden(true)
        }
    }
}

/// What the buttons do here, along the bottom while the ring is up, in the pad's own symbols.
private struct PadHints: View {
    let scope: PadScope
    let canGoBack: Bool
    let switches: Bool
    @Environment(Controllers.self) private var controllers: Controllers?

    var body: some View {
        let focus = PadFocus.shared
        let shows = focus.showsRing && scope.isActive && focus.isCurrent(scope) && scope.focus != nil
        // Under a sheet the line keeps its room while a pad is connected, so the sheet doesn't
        // change height each time the ring comes and goes with a click or a key.
        let holdsRoom = scope.level == .sheet && controllers?.pads.isEmpty == false
        ZStack {
            if shows || holdsRoom {
                let glyphs = focus.glyphs
                let adjusts = scope.focus.flatMap { scope.targets[$0] }?.adjusts == true
                HStack(spacing: Space.related) {
                    hint("Select", glyphs.select)
                    if adjusts { hint("Change", "dpad.fill") }
                    if canGoBack { hint("Back", glyphs.back) }
                    if scope.level == .window, focus.openSettings != nil { hint("Settings", glyphs.menu) }
                    if switches { hint("Console", glyphs.previous, glyphs.next) }
                }
                .font(.callout)
                .modifier(HintsBackground(level: scope.level))
                .opacity(shows ? 1 : 0)
                .transition(.opacity)
            }
        }
        .animation(.easeOut(duration: 0.2), value: shows)
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }

    /// The glyph a size up from its word, the button in a lighter tone than its mark.
    private func hint(_ title: String, _ symbols: String...) -> some View {
        HStack(spacing: Space.bond) {
            // Optical: a pair of glyphs (L1 R1) reads as one mark; 2 pt only keeps them from touching.
            HStack(spacing: 2) {
                ForEach(symbols, id: \.self) { Image(systemName: $0) }
            }
            .font(.title3)
            .symbolRenderingMode(.hierarchical)
            Text(title)
        }
    }
}

/// A glass bar floating over a window; a plain line along the bottom of a sheet.
private struct HintsBackground: ViewModifier {
    let level: PadScope.Level

    func body(content: Content) -> some View {
        switch level {
        case .window:
            content
                .padding(.horizontal, Space.inset)
                .padding(.vertical, Space.item)
                .glassEffect(.regular, in: .capsule)
                .padding(.bottom, Space.inset)
        case .sheet:
            content
                .foregroundStyle(.secondary)
                .padding(.bottom, Space.group)
        }
    }
}

#if os(iOS)
/// Hides the ring on any touch in the window. A UIKit recognizer that never claims the touch:
/// a SwiftUI tap gesture over a List, even a simultaneous one, takes the taps from its rows.
private struct TouchWatcher: UIViewRepresentable {
    func makeUIView(context: Context) -> View { View() }
    func updateUIView(_ view: View, context: Context) {}

    final class View: UIView {
        override func didMoveToWindow() {
            super.didMoveToWindow()
            guard let window, !(window.gestureRecognizers ?? []).contains(where: { $0.name == Self.name }) else { return }
            // On touch-down, not a recognized tap: a slow press or a swipe selects too, and
            // Settings' sidebar ignores the list's own selection while the ring is up.
            let tap = UILongPressGestureRecognizer(target: Self.self, action: #selector(Self.touched))
            tap.minimumPressDuration = 0
            tap.name = Self.name
            tap.cancelsTouchesInView = false
            tap.delaysTouchesBegan = false
            tap.delaysTouchesEnded = false
            tap.delegate = Self.never   // the recognizer holds its delegate weakly; this one lives on
            window.addGestureRecognizer(tap)
        }

        private static let name = "couchjet.pad-ring"

        @objc static func touched() { MainActor.assumeIsolated { PadFocus.shared.hideRing() } }

        private static let never = Bystander()
    }

    /// Lets every other recognizer in the window take the same touch.
    final class Bystander: NSObject, UIGestureRecognizerDelegate {
        func gestureRecognizer(_ g: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool { true }
    }
}
#endif
