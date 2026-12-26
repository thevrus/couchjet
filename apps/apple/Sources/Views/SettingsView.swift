import AVFoundation
#if os(macOS)
import CoreWLAN
#endif
import Network
import SwiftUI

enum SettingKey {
    static let quality = "stream.quality"
    static let hdr = "stream.hdr"
    /// Sharpen the enlarged picture on the built-in display. Never applied to HDR.
    static let sharpen = "picture.sharpen"
    /// Enlarge the picture with MetalFX instead of plain smoothing. Never applied to HDR.
    static let upscale = "picture.upscale"
    /// Show a generated frame between every two real ones. Never applied to HDR.
    static let generatedFrames = "picture.generatedFrames"
    /// Smooth the stepped bands a compressed stream leaves in skies and shadows.
    static let deband = "picture.deband"
    /// Filter the picture's colour more finely, for crisper coloured text and icons.
    static let chroma = "picture.chroma"
    static let frameRate = "picture.frameRate"
    /// Ask for a fixed bitrate instead of the one the Picture setting picks.
    static let bitrateManual = "picture.bitrate.manual"
    /// The fixed bitrate in Mbps (`StreamBitrate`), used while `bitrateManual` is on.
    static let bitrateMbps = "picture.bitrate.mbps"
    /// How the 16:9 picture meets a screen of another shape (`PictureFit`).
    static let pictureFit = "picture.fit"
    static let haptics = "controls.haptics"
    /// How hard the controller shakes while Vibration is on (`VibrationStrength`).
    static let vibrationStrength = "controls.haptics.strength"
    static let adaptiveTriggers = "controls.adaptiveTriggers"
    static let microphone = "controls.microphone"
    /// Game sound on this Mac.
    static let soundMuted = "sound.muted"
    /// Game sound volume, 0...1.
    static let soundVolume = "sound.volume"
    /// A short sound on connect and on disconnect.
    static let chimes = "sound.start"
    /// Per-stick drift deadzones, 0...1 (0 = off). Set by the drift check.
    static let deadzoneLeft = "controls.deadzone.left"
    static let deadzoneRight = "controls.deadzone.right"
    /// Name of the controller those deadzones were measured on.
    static let deadzonePad = "controls.deadzone.pad"
    /// On-screen controls over the game while no controller is connected (iPad).
    static let touchControls = "controls.touch"
    /// Which symbols those controls wear: PlayStation or Xbox.
    static let touchGlyphs = "controls.touch.glyphs"
    /// A kind of controller's button remap (`ButtonMap`), only the buttons changed.
    static func buttonMap(_ kind: ControllerKind) -> String { "controls.buttons.\(kind.rawValue)" }
    /// Mac: in a game, keys and the mouse drive the console and the pointer is held (off by default).
    static let keyboardMouse = "controls.keyboardMouse"
    /// Mac: how far the right stick goes for a mouse movement, a multiplier (1 = standard).
    static let mouseSpeed = "controls.mouse.speed"
    /// iPad: say when a new version is out (UpdateNotice).
    static let updateChecks = "updates.check"
    /// iPad: when the update feed was last read, seconds since 1970.
    static let updateChecked = "updates.checked"
    /// iPad: the newest build the person said Not Now to.
    static let updateSkipped = "updates.skipped"
    /// Switching to another app keeps the game playing in a small window on top (Mac).
    static let pictureInPicture = "picture.pip"
}

/// The pages of Settings, listed down a sidebar the way System Settings lists its own.
enum SettingsPage: String, Hashable, CaseIterable {
    case account, picture, controller, buttons, sound, updates, help, licenses

    var title: String {
        switch self {
        case .account: "PlayStation Network"
        case .picture: "Picture"
        case .controller: "Controller"
        case .buttons: "Buttons"
        case .sound: "Sound"
        case .updates: "Software Update"
        case .help: "Help"
        case .licenses: "Licenses"
        }
    }

    var symbol: String {
        switch self {
        case .account: "playstation.logo"
        case .picture: "sparkles.tv.fill"
        case .controller: "gamecontroller.fill"
        case .buttons: "circle.grid.cross.fill"
        case .sound: "speaker.wave.2.fill"
        case .updates: "gear.badge"
        case .help: "questionmark"
        case .licenses: "doc.text.fill"
        }
    }

    /// The tile color behind the symbol, in System Settings' own hues.
    var tint: Color {
        switch self {
        case .account: .playStationBlue
        case .picture: .blue
        case .controller: .gray
        case .buttons: .orange
        case .sound: .red
        case .updates: .gray
        case .help: .gray
        case .licenses: .gray
        }
    }

    static let categories: [SettingsPage] = [.picture, .controller, .buttons, .sound]
}

extension Color {
    /// PlayStation's own blue (#0070D1).
    static let playStationBlue = Color(red: 0, green: 0x70 / 255, blue: 0xD1 / 255)
}

/// A sidebar for the account and each category, the chosen page beside it.
struct SettingsView: View {
    #if os(macOS)
    @State private var page: SettingsPage? = Self.lastPage
    /// Settings reopens on the page last used.
    private static let lastPageKey = "settings.page"
    private static var lastPage: SettingsPage {
        UserDefaults.standard.string(forKey: lastPageKey).flatMap(SettingsPage.init) ?? .picture
    }
    #else
    /// Nothing chosen on a narrow iPad sheet shows the list first, as the Settings app does.
    @State private var page: SettingsPage?
    @Environment(\.horizontalSizeClass) private var sizeClass
    #endif
    /// The page last open, for where the pad's ring starts after going back to the list on iPad.
    @State private var recent: SettingsPage?
    @AppStorage(Pairing.accountIDKey) private var accountID: String?
    @AppStorage(Pairing.onlineIDKey) private var onlineID: String?
    @Environment(\.dismiss) private var dismiss
    #if os(macOS)
    /// Settings' own window: what Close acts on, whichever window is key.
    @State private var window: PlatformWindow?
    @Environment(\.openWindow) private var openWindow
    #endif

    /// The list and a page side by side: always on the Mac; on iPad when the sheet is wide.
    private var showsBoth: Bool {
        #if os(macOS)
        true
        #else
        sizeClass == .regular
        #endif
    }

