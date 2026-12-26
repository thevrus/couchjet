import SwiftUI

struct ConsoleDetail: View {
    let console: Console
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Space.none) {
                // Picking another console brings its page up into focus; the backdrop stays put
                // and only shifts color, so the window reads as one surface.
                ZStack(alignment: .bottomLeading) {
                    Hero(console: console)
                        .id(console.id)
                        .transition(.rise(reduceMotion: reduceMotion))
                }
                .animation(Motion.swap, value: console.id)
                .containerRelativeFrame(.vertical) { height, _ in
                    max(360, height - Layout.connectionHeight)
                }
                // Side by side when they fit, stacked when the window is narrow.
                ViewThatFits(in: .horizontal) {
                    HStack(alignment: .top, spacing: Space.block) {
                        ConnectionSection(console: console)
                        ControllerSection()
                    }
                    VStack(alignment: .leading, spacing: Space.group) {
                        ConnectionSection(console: console)
                        ControllerSection()
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .opacity(console.isPaired || console.playsOverInternet ? 1 : 0)
                .accessibilityHidden(!(console.isPaired || console.playsOverInternet))
                // The hero's bottom padding (block) is the gap above this band.
                .gutter(.horizontal)
                .gutter(.bottom)
            }
        }
        .scrollEdgeEffectHidden(true, for: .top)
        #if os(macOS)
        .toolbarBackgroundVisibility(.hidden, for: .windowToolbar)
        #endif
        .background {
            Backdrop(palette: console.palette, key: console.id)
        }
    }
}

enum Layout {
    /// Height reserved under the hero so the Connection figures sit on the fold.
    static let connectionHeight: CGFloat = 120
}

