import SwiftUI

/// The mid-game overlay: live stream figures on a pane of glass and one short row of
/// controls, with the game left bright and running behind them. Esc, Resume or a click on the
/// game closes it.
struct QuickMenu: View {
    let consoleName: String
    let playingSince: Date?
    let stats: StreamStats
    /// "1920 × 1080 · H.265 · HDR"; nil until the console has said.
    let picture: String?
    /// The connection in plain words, as the stream bar says it.
    let status: String
    let pad: Controllers.Pad?
    /// nil when voice chat isn't part of this session.
    let micMuted: Bool?
    let soundMuted: Bool
    let quality: StreamQuality
    /// Whether this stream asked for HDR; nil when the console or this screen can't show it.
    let hdr: Bool?
    /// The sharper-picture setting; nil away from the built-in display and on HDR, where it does
    /// nothing.
    let sharpen: Bool?
    /// Smooths the stepped bands a compressed stream leaves in skies and shadows.
    let deband: Bool
    /// The finer filter for the picture's colour, for crisper coloured text and icons.
    let chroma: Bool
    /// "Smoother motion" (generated frames); nil where no display can show them.
    let smoothMotion: Bool?
    /// Holding Create and Options opens and closes this menu on the pad playing (`menuChordWorks`).
    let chordOpens: Bool
    /// The "Picture fit" setting, changed from here for the next frame.
    @Binding var fit: PictureFit
    let turningOff: Bool
    /// Why the console didn't turn off, shown in place of the connection line.
    let notice: String?
    let setQuality: @MainActor (StreamQuality) -> Void
    let setHDR: (Bool) -> Void
    let toggleSharpen: () -> Void
    let toggleDeband: () -> Void
    let toggleChroma: () -> Void
    let toggleSmoothMotion: () -> Void
    /// A short press of a console button (rp-proto BUTTON_* bit) for a player without a pad.
    let press: (UInt32) -> Void
    let toggleMic: () -> Void
    let toggleSound: () -> Void
    let resume: () -> Void
    let end: () -> Void
    let endAndRest: () -> Void