    var body: some View {
        NavigationSplitView {
            SettingsSidebar(page: $page, recent: recent, showsBoth: showsBoth,
                            isSignedIn: accountID != nil, onlineID: onlineID)
        } detail: {
            detail(page ?? .picture)
                .navigationTitle((page ?? .picture).title)
        }
        // Circle (B) closes Settings, as Escape or ⌘W would; on iPad it first goes back to the list.
        // A level above the library, so it keeps the pad as a sheet on iPad too.
        .padFocusScope(.sheet) {
            #if os(macOS)
            close()
            #else
            if !showsBoth, page != nil { page = nil } else { close() }
            #endif
        }
        #if os(iOS)
        .onAppear(perform: showPageBeside)
        .onChange(of: sizeClass, showPageBeside)
        #endif
        .onChange(of: page) { old, now in
            guard let now else {
                #if os(macOS)
                // ⌘-click can clear a list's selection; a page always shows on the Mac.
                page = old
                #endif
                return
            }
            recent = now
            #if os(macOS)
            UserDefaults.standard.set(now.rawValue, forKey: Self.lastPageKey)
            #endif
        }
        #if os(macOS)
        .background(WindowReader(window: $window))
        // Fixed width as System Settings has; the height is the person's, pages scroll.
        .frame(width: 720)
        .frame(minHeight: 440, idealHeight: 560)
        #endif
    }

    /// Brings the library window forward (opening it if it was closed), where setup sheets show.
    private func showLibrary() {
        #if os(macOS)
        openWindow(id: "library")
        #endif
    }

    private func close() {
        #if os(macOS)
        window?.performClose(nil)
        #else
        dismiss()
        #endif
    }

    @ViewBuilder
    private func detail(_ page: SettingsPage) -> some View {
        switch page {
        case .account: AccountPage(closeSettings: close, showLibrary: showLibrary)
        case .picture: PicturePage()
        case .controller: ControllerPage()
        case .buttons: ButtonsPage()
        case .sound: SoundPage()
        case .updates: UpdatesPage()
        case .help: HelpPage()
        case .licenses: LicensesPage()
        }
    }

    #if os(iOS)
    /// A wide sheet shows a page beside the list, so one is always chosen there.
    private func showPageBeside() {
        if showsBoth, page == nil { page = recent ?? .picture }
    }
    #endif
}

/// The account row and the categories. Rows the pad can reach are only those on screen: on a
/// narrow iPad sheet the list is hidden while a page is open, and hidden rows don't register.
private struct SettingsSidebar: View {
    @Binding var page: SettingsPage?
    let recent: SettingsPage?
    let showsBoth: Bool
    let isSignedIn: Bool
    let onlineID: String?
    @Environment(PadScope.self) private var pad: PadScope?
    /// On the Mac the list has keyboard focus while the pad is on its rows, so its selection is
    /// drawn in the accent color, as for the arrow keys (the library's sidebar does the same).
    /// Not on iPad, where a focused list also moves its selection on pad presses.
    @FocusState private var listFocused: Bool
    @State private var isSendingFeedback = false

    private func sendFeedback() { isSendingFeedback = true }

    /// On iPad the pad also moves UIKit's own focus in the list, and the list's selection
    /// follows that focus, a row behind or ahead of the pad's. While the pad is in use (the ring
    /// is up; a touch takes it down) only the pad picks the row, through `PageTarget`.
    private var selection: Binding<SettingsPage?> {
        #if os(iOS)
        Binding(get: { page }, set: { if !PadFocus.shared.showsRing { page = $0 } })
        #else
        $page
        #endif
    }

    var body: some View {
        List(selection: selection) {
            Section {
                AccountRow(isSignedIn: isSignedIn, onlineID: onlineID)
                    .modifier(target(.account))
                    // Outside the pad target's `.id`, which hides a tag from the List's selection.
                    .tag(SettingsPage.account)
            }
            Section {
                ForEach(SettingsPage.categories, id: \.self) { item in
                    Label {
                        Text(item.title)
                    } icon: {
                        SettingsIcon(page: item)
                    }
                    .modifier(target(item))
                    .tag(item)
                }
            }
            Section {
                ForEach([SettingsPage.updates, .help, .licenses], id: \.self) { item in
                    Label {
                        Text(item.title)
                    } icon: {
                        SettingsIcon(page: item)
                    }
                    // After the pad target, whose .id would otherwise hide the tag from the List.
                    .modifier(target(item))
                    .tag(item)
                }
            }
            Section {
                // An action, not a page: opens a sheet and leaves the selection alone.
                Button(action: sendFeedback) {
                    // A bare glyph, not a tile: an action, set apart from the pages.
                    Label("Send Feedback", systemImage: "bubble.left")
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .contentShape(.rect)
                }
                .buttonStyle(.plain)
                // The sidebar tints its icons with the accent color and ignores
                // `foregroundStyle`. Grey, as the tiles of the rows above.
                .listItemTint(.monochrome)
                .modifier(FeedbackTarget(reachable: showsBoth || page == nil, action: sendFeedback))
            }
        }
        .sheet(isPresented: $isSendingFeedback) { FeedbackSheet() }
        #if os(macOS)
        .focused($listFocused)
        // Only for pad moves: a click on a row moves the focus too, and keeps the list's focus.
        .onChange(of: pad?.focus) { padMoved() }
        .onChange(of: PadFocus.shared.showsRing) { padMoved() }
        .navigationSplitViewColumnWidth(220)
        // Always shown, as in System Settings.
        .toolbar(removing: .sidebarToggle)
        #else
        .navigationTitle("Settings")
        #endif
    }

    private func target(_ item: SettingsPage) -> PageTarget {
        PageTarget(
            item: item, reachable: showsBoth || page == nil, followsFocus: showsBoth,
            isDefault: (page ?? recent) == item, isSelected: page == item) { page = item }
    }

    #if os(macOS)
    private func padMoved() {
        guard PadFocus.shared.showsRing, showsBoth, let id = pad?.focus else { return }
        listFocused = id.hasPrefix("page.")
    }
    #endif
}