private struct Hero: View {
    let console: Console
    @Environment(Library.self) private var library
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    /// Counts presses of the primary button, so its glyph answers each one.
    @State private var presses = 0
    /// What was picked in the actions sheet, run once it has closed so the next sheet can open.
    @State private var picked: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: Space.none) {
            Spacer(minLength: 0)
            Text(console.name)
                .heroTitle()
                .lineLimit(1)
                .minimumScaleFactor(0.6)
            // "Played 2 hours ago" goes stale on a window left open, so it is read again each minute.
            TimelineView(.everyMinute) { _ in
                Text(statusLine)
                    .font(.title3.weight(.medium))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .contentTransition(.opacity)
            }
            .padding(.top, Space.bond)

            GlassEffectContainer(spacing: Space.item) {
                HStack(spacing: Space.item) {
                    if console.remotePlayIsOff {
                        // Nothing to press until it is turned on at the console.
                        Text("Turn on Remote Play on the \(console.model.rawValue)")
                            .font(.title3.weight(.semibold))
                            .lineLimit(1)
                            .minimumScaleFactor(0.8)
                    } else {
                    Button {
                        if !reduceMotion { presses += 1 }
                        library.requestPlay(console.id)
                    } label: {
                        Label {
                            Text(primaryTitle)
                        } icon: {
                            Image(systemName: primarySymbol)
                                .symbolEffect(.bounce.byLayer, options: .nonRepeating, value: presses)
                        }
                            .font(.title3.weight(.semibold))
                            .foregroundStyle(.black)
                            .padding(.horizontal, Space.inset)
                            .frame(minWidth: 132)
                            // A new label replaces the old one outright; interpolating two strings
                            // of different widths inside a resizing capsule makes them overlap.
                            .id(primaryTitle)
                            .transaction { $0.animation = nil }
                    }
                    .animation(nil, value: primaryTitle)
                    .padTarget("play-\(console.id)", shape: .round, isDefault: true, isPrimary: true) {
                        if !reduceMotion { presses += 1 }
                        library.requestPlay(console.id)
                    }
                    .buttonStyle(.glassProminent)
                    .tint(.white)
                    .controlSize(.extraLarge)
                    .keyboardShortcut(.defaultAction)
                    }

                    Menu {
                        ConsoleActions(console: console, includesFirstSetUp: false)
                    } label: {
                        Image(systemName: "ellipsis")
                            .font(.title3.weight(.semibold))
                            .frame(width: 22, height: 22)
                    }
                    .menuStyle(.button)
                    .menuIndicator(.hidden)
                    .buttonStyle(.glass)
                    .buttonBorderShape(.circle)
                    .controlSize(.extraLarge)
                    .padTarget("more-\(console.id)", shape: .round) { library.actionsTarget = console }
                    .help("More")
                    .accessibilityLabel("More actions")
                }
            }
            .padding(.top, Space.group)

            if library.offersSignIn(for: console) {
                SignInOffer()
                    .padding(.top, Space.inset)
                    .transition(.opacity)
            } else {
                Text(hint)
                    .font(.callout)
                    .frame(maxWidth: 420, alignment: .leading)
                    .foregroundStyle(.secondary)
                    .padding(.top, Space.inset)
                    .opacity(hint.isEmpty ? 0 : 1)
                #if os(iOS)
                // The hint says to search again, and the iPad has no menu bar to do it from.
                if hintSaysSearchAgain {
                    Button("Search Again") { Task { await library.scan() } }
                        .buttonStyle(.borderless)
                        .font(.callout.weight(.medium))
                        .padTarget("hint-search", shape: .rect) { Task { await library.scan() } }
                        .disabled(library.isScanning)
                        .padding(.top, Space.bond)
                }
                #endif
            }
        }
        .gutter(.horizontal)
        .padding(.bottom, Space.region)
        .frame(maxWidth: .infinity, alignment: .leading)
        // In the library, so L1 and R1 can't change the console under it.
        .sheet(item: Bindable(library).actionsTarget, onDismiss: {
            picked?()
            picked = nil
        }) {
            ActionsSheet(console: $0) { picked = $0 }
        }
    }

    /// A session already open for this console, in its own window.
    private var live: StreamControls? { library.liveStream(console.id) }

    /// The status, plus when you last played if there is a picture of it and no session is open.
    private var statusLine: String {
        let status = library.statusLine(console)
        guard live == nil, let played = library.lastFrames.frame(for: console.id)?.playedAt else { return status }
        let ago = Date.now.timeIntervalSince(played) < 60
            ? "just now"
            : played.formatted(.relative(presentation: .named, unitsStyle: .wide))
        return "\(status) · Played \(ago)"
    }

    private var primaryTitle: String {
        if let live { return live.isPlaying ? "Return to Game" : "Show Window" }
        if console.playsOverInternet { return "Play" }
        if !console.isPaired { return "Set Up" }
        switch console.state {
        case .resting: return "Wake and Play"
        case .unreachable: return "Try to Connect"
        case .ready: return "Play"
        }
    }

    private var primarySymbol: String {
        console.isPaired || console.playsOverInternet ? "play.fill" : "arrow.right"
    }

    private var hint: String {
        if live != nil { return "" }
        if console.remotePlayIsOff {
            let steps = EngineError.remotePlayOff(console.name, console.model).errorDescription ?? ""
            return "\(steps) Then search again."
        }
        // Over the internet needs no setup, and the status and the connection row already say so.
        if console.playsOverInternet { return "" }
        if let vpn = VPN.notice(vpnOn: VPN.shared.isOn, situation: VPN.situation(of: console)) { return vpn }
        if console.isPaired { return "" }
        // What setup takes, before it starts: the code is on the TV, so the console has to be on.
        return Pairing.accountID == nil
            ? "One-time setup: sign in to PlayStation Network, then type a code from your TV. After that, \(Self.oneStep)."
            : "A one-time step: you’ll type a code from your TV. After that, \(Self.oneStep)."
    }

    #if os(iOS)
    private static let oneStep = "you’re one press from playing"
    #else
    private static let oneStep = "it’s one click"
    #endif

    /// The hint ends with "search again" for a console that has Remote Play off, or a VPN hiding it.
    private var hintSaysSearchAgain: Bool { hint.localizedCaseInsensitiveContains("search again") }
}

/// Under a set-up console that doesn't answer, when no PlayStation Network sign-in is kept: the
/// one thing that would let it play from here. Said once; "Not Now" keeps it away.
private struct SignInOffer: View {
    @Environment(Library.self) private var library

    var body: some View {
        VStack(alignment: .leading, spacing: Space.related) {
            Text("Away from home? Sign in to PlayStation Network to play over the internet.")
                .font(.callout)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            HStack(spacing: Space.item) {
                Button("Sign In…") { library.isSigningIn = true }
                    .padTarget("offer-signIn", shape: .rect) { library.isSigningIn = true }
                Button("Not Now") { withAnimation(.smooth) { library.dismissSignInOffer() } }
                    .padTarget("offer-notNow", shape: .rect) { withAnimation(.smooth) { library.dismissSignInOffer() } }
                    .foregroundStyle(.secondary)
            }
            .buttonStyle(.borderless)
            .font(.callout.weight(.medium))
        }
        .frame(maxWidth: 420, alignment: .leading)
    }
}