    @Environment(\.appearsActive) private var appearsActive
    #if os(macOS)
    @Environment(Controllers.self) private var controllers
    /// Read again by `Controllers` when the menu closes, so a change here takes effect on Resume.
    @AppStorage(SettingKey.keyboardMouse) private var keyboardMouse = false
    #endif
    var body: some View {
        ZStack {
            // No dimming: the picture is what the figures are about.
            Color.clear
                .contentShape(.rect)
                .onTapGesture(perform: resume)
                .ignoresSafeArea()
                .accessibilityHidden(true)

            VStack(spacing: Space.inset) {
                // A short window sheds the table, then the timing bar; the headline figures stay.
                HStack(alignment: .top, spacing: Space.inset) {
                    ViewThatFits(in: .vertical) {
                        readout(.full)
                        readout(.timing)
                        readout(.headline)
                    }
                    // Takes its 360 before the spacer and the key guide; narrower only when the window is.
                    .layoutPriority(1)
                    Spacer(minLength: 0)
                    #if os(macOS)
                    // Which key is which PS5 button, to match the game's own prompts. Dropped
                    // where it doesn't fit beside the figures.
                    if keyboardMouse {
                        ViewThatFits {
                            KeyGuide(map: controllers.buttonMap(for: .keyboardMouse))
                            Color.clear.frame(width: 0, height: 0)
                        }
                    }
                    #endif
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                // Words where they fit, symbols alone in a narrow window.
                ViewThatFits(in: .horizontal) {
                    controls.labelStyle(.titleAndIcon)
                    controls.labelStyle(.iconOnly)
                }
                // A near miss beside a button must not close the menu.
                .contentShape(.rect)
                .onTapGesture {}
            }
            .gutter()
        }
        .accessibilityElement(children: .contain)
        .accessibilityAddTraits(.isModal)
        .accessibilityLabel("Quick menu")
    }

    /// Every way to open and close this menu, where Resume says so.
    private var openKeys: String {
        #if os(macOS)
        var ways = ["⌘K", "F10"]
        #else
        var ways = ["⌘K"]
        #endif
        if chordOpens { ways.append("holding Create and Options") }
        return "Back to the game. \(ways.formatted(.list(type: .or))) opens and closes this menu."
    }

    /// PS, Create and Options as on the pad, for a player with only a mouse.
    private static let consoleButtons: [(title: String, symbol: String, bit: UInt32, help: String)] = [
        ("PS", "playstation.logo", Controllers.psBit, "Press the PS button on the console"),
        ("Create", "camera.viewfinder", Controllers.createBit, "Press Create to capture"),
        ("Options", "line.3.horizontal", Controllers.optionsBit, "Press Options"),
    ]

    private func readout(_ detail: StreamReadout.Detail) -> some View {
        StreamReadout(consoleName: consoleName, playingSince: playingSince, stats: stats, picture: picture,
                      status: notice ?? (turningOff ? "Turning off…" : status), failed: notice != nil, pad: pad,
                      detail: detail)
            // Clicks on the panel stay in the menu.
            .contentShape(.rect)
            .onTapGesture {}
    }

    /// Back to the game, what gets flipped mid-game, then one menu each for the picture, the
    /// pad's buttons and leaving. Settings that restart the stream sit a click deeper on purpose.
    private var controls: some View {
        GlassEffectContainer(spacing: Space.item) {
            HStack(spacing: Space.group) {
                Button(action: resume) {
                    // White with black ink, like Play on the console's page.
                    pill("Resume", symbol: "play.fill", ink: .black)
                }
                .buttonStyle(.plain)
                .glassEffect(.regular.tint(.white).interactive(), in: .capsule)
                .keyboardShortcut(.cancelAction)
                .help(openKeys)
                HStack(spacing: Space.item) {
                    if let micMuted {
                        Button(action: toggleMic) {
                            pill(micMuted ? "Mic Off" : "Mic On",
                                 symbol: micMuted ? "mic.slash.fill" : "mic.fill", widest: "Mic Off")
                        }
                        .glassPill()
                        .help(micMuted ? "Your party can’t hear you" : "Your party can hear you")
                    }
                    Button(action: toggleSound) {
                        pill(soundMuted ? "Sound Off" : "Sound On",
                             symbol: soundMuted ? "speaker.slash.fill" : "speaker.wave.2.fill",
                             widest: "Sound Off")
                    }
                    .glassPill()
                    .help(soundMuted ? "Game sound is muted" : "Game sound is playing")
                    #if os(macOS)
                    Button { keyboardMouse.toggle() } label: {
                        pill(keyboardMouse ? "Keyboard On" : "Keyboard Off", symbol: "keyboard",
                             widest: "Keyboard Off")
                    }
                    .glassPill()
                    .accessibilityLabel("Play with keyboard and mouse")
                    .accessibilityValue(keyboardMouse ? "On" : "Off")
                    .help(keyboardMouse
                          ? "Keys and the mouse play the game. Option-Command gives the pointer back."
                          : "Turn on to play with keys and the mouse")
                    #endif
                    glassMenu("Picture", symbol: "sparkles.tv") {
                        Picker("Quality", selection: Binding(get: { quality }, set: setQuality)) {
                            ForEach(StreamQuality.allCases, id: \.self) { Text($0.title).tag($0) }
                        }
                        .pickerStyle(.inline)
                        if let hdr {
                            Section {
                                Toggle("Brighter Colors (HDR)", isOn: Binding(get: { hdr }, set: { setHDR($0) }))
                            }
                        }
                        // These change the next frame: no restart, so they sit apart from HDR.
                        Section {
                            if let sharpen {
                                Toggle("Sharper Picture",
                                       isOn: Binding(get: { sharpen }, set: { _ in toggleSharpen() }))
                            }
                            Toggle("Smoother Skies and Shadows",
                                   isOn: Binding(get: { deband }, set: { _ in toggleDeband() }))
                            Toggle("Crisper Color Edges",
                                   isOn: Binding(get: { chroma }, set: { _ in toggleChroma() }))
                            if let smoothMotion {
                                Toggle("Smoother Motion",
                                       isOn: Binding(get: { smoothMotion }, set: { _ in toggleSmoothMotion() }))
                            }
                        }
                        Section {
                            Picker("Picture Fit", selection: $fit) {
                                ForEach(PictureFit.allCases) { Text($0.title).tag($0) }
                            }
                            .pickerStyle(.menu)
                        }
                    }
                    .accessibilityLabel("Picture, \(quality.title)\(hdr == true ? ", HDR" : "")")
                    .help("Changing quality or HDR pauses the picture for a few seconds. Your game keeps running.")
                    // The pad already has these; they're for a player with only a mouse.
                    if pad == nil {
                        glassMenu("Buttons", symbol: "gamecontroller.fill") {
                            ForEach(Self.consoleButtons, id: \.title) { b in
                                Button(b.title, systemImage: b.symbol) { press(b.bit) }
                                    .help(b.help)
                            }
                        }
                        .accessibilityLabel("Console buttons")
                        .help("Press PS, Create or Options on the console")
                    }
                }
                glassMenu("Stop", symbol: "stop.fill") {
                    Button("Stop Playing", systemImage: "xmark", action: end)
                    Button("Stop and Turn Off \(consoleName)", systemImage: "power", action: endAndRest)
                        .disabled(turningOff)
                }
                .help("Stop playing leaves the game running")
            }
            .lineLimit(1)
        }
        .fixedSize()
    }

    /// Every control in the row is this pill under hand-made glass. The system glass styles
    /// size a button and a menu differently, so none of them is used here. Every symbol gets the
    /// same slot, so icon-only pills match too; `widest` holds the width of a title that flips, so
    /// Sound On to Off doesn't shift the row.
    private func pill(_ title: String, symbol: String, ink: Color? = nil,
                      widest: String? = nil) -> some View {
        Label {
            ZStack {
                if let widest { Text(widest).hidden() }
                Text(title)
            }
        } icon: {
            Image(systemName: symbol).frame(width: 20)
        }
            // Dims with its neighbours when the window isn't active.
            .foregroundStyle(ink.map(AnyShapeStyle.init) ?? AnyShapeStyle(appearsActive ? .primary : .tertiary))
            .padding(.horizontal, Space.inset)
            #if os(iOS)
            .frame(minHeight: 44)
            #else
            .frame(height: 36)
            #endif
            .contentShape(.capsule)
    }

    private func glassMenu(_ title: String, symbol: String,
                           @ViewBuilder items: () -> some View) -> some View {
        Menu(content: items) { pill(title, symbol: symbol) }
            .menuStyle(.button)
            .menuIndicator(.hidden)
            .fixedSize()
            .glassPill()
    }
}

private extension View {
    func glassPill() -> some View {
        buttonStyle(.plain).glassEffect(.regular.interactive(), in: .capsule)
    }
}

/// Everything the engine measures, over the live picture. A dash until the first report lands,
/// so a zero never passes for a reading.
private struct StreamReadout: View {
    /// How much fits the window's height.
    enum Detail { case headline, timing, full }