/// A sidebar row for the pad. Beside a page the selection is the focus, as with the arrow keys:
/// the row's own highlight marks it and the page follows. On a narrow iPad sheet the ring marks
/// it and Cross opens the page.
private struct PageTarget: ViewModifier {
    let item: SettingsPage
    let reachable: Bool
    let followsFocus: Bool
    let isDefault: Bool
    let isSelected: Bool
    let open: () -> Void

    func body(content: Content) -> some View {
        if reachable {
            content.padTarget(
                "page.\(item)", shape: followsFocus ? .selection : .rect, isDefault: isDefault,
                group: "pages", isSelected: isSelected, onFocus: followsFocus ? open : nil, action: open)
        } else {
            content
        }
    }
}

/// The Send Feedback row for the pad, reachable only while the list is on screen, as `PageTarget`.
private struct FeedbackTarget: ViewModifier {
    let reachable: Bool
    let action: () -> Void

    func body(content: Content) -> some View {
        if reachable {
            content.padTarget("sendFeedback", shape: .rect, group: "pages", action: action)
        } else {
            content
        }
    }
}

/// A white symbol on a colored rounded square, as each System Settings category has.
private struct SettingsIcon: View {
    let page: SettingsPage
    var size: CGFloat = 22

    var body: some View {
        let tile = RoundedRectangle(cornerRadius: size * 0.27, style: .continuous)
        // Fitted to a box inside the tile, so wide symbols (the controller) keep a margin too.
        Image(systemName: page.symbol)
            .resizable()
            .scaledToFit()
            .fontWeight(.medium)
            .foregroundStyle(.white)
            .frame(width: size * 0.62, height: size * 0.62)
            .frame(width: size, height: size)
            .background(page.tint.gradient, in: tile)
            // A faint light rim, so a blue tile stays a tile on the blue selection.
            .overlay(tile.strokeBorder(.white.opacity(0.22), lineWidth: 0.5))
            .accessibilityHidden(true)
    }
}

/// The PlayStation mark on a round PlayStation-blue badge; stands where System Settings puts
/// the account picture.
private struct AccountBadge: View {
    var size: CGFloat

    var body: some View {
        Image(systemName: "playstation.logo")
            .font(.system(size: size * 0.42, weight: .semibold))
            .foregroundStyle(.white)
            .frame(width: size, height: size)
            .background(Color.playStationBlue.gradient, in: .circle)
            .accessibilityHidden(true)
    }
}

/// The top row of the sidebar, as the Apple Account row is in System Settings.
private struct AccountRow: View {
    let isSignedIn: Bool
    let onlineID: String?

    var body: some View {
        HStack(spacing: Space.bond) {
            AccountBadge(size: 34)
            VStack(alignment: .leading, spacing: Space.bond) {
                Text(isSignedIn ? onlineID ?? "PlayStation Network" : "Sign In")
                    .font(.headline)
                    .lineLimit(1)
                Text(isSignedIn ? (onlineID == nil ? "Signed in" : "PlayStation Network") : "with PlayStation Network")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, Space.bond)
        .accessibilityElement(children: .combine)
    }
}

/// The PSN sign-in, and the consoles already set up on this device.
private struct AccountPage: View {
    /// Closes the Settings window or sheet.
    let closeSettings: () -> Void
    /// Brings the library window forward on the Mac; nothing on iPad, where it's under the sheet.
    let showLibrary: () -> Void
    @AppStorage(Pairing.accountIDKey) private var accountID: String?
    @AppStorage(Pairing.onlineIDKey) private var onlineID: String?
    @Environment(Library.self) private var library
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var sizeClass
    #endif
    @State private var isSigningIn = false

    private var isSignedIn: Bool { accountID != nil }
    private var paired: [Console] { library.consoles.filter(\.isPaired) }

    /// The ring starts on Sign In only where the page has the window to itself (a narrow iPad
    /// sheet); beside the list, it starts on the list's row.
    private var ringStartsHere: Bool {
        #if os(macOS)
        false
        #else
        sizeClass == .compact
        #endif
    }

    var body: some View {
        Form {
            Section {
                VStack(spacing: Space.item) {
                    AccountBadge(size: 64)
                    Text(isSignedIn ? onlineID ?? "PlayStation Network" : "PlayStation Network")
                        .font(.title2.bold())
                        .lineLimit(1)
                        .minimumScaleFactor(0.7)
                    Text(isSignedIn
                         ? "Signed in to PlayStation Network. Couchjet uses your account to set up a PlayStation on this \(ThisDevice.name)."
                         : "Sign in to set up a PlayStation on this \(ThisDevice.name). Your password goes to Sony, not to Couchjet.")
                        .multilineTextAlignment(.center)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    if !isSignedIn {
                        Button("Sign In…", action: signIn)
                            .buttonStyle(.glassProminent)
                            .controlSize(.large)
                            .padTarget("signIn", isDefault: ringStartsHere, action: signIn)
                            .padding(.top, Space.bond)
                    } else if onlineID == nil {
                        // A sign-in from before the name was kept. Nothing else can fetch it:
                        // the sign-in keeps no token to ask Sony with.
                        Text("Sign in again once to show your PlayStation Network name here.")
                            .font(.callout)
                            .foregroundStyle(.secondary)
                        Button("Sign In Again…", action: signIn)
                            .buttonStyle(.glass)
                            .padTarget("signIn", isDefault: ringStartsHere, action: signIn)
                            .padding(.top, Space.bond)
                    }
                    if isSignedIn {
                        // Consoles already set up keep working; only play over the internet stops.
                        Button("Sign Out", role: .destructive, action: Pairing.signOut)
                            .buttonStyle(.glass)
                            .padTarget("signOut", action: Pairing.signOut)
                            .padding(.top, Space.bond)
                    }
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, Space.related)
            }
            Section {
                if paired.isEmpty {
                    Text("None yet. Set one up from the library.")
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(paired) { console in
                        ConsoleLine(console: console, leave: { leave(showingLibrary: $0, then: $1) })
                    }
                }
            } header: {
                Text("Set up on this \(ThisDevice.name)")
            }
            NetworkCheckSection()
        }
        .formStyle(.grouped)
        .sheet(isPresented: $isSigningIn) {
            PSNSignInSheet {}
        }
    }