/// The "…" menu's actions as buttons the pad can reach: Cross picks, Circle closes.
private struct ActionsSheet: View {
    let console: Console
    /// Hands the chosen action back to run after the sheet closes.
    let pick: (@escaping () -> Void) -> Void
    @Environment(Library.self) private var library
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: Space.none) {
            Text(console.name)
                .font(.title2.weight(.bold))
                .lineLimit(2)
            VStack(spacing: Space.related) {
                if library.canPlayOverInternet(console) {
                    choice("Play Over the Internet", id: "internet") { library.requestPlayOverInternet(console.id) }
                }
                if console.isPaired {
                    choice("Set Up Again…", id: "setUp", isDefault: true) { library.pairingTarget = console }
                }
                choice("Add PlayStation…", id: "add", isDefault: !console.isPaired) { library.isAddingConsole = true }
                choice("Remove from List", id: "remove", role: .destructive) { library.remove(console.id) }
                    .disabled(!library.canRemove(console.id))
                // Set apart, as in a system action sheet: leaving isn't one of the actions.
                choice("Cancel", id: "cancel", role: .cancel) {}
                    .padding(.top, Space.item)
            }
            #if os(iOS)
            // Real buttons, big enough for a finger: plain iOS buttons are bare text links.
            .buttonStyle(.bordered)
            .buttonBorderShape(.capsule)
            .controlSize(.extraLarge)
            .font(.body.weight(.semibold))
            #else
            .controlSize(.large)
            #endif
            .padding(.top, Space.group)
        }
        .padding(Space.group)
        #if os(iOS)
        .frame(idealWidth: 400, maxWidth: 400)
        // The sheet hugs the choices instead of a tall, mostly empty iPad sheet.
        .presentationSizing(.fitted)
        #else
        .frame(width: 340)
        #endif
        .padFocusScope(.sheet) { dismiss() }
    }

    private func choice(
        _ title: String, id: String, role: ButtonRole? = nil, isDefault: Bool = false, action: @escaping () -> Void
    ) -> some View {
        let run = {
            pick(action)
            dismiss()
        }
        return Button(role: role, action: run) {
            ChoiceLabel(title: title, isDestructive: role == .destructive)
        }
        .padTarget(id, isDefault: isDefault, action: run)
        .keyboardShortcut(role == .cancel ? .cancelAction : nil)
    }
}

/// Red names the one action that takes something away, as in a system dialog; greyed like
/// the rest when it can't be used.
private struct ChoiceLabel: View {
    let title: String
    let isDestructive: Bool
    @Environment(\.isEnabled) private var isEnabled

    var body: some View {
        // Hierarchical primary follows the button, so a disabled one still greys out.
        Text(title)
            .foregroundStyle(isDestructive && isEnabled ? AnyShapeStyle(.red) : AnyShapeStyle(HierarchicalShapeStyle.primary))
            .frame(maxWidth: .infinity)
    }
}

private struct ConnectionSection: View {
    let console: Console
    @Environment(Library.self) private var library

    var body: some View {
        let checking = library.testing.contains(console.id) && verdict == nil
        let fix = verdict?.fixAdvice
        // On the headline's baseline, so the icon sits the same with one line of text or two.
        HStack(alignment: .firstTextBaseline, spacing: Space.item) {
            Image(systemName: console.playsOverInternet ? "globe" : console.state == .unreachable ? "wifi.slash" : "wifi",
                  variableValue: verdict?.quality.bars ?? console.link?.bars ?? 0)
                .font(.title3.weight(.semibold))
                .symbolEffect(.variableColor.iterative, isActive: checking)
                .frame(width: 28)
                .accessibilityHidden(true)
            let details = VStack(alignment: .leading, spacing: Space.bond) {
                Text(headline)
                    .font(.headline)
                    .contentTransition(.opacity)
                if !checking, let explanation = explanation(fix: fix) {
                    Text(explanation).foregroundStyle(.secondary)
                }
                if let game = library.lastGames[console.id] {
                    Text("Last game: \(game.line)")
                        .foregroundStyle(.secondary)
                        .monospacedDigit()
                    // The verdict's fix is already the line above.
                    if let cause = game.cause, cause != fix {
                        Text(cause).foregroundStyle(.secondary)
                    }
                }
            }
            .accessibilityElement(children: .combine)
            #if os(macOS)
            // The advice only where the row doesn't already show it.
            details.help(verdict.map { fix == nil ? $0.advice : "" } ?? console.link?.technical ?? "")
            #else
            // A touch tooltip is one clipped line at the screen's top, and a tap is no hover.
            details
            #endif
        }
        .foregroundStyle(console.state == .unreachable && !console.playsOverInternet ? .secondary : .primary)
        .animation(.smooth, value: checking)
        .task(id: [console.id, "\(console.isPaired)", "\(console.state)"]) {
            if console.link == nil, console.state != .unreachable, console.isPaired {
                await library.testConnection(console.id)
            }
        }
    }