    let consoleName: String
    let playingSince: Date?
    let stats: StreamStats
    let picture: String?
    let status: String
    /// The status line is reporting something that went wrong.
    let failed: Bool
    let pad: Controllers.Pad?
    let detail: Detail

    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorSchemeContrast) private var contrast
    @ScaledMetric(relativeTo: .title) private var headlineSize: CGFloat = 30

    /// Brighter than the system's secondary, which washes out over a bright scene.
    private var labelInk: Color { contrast == .increased ? .white : .white.opacity(0.72) }
    /// The cards sit `inset` inside the panel and round concentrically with it; all text,
    /// carded or not, starts on the same line.
    private static let radius: CGFloat = 28
    private static let inset = Space.inset
    /// The legend's color dot.
    private static let dot: CGFloat = 7
    private static let cardShape = RoundedRectangle(cornerRadius: radius - inset, style: .continuous)
    private static let panelShape = RoundedRectangle(cornerRadius: radius, style: .continuous)

    private var measured: Bool { stats.fps > 0 && stats.rttMs.isFinite }

    var body: some View {
        let content = VStack(alignment: .leading, spacing: Space.none) {
            header
                .padding(.horizontal, Self.inset)
                .padding(.top, Space.bond)

            // The three figures worth reading from the couch.
            HStack(alignment: .top, spacing: Space.item) {
                headline("Frame rate", "\(stats.fps)", "fps")
                // The engine reports an unknown round trip as 0.
                headline("Delay", stats.rttMs > 0 ? number(stats.rttMs, 0) : "–", "ms")
                headline("Data", number(stats.mbps, 1), "Mbps")
            }
            .padding(.horizontal, Self.inset)
            .padding(.vertical, Space.inset)

            if detail != .headline {
                card { timing }
            }
            if detail == .full {
                card { table }
                    .padding(.top, Space.item)
            }
        }
        .monospacedDigit()
        .foregroundStyle(.white)
        .padding(Self.inset)
        .frame(maxWidth: 360, alignment: .leading)

        // Glass over the game, solid when the Mac asks for less transparency.
        if reduceTransparency {
            content.background(Color(white: 0.11), in: Self.panelShape)
        } else {
            // A light smoke tint keeps white text readable over a bright scene without
            // flattening the glass into a dark slab; the game still bends through the rim.
            // Dark set outside the glass, or only the text sees it and the glass stays light.
            content
                .glassEffect(.regular.tint(.black.opacity(0.18)), in: Self.panelShape)
                .environment(\.colorScheme, .dark)
        }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: Space.bond) {
            Text(consoleName)
                .font(.title2.weight(.semibold))
                .lineLimit(1)
            HStack(alignment: .firstTextBaseline, spacing: Space.bond) {
                if failed {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.yellow)
                        .accessibilityHidden(true)
                }
                Text(status)
                    .foregroundStyle(labelInk)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .font(.callout)
        }
    }

    /// The three measured stages of a frame, compared in one bar. No total: time spent waiting
    /// for the decoder isn't measured, so their sum would read low exactly when things lag.
    private var timing: some View {
        // One hue in three strengths: the order says which is which, left to right.
        let stages: [(name: String, ms: Double, ink: Color)] = [
            ("Receive", stats.receiveMs, .white),
            ("Prepare", stats.decodeMs, .white.opacity(contrast == .increased ? 0.85 : 0.6)),
            ("Display", stats.displayMs, .white.opacity(contrast == .increased ? 0.6 : 0.32)),
        ]
        let total = stages.reduce(0) { $0 + $1.ms }
        return VStack(alignment: .leading, spacing: Space.item) {
            Text("Time spent on each frame").foregroundStyle(labelInk)
            GeometryReader { geo in
                // A hairline between the segments, not a gap between elements.
                let gap: CGFloat = 2
                let room = geo.size.width - gap * CGFloat(stages.count - 1)
                HStack(spacing: gap) {
                    if measured, total > 0 {
                        ForEach(stages, id: \.name) { stage in
                            stage.ink.frame(width: max(0, room * stage.ms / total))
                        }
                    }
                }
                .frame(width: geo.size.width, height: geo.size.height, alignment: .leading)
                .background(.white.opacity(0.12))
                .clipShape(.capsule)
            }
            .frame(height: 6)
            .accessibilityHidden(true)
            HStack(alignment: .top, spacing: Space.item) {
                ForEach(stages, id: \.name) { stage in
                    VStack(alignment: .leading, spacing: Space.bond) {
                        HStack(spacing: Space.bond) {
                            Circle().fill(stage.ink).frame(width: Self.dot, height: Self.dot)
                            Text(stage.name).foregroundStyle(labelInk)
                        }
                        // Under the name, past the dot.
                        Text(milliseconds(stage.ms)).padding(.leading, Self.dot + Space.bond)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .accessibilityElement(children: .combine)
                }
            }
        }
    }

    private var table: some View {
        VStack(spacing: Space.item) {
            row("Picture", picture ?? "–")
            row("Sent by console", measured ? "\(stats.fpsNet) fps" : "–")
            if measured, stats.fpsGenerated > 0 {
                row("Made smoother", "\(stats.fpsGenerated) fps")
            }
            row("Data lost", measured ? "\(number(stats.lossPct, 1))%" : "–")
            row("Frames not shown", measured ? stats.framesDropped.formatted() : "–")
            row("Lost on network", measured ? stats.framesLostNetwork.formatted() : "–")
            row("Arrived late", measured ? stats.framesLate.formatted() : "–")
            row("Dropped at display", measured ? stats.framesDroppedDisplay.formatted() : "–")
            if let pad, let level = pad.battery {
                LabeledRow("Controller") {
                    HStack(spacing: Space.bond) {
                        Image(systemName: BatteryGlyph.name(level: level, charging: pad.charging))
                            .foregroundStyle(BatteryGlyph.isLow(level: level, charging: pad.charging) ? .red : .white)
                            .accessibilityHidden(true)
                        Text(level.formatted(.percent.precision(.fractionLength(0)))
                            + (pad.charging ? ", charging" : ""))
                    }
                }
            }
            if let playingSince {
                LabeledRow("Playing for") {
                    // A timer takes all the width offered, so it has to be told which side to sit on.
                    Text(playingSince, style: .timer).multilineTextAlignment(.trailing)
                }
            }
        }
    }

    private func card(@ViewBuilder _ content: () -> some View) -> some View {
        content()
            .font(.callout)
            .padding(Self.inset)
            .background(.white.opacity(0.06), in: Self.cardShape)
            // Light catches the card's top lip and fades down its sides, so the edge reads
            // as a pressed-in surface of the glass rather than a drawn outline.
            .overlay {
                Self.cardShape.strokeBorder(
                    LinearGradient(
                        colors: [.white.opacity(0.22), .white.opacity(0.04), .white.opacity(0.08)],
                        startPoint: .top, endPoint: .bottom),
                    lineWidth: 0.75)
            }
    }

    private func headline(_ label: String, _ value: String, _ unit: String) -> some View {
        VStack(alignment: .leading, spacing: Space.none) {
            Text(label)
                .font(.callout)
                .foregroundStyle(labelInk)
            HStack(alignment: .firstTextBaseline, spacing: Space.bond) {
                Text(measured ? value : "–")
                    .font(.system(size: headlineSize, weight: .semibold, design: .rounded))
                Text(unit)
                    .font(.system(.callout, design: .rounded, weight: .medium))
                    .foregroundStyle(labelInk)
            }
            .lineLimit(1)
            .minimumScaleFactor(0.7)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    private func row(_ label: String, _ value: String) -> some View {
        LabeledRow(label) { Text(value) }
    }

    private func number(_ value: Double, _ places: Int) -> String {
        value.formatted(.number.precision(.fractionLength(places)))
    }

    private func milliseconds(_ value: Double) -> String {
        measured ? "\(number(value, 1)) ms" : "–"
    }

    /// Name on the left, reading on the right.
    private struct LabeledRow<Value: View>: View {
        let label: String
        let value: Value
        @Environment(\.colorSchemeContrast) private var contrast

        init(_ label: String, @ViewBuilder value: () -> Value) {
            self.label = label
            self.value = value()
        }

        var body: some View {
            HStack(spacing: Space.item) {
                Text(label).foregroundStyle(contrast == .increased ? Color.white : Color.white.opacity(0.72))
                value
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .trailing)
            }
            .accessibilityElement(children: .combine)
        }
    }
}

#if os(macOS)
/// The keyboard and mouse layout as the game asks for it: each PS5 button the player's map
/// sends, with the keys and clicks that press it. Games show PS5 prompts ("press Square"), so
/// the button leads and the key follows.
private struct KeyGuide: View {
    let map: ButtonMap

    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorSchemeContrast) private var contrast

    private var labelInk: Color { contrast == .increased ? .white : .white.opacity(0.72) }
    private static let panelShape = RoundedRectangle(cornerRadius: 28, style: .continuous)

    struct Row: Hashable {
        let button: String
        let symbol: String?
        let inputs: String
    }

    /// Stick directions fold into one Move row; buttons nothing presses are left out.
    static func rows(for map: ButtonMap) -> [Row] {
        func inputs(for target: PSButton) -> [String] {
            KeyboardKey.allCases.filter { map[.key($0)] == target }.map(\.title)
                + MouseButton.allCases.filter { map[.mouse($0)] == target }.map(\.title)
        }
        var rows: [Row] = []
        let move = [PSButton.stickUp, .stickLeft, .stickDown, .stickRight].flatMap(inputs)
        if !move.isEmpty { rows.append(Row(button: "Move", symbol: nil, inputs: move.joined(separator: " "))) }
        rows.append(Row(button: "Look", symbol: nil, inputs: "Mouse"))
        for target in PSButton.allCases {
            switch target {
            case .off, .stickUp, .stickDown, .stickLeft, .stickRight: continue
            default: break
            }
            let keys = inputs(for: target)
            guard !keys.isEmpty else { continue }
            rows.append(Row(button: target.title, symbol: symbol(target), inputs: keys.joined(separator: ", ")))
        }
        return rows
    }

    /// The face buttons wear their shape, as the game's prompts do.
    private static func symbol(_ button: PSButton) -> String? {
        switch button {
        case .cross: "xmark"
        case .circle: "circle"
        case .square: "square"
        case .triangle: "triangle"
        default: nil
        }
    }

    var body: some View {
        let content = VStack(alignment: .leading, spacing: Space.related) {
            VStack(alignment: .leading, spacing: Space.bond) {
                Text("Keys")
                    .font(.title2.weight(.semibold))
                Text("Change them in Settings › Buttons")
                    .font(.subheadline)
                    .foregroundStyle(labelInk)
            }
            Grid(alignment: .leading, horizontalSpacing: Space.related, verticalSpacing: Space.bond) {
                ForEach(Self.rows(for: map), id: \.self) { row in
                    GridRow {
                        HStack(spacing: Space.bond) {
                            Image(systemName: row.symbol ?? "circle")
                                .font(.caption.weight(.bold))
                                .frame(width: 14)
                                .opacity(row.symbol == nil ? 0 : 1)
                                .accessibilityHidden(true)
                            Text(row.button)
                        }
                        .foregroundStyle(labelInk)
                        Text(row.inputs)
                            .fontWeight(.semibold)
                    }
                    .accessibilityElement(children: .combine)
                }
            }
            .font(.callout)
            Text("Option-Command gives the pointer back")
                .font(.subheadline)
                .foregroundStyle(labelInk)
        }
        .foregroundStyle(.white)
        .lineLimit(1)
        .padding(.horizontal, Space.group)
        // The heading's top lines up with the figures panel's (its padding plus the header's bond).
        .padding(.top, Space.inset + Space.bond)
        .padding(.bottom, Space.group)
        .fixedSize()
        // Same glass as the stream figures beside it.
        Group {
            if reduceTransparency {
                content.background(Color(white: 0.11), in: Self.panelShape)
            } else {
                content
                    .glassEffect(.regular.tint(.black.opacity(0.18)), in: Self.panelShape)
                    .environment(\.colorScheme, .dark)
            }
        }
        // Clicks on the panel stay in the menu.
        .contentShape(.rect)
        .onTapGesture {}
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Keys")
    }
}
#endif