    private func signIn() { isSigningIn = true }

    /// Closes Settings, then runs `action` where the game or the setup sheet can show: the
    /// Mac's library window, or the iPad library once the sheet has gone.
    private func leave(showingLibrary: Bool, then action: @escaping () -> Void) {
        #if os(macOS)
        closeSettings()
        // The setup sheet belongs to the library window, which may be closed or behind a game.
        if showingLibrary { showLibrary() }
        action()
        #else
        library.afterSettings = action
        closeSettings()
        #endif
    }
}

/// Asks two STUN servers how this network maps a connection (`checkNetwork`), and says in one
/// sentence whether internet play should get through. Touches no console and no PSN.
private struct NetworkCheckSection: View {
    @State private var isChecking = false
    @State private var result: String?

    var body: some View {
        Section {
            Button(isChecking ? "Checking…" : "Check Network for Internet Play", action: check)
                .disabled(isChecking)
                .padTarget("checkNetwork", action: check)
            if let result {
                Text(result)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func check() {
        guard !isChecking else { return }
        isChecking = true
        Task {
            let found = await Task.detached { checkNetwork() }.value
            result = Self.sentence(found)
            isChecking = false
        }
    }

    static func sentence(_ check: NetworkCheck) -> String {
        if check.mapping == .blocked {
            return "No answer came back. This network may block internet play, or it is offline."
        }
        if check.carrierNat {
            return "Internet play may not connect here. This network shares one internet address with other customers, as mobile data often does."
        }
        switch check.mapping {
        case .noNat, .endpointIndependent: return "This check found no problem on this network. Internet play also depends on your PS5's network, and some mobile networks still block it."
        case .endpointDependent: return "Internet play may not connect here. This network uses a different port for each connection, so the PS5 may not find this device."
        case .unknown, .blocked: return "The check could not finish. Try again in a moment."
        }
    }
}

/// A console set up on this device: Play takes you to it; Set Up Again and Remove are in its
/// context menu, as in the library.
private struct ConsoleLine: View {
    let console: Console
    let leave: (Bool, @escaping () -> Void) -> Void
    @Environment(Library.self) private var library

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: Space.bond) {
                Text(console.name)
                Text(library.statusLine(console))
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
            Spacer(minLength: Space.item)
            Button(library.liveStream(console.id) == nil ? "Play" : "Show Game", action: play)
                .padTarget("play-\(console.id)", shape: .button, action: play)
        }
        .contextMenu {
            Button("Set Up Again…") { leave(true) { library.pairingTarget = console } }
            Button("Remove from List", role: .destructive) { library.remove(console.id) }
                .disabled(!library.canRemove(console.id))
        }
    }

    private func play() {
        leave(false) { _ = library.requestPlay(console.id) }
    }
}

private struct PicturePage: View {
    @AppStorage(SettingKey.quality) private var quality = StreamQuality.auto
    @AppStorage(SettingKey.hdr) private var hdr = true
    @AppStorage(SettingKey.sharpen) private var sharpen = false
    @AppStorage(SettingKey.upscale) private var upscale = false
    @AppStorage(SettingKey.generatedFrames) private var generatedFrames = false
    @AppStorage(SettingKey.frameRate) private var frameRate = 60
    @AppStorage(SettingKey.bitrateManual) private var bitrateManual = false
    @AppStorage(SettingKey.bitrateMbps) private var bitrateMbps = StreamBitrate.defaultMbps
    @AppStorage(SettingKey.pictureFit) private var pictureFit = PictureFit.fit
    @AppStorage(SettingKey.pictureInPicture) private var pictureInPicture = false
    /// Read again whenever a display comes, goes or changes refresh rate.
    @State private var smoothMotion = GeneratedFramesReach.now

    /// The chosen Picture setting's use, upside and cost.
    private var qualityNote: String {
        switch quality {
        case .auto: "Picks what looks best on your screen. Good for most people."
        case .sharp: "The clearest picture. Needs strong Wi-Fi, or it may freeze or stutter."
        case .balanced: "Almost as clear, and more steady on ordinary Wi-Fi."
        case .light: "Blurrier, but keeps playing when Wi-Fi is weak or busy."
        }
    }

    /// What Bitrate does, and when it overrides the Picture setting's own bitrate.
    private var bitrateNote: String {
        guard bitrateManual else { return "Uses the bitrate of the Picture setting." }
        let overrides = quality == .sharp ? " It replaces the extra bitrate of Sharpest." : ""
        return "Asks for \(clampedMbps) Mbps whatever the Picture setting says, which still sets the size.\(overrides) A console sends less than it is asked, and a weak connection steps it down. Changes apply the next time you play."
    }

    private var clampedMbps: Int { min(max(bitrateMbps, StreamBitrate.minMbps), StreamBitrate.maxMbps) }

    /// The chosen fit's description. On iPad and iPhone, also how to zoom by hand.
    private var pictureFitNote: String {
        #if os(iOS)
        pictureFit.note + " Pinch to zoom in, double tap to zoom back out. Works while the on-screen controls are hidden."
        #else
        pictureFit.note
        #endif
    }

    /// Smoother motion's description, naming the displays it works on when some can't.
    private var smoothMotionNote: String {
        var note = "Turns 30 fps games into 60. Adds about 20 ms to what you press."
        if smoothMotion.partial {
            note += " Works while the game is on \(smoothMotion.displays.formatted(.list(type: .or)))."
        }
        return note
    }