    private var headline: String {
        if let verdict { return verdict.quality.headline }
        if console.remotePlayIsOff { return "Remote Play is off" }
        if console.playsOverInternet { return "Over the internet" }
        if console.state == .unreachable { return "Can’t reach it right now" }
        if !console.isPaired { return "Set up to check the connection" }
        if !library.testing.contains(console.id), let link = console.link { return link.headline }
        return "Checking connection…"
    }

    private func explanation(fix: String?) -> String? {
        if verdict != nil { return fix ?? "Checked the last time you played." }
        if console.remotePlayIsOff { return nil }
        if console.playsOverInternet { return "Through PlayStation Network. Expect a little more delay than at home." }
        return console.state == .unreachable ? nil : console.link?.explanation
    }

    /// What the engine measured on this console's latest stream; it outranks the quick check.
    private var verdict: NetCheck? {
        console.state == .unreachable || !console.isPaired ? nil : library.verdicts[console.id]
    }
}

private extension NetCheck {
    /// The quick check's scale, so the page shows one set of words and bars.
    var quality: LinkInfo.Quality {
        switch grade {
        case .great: .excellent
        case .ok: .good
        case .poor: .weak
        }
    }

    /// The engine's one fix, when it has one; a great or plainly good verdict has nothing to fix.
    var fixAdvice: String? {
        fix == .nothing ? nil : advice
    }
}

/// The pad that drives the console, built like the connection row beside it.
private struct ControllerSection: View {
    @Environment(Controllers.self) private var controllers

    var body: some View {
        let pad = controllers.pads.first
        HStack(alignment: .firstTextBaseline, spacing: Space.item) {
            Image(systemName: pad == nil ? "gamecontroller" : "gamecontroller.fill")
                .font(.title3.weight(.semibold))
                .frame(width: 28)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: Space.bond) {
                Text(headline(pad))
                    .font(.headline)
                    .contentTransition(.opacity)
                detail(pad)
            }
            .accessibilityElement(children: .combine)
        }
        .foregroundStyle(pad == nil ? .secondary : .primary)
        .animation(.smooth, value: pad)
    }

    private func headline(_ pad: Controllers.Pad?) -> String {
        guard let pad else { return "No controller" }
        return pad.name.hasSuffix(" Wireless Controller") ? String(pad.name.dropLast(" Wireless Controller".count)) : pad.name
    }

    @ViewBuilder
    private func detail(_ pad: Controllers.Pad?) -> some View {
        if let pad {
            if let level = pad.battery {
                battery(level, charging: pad.charging)
            } else if pad.charging {
                Text("Charging").foregroundStyle(.secondary)
            } else {
                Text("Ready").foregroundStyle(.secondary)
            }
        } else {
            Text("Turn it on before you play.").foregroundStyle(.secondary)
        }
    }

    /// The system's own way of saying it: the battery glyph beside the figure, and only the glyph
    /// turns red when the pad needs charging or new batteries.
    private func battery(_ level: Float, charging: Bool) -> some View {
        let percent = "\(Int((level * 100).rounded()))%"
        let low = BatteryGlyph.isLow(level: level, charging: charging)
        let state = charging ? "Charging" : low ? "Low battery" : nil
        return HStack(alignment: .firstTextBaseline, spacing: Space.bond) {
            Image(systemName: BatteryGlyph.name(level: level, charging: charging))
                .foregroundStyle(low ? AnyShapeStyle(.red) : AnyShapeStyle(.secondary))
                .contentTransition(.symbolEffect(.replace))
            Text(state.map { "\($0) · \(percent)" } ?? percent)
                .monospacedDigit()
                .foregroundStyle(.secondary)
                .contentTransition(.opacity)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(state.map { "\($0), \(percent)" } ?? "Battery \(percent)")
    }
}