    var body: some View {
        Form {
            Section {
                Picker(selection: $quality) {
                    Text("Automatic").tag(StreamQuality.auto)
                    Divider()
                    Text("Sharpest").tag(StreamQuality.sharp)
                    Text("Balanced").tag(StreamQuality.balanced)
                    Text("Smoothest on slow Wi-Fi").tag(StreamQuality.light)
                } label: {
                    // A second Text is the row's description, drawn smaller and dimmer.
                    Text("Picture")
                    Text(qualityNote)
                }
                .padChoice("quality", $quality, in: StreamQuality.allCases)
                Picker(selection: $frameRate) {
                    Text("60 frames a second").tag(60)
                    Text("30 frames a second").tag(30)
                } label: {
                    Text("Frame rate")
                    Text("60 looks smoother. Changes apply the next time you play.")
                }
                .padChoice("frameRate", $frameRate, in: [60, 30])
                Picker(selection: $bitrateManual) {
                    Text("Automatic").tag(false)
                    Text("Manual").tag(true)
                } label: {
                    Text("Bitrate")
                    Text(bitrateNote)
                }
                .padChoice("bitrate", $bitrateManual, in: [false, true])
                if bitrateManual {
                    Slider(
                        value: Binding(get: { Double(clampedMbps) }, set: { bitrateMbps = Int($0) }),
                        in: Double(StreamBitrate.minMbps)...Double(StreamBitrate.maxMbps), step: Double(StreamBitrate.stepMbps)
                    ) {
                        Text("Manual bitrate")
                    } minimumValueLabel: {
                        Text("\(StreamBitrate.minMbps)")
                    } maximumValueLabel: {
                        Text("\(StreamBitrate.maxMbps) Mbps")
                    }
                    .padTarget("bitrateMbps", adjust: {
                        bitrateMbps = min(max(clampedMbps + $0 * StreamBitrate.stepMbps, StreamBitrate.minMbps), StreamBitrate.maxMbps)
                    }) {}
                }
                Picker(selection: $pictureFit) {
                    ForEach(PictureFit.allCases) { Text($0.title).tag($0) }
                } label: {
                    Text("Picture fit")
                    Text(pictureFitNote)
                }
                .padChoice("pictureFit", $pictureFit, in: PictureFit.allCases)
            }
            Section {
                Toggle(isOn: $hdr) {
                    Text("Brighter colors (HDR)")
                    Text("Brighter highlights and richer color on an HDR screen. Turns off the options below.")
                }
                .padToggle("hdr", $hdr)
                #if os(macOS)
                if NSScreen.screens.contains(where: \.isBuiltIn) {
                    sharpenToggle
                }
                #else
                sharpenToggle
                #endif
                Toggle(isOn: $upscale) {
                    Text("Cleaner picture when enlarged")
                    Text("Less blur when the picture is stretched to fill a big screen.")
                }
                .padToggle("upscale", $upscale)
                if smoothMotion.available {
                    Toggle(isOn: $generatedFrames) {
                        Text("Smoother motion")
                        Text(smoothMotionNote)
                    }
                    .padToggle("generatedFrames", $generatedFrames)
                }
            }
            Section {
                Toggle(isOn: $pictureInPicture) {
                    Text("Picture in Picture")
                    #if os(macOS)
                    Text("When you switch to another app, the game keeps playing in a small window on top, and your controller still works. Option-Command-P does it anytime.")
                    #else
                    Text("When you go to another app, the game keeps showing in a small window, so you can watch a cutscene or a download. iPadOS doesn’t let the controller play from there. Closing the small window ends the game.")
                    #endif
                }
                .padToggle("pictureInPicture", $pictureInPicture)
            }
            Section {
                SpeedCheck()
            } header: {
                Text("Connection")
            }
        }
        .formStyle(.grouped)
        // On appear too: the Mac's Settings window can keep its state while closed.
        .onAppear { smoothMotion = GeneratedFramesReach.now }
        .onReceive(PlatformScreen.changes) { smoothMotion = GeneratedFramesReach.now }
    }

    private var sharpenToggle: some View {
        Toggle(isOn: $sharpen) {
            Text("Sharper picture on the built-in display")
            Text("Crisper edges and text on this \(ThisDevice.name)’s own screen.")
        }
        .padToggle("sharpen", $sharpen)
    }
}

private struct ControllerPage: View {
    @AppStorage(SettingKey.haptics) private var haptics = true
    @AppStorage(SettingKey.vibrationStrength) private var strength = VibrationStrength.strong
    @AppStorage(SettingKey.adaptiveTriggers) private var adaptiveTriggers = true
    #if os(iOS)
    @AppStorage(SettingKey.touchControls) private var touchControls = true
    @AppStorage(SettingKey.touchGlyphs) private var touchGlyphs = TouchGlyphs.playStation
    #endif
    @Environment(Controllers.self) private var controllers

    var body: some View {
        Form {
            Section {
                ControllerStatus(pad: controllers.primary)
            }
            if controllers.primary != nil {
                Section {
                    Toggle(isOn: $haptics) {
                        Text("Vibration")
                        Text("Feel hits, engines and footsteps in your hands.")
                    }
                    .padToggle("haptics", $haptics)
                    if haptics {
                        Picker(selection: $strength) {
                            ForEach(VibrationStrength.allCases) { Text($0.title).tag($0) }
                        } label: {
                            Text("Strength")
                            Text("How hard the controller shakes.")
                        }
                        .padChoice("hapticsStrength", $strength, in: VibrationStrength.allCases)
                    }
                    if controllers.dualSense != nil {
                        Toggle(isOn: $adaptiveTriggers) {
                            Text("Triggers that push back")
                            Text("L2 and R2 get stiffer or click, the way the game sets them (adaptive triggers).")
                        }
                        .padToggle("adaptiveTriggers", $adaptiveTriggers)
                        if adaptiveTriggers {
                            TriggerCheck(controllers: controllers)
                        }
                    } else {
                        // Said rather than hidden, so nobody looks for a switch that isn't there.
                        VStack(alignment: .leading, spacing: Space.bond) {
                            Text("Triggers that push back")
                            Text("This controller can’t do it: L2 and R2 won’t get stiffer or click in games. It needs a PS5 controller.")
                                .font(.subheadline)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
                Section {
                    DriftCheck(controllers: controllers)
                }
            }
            #if os(iOS)
            Section {
                Toggle(isOn: $touchControls) {
                    Text("On-screen controls")
                    Text("Play by touch when no controller is connected.")
                }
                .padToggle("touchControls", $touchControls)
                if touchControls {
                    Picker("Button symbols", selection: $touchGlyphs) {
                        ForEach(TouchGlyphs.allCases) { Text($0.title).tag($0) }
                    }
                    .padChoice("touchGlyphs", $touchGlyphs, in: TouchGlyphs.allCases)
                }
            }
            #endif
        }
        .formStyle(.grouped)
    }
}

/// What each button sends in a game, per kind of controller. Couchjet's own menus keep the
/// usual buttons, so a remap never locks anyone out of this page.
private struct ButtonsPage: View {
    @Environment(Controllers.self) private var controllers
    /// The kind being edited; until one is picked, the connected controller's.
    @State private var picked: ControllerKind?

    private var kind: ControllerKind { picked ?? controllers.primary?.kind ?? .dualSense }
    private var kindChoice: Binding<ControllerKind> {
        Binding { kind } set: { picked = $0 }
    }

    var body: some View {
        Form {
            Section {
                Picker(selection: kindChoice) {
                    ForEach(ControllerKind.onThisDevice) { Text($0.title).tag($0) }
                } label: {
                    Text("Controller")
                    Text("Choose what each button does in games. Couchjet’s menus keep the usual buttons.")
                }
                .padChoice("buttons.kind", kindChoice, in: ControllerKind.onThisDevice)
            }
            #if os(macOS)
            if kind == .keyboardMouse {
                KeyboardMouseRows(controllers: controllers)
            }
            #endif
            if !kind.buttons.isEmpty {
                Section {
                    if kind == .xbox || kind == .other {
                        Toggle(isOn: nintendoLayout) {
                            Text("Nintendo layout")
                            Text("Swaps A with B and X with Y, for controllers with A on the right.")
                        }
                        .padToggle("buttons.nintendo", nintendoLayout)
                    }
                    ForEach(kind.buttons.filter { !PadButton.paddles.contains($0) }, id: \.self) { button in
                        ButtonRow(controllers: controllers, kind: kind, source: .pad(button))
                    }
                }
            }
            if kind.buttons.contains(where: PadButton.paddles.contains) {
                Section {
                    ForEach(PadButton.paddles, id: \.self) { button in
                        ButtonRow(controllers: controllers, kind: kind, source: .pad(button))
                    }
                } header: {
                    Text("Elite paddles")
                }
            }
            Section {
                Button("Reset to Default", action: reset)
                    .padTarget("buttons.reset", shape: .button, action: reset)
                    .disabled(controllers.buttonMap(for: kind).isStandard)
            }
        }
        .formStyle(.grouped)
    }

    private var nintendoLayout: Binding<Bool> {
        Binding {
            controllers.buttonMap(for: kind).isNintendoSwapped
        } set: { on in
            let map = controllers.buttonMap(for: kind).nintendoSwapped(on)
            for button in ButtonMap.nintendoPairs.keys {
                controllers.remap(.pad(button), to: map[.pad(button)], on: kind)
            }
        }
    }

    private func reset() { controllers.resetButtons(on: kind) }
}

#if os(macOS)
/// The Keyboard & Mouse kind: whether it plays at all, how fast the mouse turns, and each key
/// and mouse button.
private struct KeyboardMouseRows: View {
    let controllers: Controllers
    @AppStorage(SettingKey.keyboardMouse) private var enabled = false
    @AppStorage(SettingKey.mouseSpeed) private var speed = 1.0

    /// The slider moves in doublings, so standard speed sits in the middle.
    private var speedStep: Binding<Double> {
        Binding { log2(speed) } set: { speed = pow(2, min(2, max(-2, $0))) }
    }

    var body: some View {
        Section {
            Toggle(isOn: $enabled) {
                Text("Play with keyboard and mouse")
                Text("In a game, the mouse looks around and the pointer hides; with a controller connected, click the game first. Press Option-Command to get the pointer back. The quick menu (Command-K) turns it on or off mid-game and lists the keys.")
            }
            .padToggle("buttons.keyboardMouse", $enabled)
            Slider(value: speedStep, in: -2...2) {
                Text("Mouse speed")
            } minimumValueLabel: {
                Text("Slow")
            } maximumValueLabel: {
                Text("Fast")
            }
            .padTarget("buttons.mouseSpeed", adjust: { speedStep.wrappedValue += Double($0) * 0.25 }) {}
            .disabled(!enabled)
        }
        Section {
            ForEach(KeyboardKey.mapped, id: \.self) { key in
                ButtonRow(controllers: controllers, kind: .keyboardMouse, source: .key(key))
            }
        } header: {
            Text("Keys")
        }
        Section {
            ForEach(MouseButton.allCases, id: \.self) { button in
                ButtonRow(controllers: controllers, kind: .keyboardMouse, source: .mouse(button))
            }
        } header: {
            Text("Mouse")
        } footer: {
            Text("Moving the mouse moves the right stick.")
        }
        Section {
            ForEach(KeyboardKey.spare, id: \.self) { key in
                ButtonRow(controllers: controllers, kind: .keyboardMouse, source: .key(key))
            }
        } header: {
            Text("More keys")
        }
    }
}
#endif

/// One physical input and what it sends to the console.
private struct ButtonRow: View {
    let controllers: Controllers
    let kind: ControllerKind
    let source: InputSource

    private var target: Binding<PSButton> {
        Binding { controllers.buttonMap(for: kind)[source] } set: { controllers.remap(source, to: $0, on: kind) }
    }

    private var name: String {
        switch source {
        case let .pad(button): kind.name(of: button)
        case let .key(key): key.title
        case let .mouse(button): button.title
        }
    }

    /// Pad rows keep the ids they had before keys existed ("buttons.a").
    private var padID: String {
        if case let .pad(button) = source { return "buttons.\(button.rawValue)" }
        return "buttons.\(source.key)"
    }

    var body: some View {
        Picker(selection: target) {
            ForEach(PSButton.allCases, id: \.self) { Text($0.title).tag($0) }
        } label: {
            Text(name)
            if target.wrappedValue != source.standard {
                Text(source.standard == .off ? "Does nothing by default." : "Normally \(source.standard.title).")
            }
        }
        .padChoice(padID, target, in: PSButton.allCases)
    }
}

private struct SoundPage: View {
    @AppStorage(SettingKey.microphone) private var microphone = false
    @AppStorage(SettingKey.soundMuted) private var soundMuted = false
    @AppStorage(SettingKey.chimes) private var chimes = true
    @AppStorage(SettingKey.soundVolume) private var soundVolume = 1.0
    @State private var micDenied = false

    var body: some View {
        Form {
            Section {
                Slider(value: $soundVolume, in: 0...1) {
                    Text("Game volume")
                } minimumValueLabel: {
                    Image(systemName: "speaker.fill").accessibilityHidden(true)
                } maximumValueLabel: {
                    Image(systemName: "speaker.wave.3.fill").accessibilityHidden(true)
                }
                .padTarget("volume", adjust: { soundVolume = min(1, max(0, soundVolume + Double($0) * 0.1)) }) {}
                .disabled(soundMuted)
                Toggle(isOn: $soundMuted) {
                    Text("Mute game sound")
                    Text("Silences the game on this \(ThisDevice.name) only.")
                }
                .padToggle("soundMuted", $soundMuted)
                Toggle(isOn: $chimes) {
                    Text("Play a sound on connect and disconnect")
                    Text("A short chime when a game starts or ends.")
                }
                .padToggle("chimes", $chimes)
            }
            Section {
                Toggle(isOn: $microphone) {
                    Text("Talk in voice chat")
                    Text("Friends in your party hear you through this \(ThisDevice.name)’s microphone.")
                }
                .padToggle("microphone", $microphone)
                    .onChange(of: microphone) { _, on in
                        guard on else { return }
                        Task {
                            let allowed = await AVCaptureDevice.requestAccess(for: .audio)
                            micDenied = !allowed
                            if !allowed { microphone = false }
                        }
                    }
            } header: {
                Text("Voice chat")
            } footer: {
                if micDenied {
                    Text("Couchjet isn’t allowed to use the microphone. Turn it on in \(ThisDevice.privacySettings) › Microphone.")
                        .foregroundStyle(.secondary)
                }
            }
        }
        .formStyle(.grouped)
    }
}

private struct HelpPage: View {
    @State private var copied = false

    var body: some View {
        Form {
            Section {
                HStack(alignment: .firstTextBaseline) {
                    VStack(alignment: .leading, spacing: Space.bond) {
                        Text("Report a problem")
                        Text(copied
                            ? "Copied. Paste it into your report."
                            : "Copies the app and system versions, this \(ThisDevice.name)’s model, your controller types, your picture and control settings, your console’s model and system software, the last minute of your last game’s log, and the last crash report if Couchjet crashed in the past 30 days. Your console’s name, network addresses and keys are left out.")
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: Space.item)
                    Button("Copy Report", action: copy)
                        .padTarget("copyReport", shape: .button, action: copy)
                }
            }
        }
        .formStyle(.grouped)
    }

    private func copy() {
        DiagnosticsReport.copy()
        copied = true
        Task {
            try? await Task.sleep(for: .seconds(4))
            copied = false
        }
    }
}

/// Reads this Mac's own network link and says in plain words whether it's fast enough to play.
/// Measures only the Mac's side; the console's link isn't checked.
private struct SpeedCheck: View {
    @State private var result: String?
    @State private var checking = false

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: Space.bond) {
                Text(checking ? "Checking…" : "Check this \(ThisDevice.name)’s connection")
                if let text = result ?? (checking ? nil : "Tells you if your Wi-Fi is fast enough to play.") {
                    Text(text)
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            Spacer(minLength: Space.item)
            Button("Check", action: check)
                .padTarget("speedCheck", shape: .button, action: check)
                .disabled(checking)
        }
    }
}

extension SpeedCheck {
    private func check() {
        checking = true
        Task {
            result = await LinkCheck.run()
            checking = false
        }
    }
}

enum LinkCheck {
    /// Thresholds are rough rules of thumb: real throughput is about half the Wi-Fi link rate,
    /// a 1080p stream uses about 15 Mbit/s, and below about -67 dBm signal
    /// Wi-Fi starts retrying packets, which shows up as stutter rather than lower speed.
    static func run() async -> String {
        if await isWired() { return "Connected by cable." }
        #if os(macOS)
        guard let wifi = CWWiFiClient.shared().interface() else {
            return "This Mac isn’t connected to Wi-Fi or a cable."
        }
        // An idle link reports a low rate (58 vs 292 Mbps measured on the same link), so take
        // the best of several readings and the average signal.
        var rate = 0.0
        var signal: [Int] = []
        for _ in 0..<8 {
            rate = max(rate, wifi.transmitRate())
            let rssi = wifi.rssiValue()
            if rssi != 0 { signal.append(rssi) }
            try? await Task.sleep(for: .milliseconds(200))
        }
        guard rate > 0, !signal.isEmpty else { return "This Mac isn’t connected to Wi-Fi or a cable." }
        let mbps = Int(rate)
        let rssi = signal.reduce(0, +) / signal.count
        let on24 = wifi.wlanChannel()?.channelBand == .band2GHz
        let speed = "\(mbps) Mbps"
        if mbps >= 200, rssi >= -67 {
            return "Fast Wi-Fi (\(speed)). Enough for the sharpest picture."
        }
        if mbps >= 100, rssi >= -75 {
            return "Good Wi-Fi (\(speed)). Enough for a sharp picture. "
                + (on24 ? "Your router’s 5 GHz network would be faster, if it has one." : "A cable would make it steadier.")
        }
        if mbps >= 100 {
            return "Weak Wi-Fi signal. Games may stutter. Moving closer to your router or using a cable helps."
        }
        let tip = on24 ? "Switch to your router’s 5 GHz network if it has one."
            : "Moving closer to your router or using a cable helps."
        return "Slow Wi-Fi (\(speed)). Games may look blurry or stutter. \(tip)"
        #else
        // iPadOS doesn't tell apps the Wi-Fi speed or signal, so all it can say is how you're connected.
        // First path update only, like isWired(): filtering with `where` would wait forever off Wi-Fi.
        for await path in NWPathMonitor() {
            return path.usesInterfaceType(.wifi)
                ? "Connected over Wi-Fi. Staying close to your router helps the picture stay sharp."
                : "This \(ThisDevice.name) isn’t connected to Wi-Fi or a cable."
        }
        return "This \(ThisDevice.name) isn’t connected to Wi-Fi or a cable."
        #endif
    }

    /// First path update only. The async sequence can't resume twice, unlike a continuation
    /// resumed from `pathUpdateHandler` on a concurrent queue.
    private static func isWired() async -> Bool {
        for await path in NWPathMonitor() { return path.usesInterfaceType(.wiredEthernet) }
        return false
    }
}

/// Checks whether a stick reports movement while nobody touches it.
private struct DriftCheck: View {
    let controllers: Controllers
    @State private var check: Task<Void, Never>?

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: Space.bond) {
                Text(controllers.isCheckingDrift ? "Let go of both sticks…" : "Check if a stick moves by itself")
                if let note = note ?? (controllers.isCheckingDrift ? nil : "Finds a stick that drifts and makes games ignore it.") {
                    Text(note)
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            Spacer(minLength: Space.item)
            if !fixed.isEmpty, !controllers.isCheckingDrift {
                Button("Turn Off Fix") { controllers.resetDeadzone() }
                    .padTarget("driftFixOff", shape: .button) { controllers.resetDeadzone() }
            }
            Button("Check", action: startCheck)
                .padTarget("driftCheck", shape: .button, action: startCheck)
                .disabled(controllers.isCheckingDrift)
        }
        .onDisappear { check?.cancel() }
    }

    private func startCheck() {
        check = Task { await controllers.checkDrift() }
    }

    /// Sticks with a drift deadzone on, and its size.
    private var fixed: [(String, Float)] {
        let d = controllers.deadzone
        return [("left", d.left), ("right", d.right)].filter { $0.1 > 0 }
    }

    private var note: String? {
        guard !controllers.isCheckingDrift else { return nil }
        if controllers.wasTouched {
            let kept = fixed.isEmpty ? "" : " Your earlier fix stays on."
            return "A stick was far off center. Let go of both sticks and check again. If it keeps happening, the stick needs cleaning or a repair.\(kept)"
        }
        guard !fixed.isEmpty else {
            return controllers.drift == nil ? nil : "Both sticks rest at center. Nothing to fix."
        }
        let pad = controllers.deadzonePad.map { " on every \($0)" } ?? ""
        let lines = fixed.map { stick, dz in
            dz >= Controllers.maxDeadzone
                ? "Couchjet ignores the first 30% of the \(stick) stick’s travel\(pad), which may not stop all of the movement. Cleaning around the stick or a repair usually fixes it."
                : "Couchjet ignores tiny movements of the \(stick) stick\(pad) (up to \(Double(dz).formatted(.percent.precision(.fractionLength(0)))) of a push)."
        }
        let capped = fixed.contains { $0.1 >= Controllers.maxDeadzone }
        return (capped ? lines : lines + ["If games still move on their own, check again."]).joined(separator: " ")
    }
}

/// "Feel it" row: pulls the triggers tight for a few seconds and reports if this Mac ignored it.
private struct TriggerCheck: View {
    let controllers: Controllers

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: Space.bond) {
                Text(controllers.isCheckingTriggers ? "Press both triggers now" : "Feel the triggers")
                do {
                    let note = note ?? "Tightens both triggers for a few seconds, so you know they work."
                    Text(note)
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            Spacer(minLength: Space.item)
            Button("Try") { controllers.checkTriggers() }
                .padTarget("triggerCheck", shape: .button) { controllers.checkTriggers() }
                .disabled(controllers.isCheckingTriggers || controllers.isStreaming)
        }
    }

    private var note: String? {
        switch controllers.triggersResponded {
        case false?: "The triggers didn’t respond. Connect the controller with a USB‑C cable, then try again."
        case true? where controllers.isCheckingTriggers: "The right trigger clicks, the left one pushes back."
        default: nil
        }
    }
}

private struct ControllerStatus: View {
    let pad: Controllers.Pad?

    var body: some View {
        HStack(spacing: Space.bond) {
            Image(systemName: pad == nil ? "gamecontroller" : "gamecontroller.fill")
                .font(.title2)
                .foregroundStyle(pad == nil ? .secondary : .primary)
                .frame(width: 32)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: Space.bond) {
                Text(pad?.name ?? "No controller connected")
                Text(detail)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: Space.item)
            if pad == nil {
                #if os(macOS)
                Button("Bluetooth Settings…") { Controllers.openBluetoothSettings() }
                    .padTarget("bluetooth", shape: .button) { Controllers.openBluetoothSettings() }
                    .help("Open Bluetooth settings")
                #endif
            } else if let level = pad?.battery {
                BatteryGauge(level: level, charging: pad?.charging ?? false)
            }
        }
        .padding(.vertical, Space.bond)
        .accessibilityElement(children: .combine)
    }

    private var detail: String {
        guard let pad else {
            return "Turn it on. For a new controller, hold PS + Create (PS + Share on a DualShock 4) until the light flashes, then choose it in Bluetooth settings."
        }
        if pad.charging { return "Charging" }
        return pad.isDualSense ? "Ready" : "Ready · Some features need a DualSense"
    }
}

private struct BatteryGauge: View {
    let level: Float
    let charging: Bool

    var body: some View {
        HStack(spacing: Space.bond) {
            Text(Double(level), format: .percent.precision(.fractionLength(0)))
                .monospacedDigit()
                .foregroundStyle(.secondary)
            Image(systemName: charging ? "battery.100percent.bolt" : symbol)
                .foregroundStyle(level < 0.15 && !charging ? .red : .secondary)
        }
        .accessibilityLabel("Battery \(Int(level * 100)) percent\(charging ? ", charging" : "")")
    }

    private var symbol: String {
        switch level {
        case ..<0.15: "battery.0percent"
        case ..<0.4: "battery.25percent"
        case ..<0.65: "battery.50percent"
        case ..<0.9: "battery.75percent"
        default: "battery.100percent"
        }
    }
}
