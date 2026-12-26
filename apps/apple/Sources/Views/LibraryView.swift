import SwiftUI

struct LibraryView: View {
    @Environment(Library.self) private var library
    @Environment(\.openWindow) private var openWindow
    @Environment(Controllers.self) private var controllers
    @Environment(\.appearsActive) private var appearsActive
    #if os(macOS)
    @Environment(\.openSettings) private var openSettings
    #endif
    /// Nil until the sidebar is toggled by hand; after that it is the person's, not ours.
    @State private var chosenColumns: NavigationSplitViewVisibility?
    /// The same for a compact width (iPhone, Slide Over), which shows one column at a time.
    @State private var chosenCompactColumn: NavigationSplitViewColumn?
    @State private var toast: Toast?
    /// Controllers found while the window opens were already there; only later changes are news.
    @State private var padsSettleAt = Date.distantFuture
    #if os(iOS)
    /// Compact (Split View, Slide Over) stacks the columns and ignores the visibility.
    @Environment(\.horizontalSizeClass) private var sizeClass
    /// iPadOS has no Settings window; the same settings open as a sheet.
    @State private var showsSettings = false
    /// The console being played: the game covers the library until it ends.
    @State private var playing: Playing?
    #endif

    /// Settings asked for a game or a setup sheet as it closed; open it now that it's gone.
    private func runAfterSettings() {
        let next = library.afterSettings
        library.afterSettings = nil
        next?()
    }

    private func sidebarHidden(_ columns: NavigationSplitViewVisibility) -> Bool {
        #if os(iOS)
        if sizeClass == .compact { return false }
        #endif
        return columns == .detailOnly
    }

    var body: some View {
        @Bindable var library = library
        // One console or none doesn't need a list; it opens when a second one turns up.
        let automatic: NavigationSplitViewVisibility = library.consoles.count <= 1 ? .detailOnly : .all
        let columns = Binding {
            chosenColumns ?? automatic
        } set: {
            // The split view may echo back what it was given; only a different value is a choice.
            if $0 != (chosenColumns ?? automatic) { chosenColumns = $0 }
        }
        // A compact width shows the page, not an empty list: the finding screen and Settings live there.
        let compactColumn = Binding {
            chosenCompactColumn ?? (library.consoles.count <= 1 ? .detail : .sidebar)
        } set: {
            chosenCompactColumn = $0
        }
        NavigationSplitView(columnVisibility: columns, preferredCompactColumn: compactColumn) {
            Sidebar()
                .navigationSplitViewColumnWidth(min: 210, ideal: 236, max: 300)
                // A collapsed sidebar keeps reporting its old frame inside the window, so the pad
                // would land on Add Console there; disabled, its targets are skipped.
                .disabled(sidebarHidden(columns.wrappedValue))
        } detail: {
            Group {
                if let console = library.selected {
                    ConsoleDetail(console: console)
                } else {
                    FindingView()
                }
            }
            .toolbar(removing: .title)
            #if os(macOS)
            .toolbarBackgroundVisibility(.hidden, for: .windowToolbar)
            #endif
            .toast($toast)
            #if os(iOS)
            .toolbar {
                ToolbarItem(placement: .primaryAction) {
                    Button("Settings", systemImage: "gearshape") { showsSettings = true }
                }
            }
            #endif
        }
        // Before the sheets, so each sheet gets its own scope instead of this one's.
        .padFocusScope(switches: library.consoles.count > 1)
        .onChange(of: controllers.pads) { old, new in
            guard Date.now > padsSettleAt else { return }
            toast = Toast.padChange(old: old, new: new) ?? toast
        }
        .sheet(item: $library.pairingTarget) { PairingSheet(console: $0) }
        .sheet(isPresented: $library.isAddingConsole, onDismiss: library.addSheetClosed) { AddConsoleSheet() }
        .sheet(isPresented: $library.isSigningIn) { PSNSignInSheet {} }
        #if os(iOS)
        .sheet(isPresented: $showsSettings, onDismiss: runAfterSettings) {
            SettingsView()
                .environment(library)
                .environment(controllers)
        }
        .fullScreenCover(item: $playing) { playing in
            StreamView(consoleID: playing.id)
                .environment(library)
                .environment(controllers)
                .preferredColorScheme(.dark)
        }
        // Only while nothing covers the library: no game, no Settings sheet.
        .updateNotice(idle: playing == nil && !showsSettings)
        #endif
        // Not behind the first-launch page: the search brings up the system's Local Network
        // question, and that page says so first.
        .task(id: library.needsWelcome) {
            if !library.needsWelcome { await library.scan() }
        }
        // A game controller moves through the consoles only while this window is in front.
        .onChange(of: appearsActive, initial: true) { _, active in library.isLibraryFrontmost = active }
        .onDisappear { library.isLibraryFrontmost = false }
        // PS button and Shortcuts ask to play; open the stream here, where the window opener lives.
        // A request made before this window appeared is waiting in `playRequest`.
        .onAppear {
            padsSettleAt = .now + 1.5
            #if os(macOS)
            PadFocus.shared.openSettings = { [openSettings] in openSettings() }
            library.openStream = { [openWindow] id in openWindow(id: "stream", value: id) }
            if let id = library.playRequest {
                library.playRequest = nil
                openWindow(id: "stream", value: id)
            }
            #else
            PadFocus.shared.openSettings = { [$showsSettings] in $showsSettings.wrappedValue = true }
            // One game at a time: a Shortcut for another console doesn't replace the one playing.
            library.openStream = { [$playing] id in
                if $playing.wrappedValue == nil { $playing.wrappedValue = Playing(id: id) }
            }
            // Back from a game: the cover took the library off screen (onDisappear), and the
            // window stayed active, so appearsActive won't report it again.
            library.isLibraryFrontmost = appearsActive
            if let id = library.playRequest {
                library.playRequest = nil
                playing = Playing(id: id)
            }
            #endif
        }
        // Said by something started outside the window, such as the widget's Play button.
        .onChange(of: library.notice, initial: true) { _, line in
            guard let line else { return }
            library.notice = nil
            toast = Toast(symbol: "exclamationmark.circle", text: line)
        }
        .onChange(of: library.selection) { _, new in
            if new == nil, let first = library.consoles.first { library.selection = first.id }
        }
    }
}

#if os(iOS)
private struct Playing: Identifiable {
    let id: Console.ID
}
#endif

private struct Sidebar: View {
    @Environment(Library.self) private var library
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(PadScope.self) private var pad: PadScope?
    /// The list has keyboard focus while the pad is on its rows, so its selection is drawn in
    /// the accent color as for the arrow keys, not the grey of a list the keys aren't in.
    @FocusState private var listFocused: Bool

    var body: some View {
        @Bindable var library = library
        List(selection: $library.selection) {
            Section("PlayStations") {
                // Consoles slide in as discovery finds them, one by one.
                ForEach(library.consoles) { console in
                    ConsoleRow(console: console)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        // The selection is the focus, as with the arrow keys: no ring over it.
                        .padTarget("console-\(console.id)", shape: .selection, group: "consoles", isSelected: library.selection == console.id,
                                   onFocus: { library.selection = console.id }) {
                            library.requestPlay(console.id)
                        }
                        .tag(console.id)
                        .transition(.rise(reduceMotion: reduceMotion))
                }
                if library.isScanning && library.consoles.isEmpty {
                    HStack(spacing: Space.bond) {
                        ProgressView().controlSize(.small)
                        Text("Searching…").foregroundStyle(.secondary)
                    }
                    .selectionDisabled()
                }
            }
        }
        .focused($listFocused)
        // Only for pad moves: a click on a row moves the focus too, and keeps the list's focus.
        .onChange(of: pad?.focus) { padMoved() }
        // The first press shows where the focus is without moving it.
        .onChange(of: PadFocus.shared.showsRing) { padMoved() }
        // Back from a sheet: the focus didn't move, but the list has the pad again.
        .onChange(of: pad.map { PadFocus.shared.isCurrent($0) }) { padMoved() }
        .animation(Motion.settle, value: library.consoles.map(\.id))
        .contextMenu(forSelectionType: Console.ID.self) { ids in
            if let console = ids.first.flatMap(library.console) { ConsoleActions(console: console) }
        } primaryAction: { ids in
            // Return or double-click: play if set up, otherwise start setup.
            if let id = ids.first { library.requestPlay(id) }
        }
        .safeAreaInset(edge: .bottom, spacing: Space.none) {
            Button {
                library.isAddingConsole = true
            } label: {
                Label("Add PlayStation…", systemImage: "plus")
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(.rect)
            }
            // Part of the list for the ring: coming in from the page lands on the console showing.
            .padTarget("add-console", shape: .rect, group: "consoles") { library.isAddingConsole = true }
            .buttonStyle(.borderless)
            .foregroundStyle(.secondary)
            .padding(.horizontal, Space.inset)
            .padding(.vertical, Space.related)
        }
    }

    private func padMoved() {
        // Not while a sheet is in front: its text field keeps the keys.
        guard PadFocus.shared.showsRing, let pad, PadFocus.shared.isCurrent(pad), let id = pad.focus else { return }
        listFocused = id.hasPrefix("console-")
    }
}

private struct ConsoleRow: View {
    let console: Console
    @Environment(Library.self) private var library
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    /// Counts the times this console became ready, so the icon nods on waking only.
    @State private var wakes = 0

    var body: some View {
        Label {
            VStack(alignment: .leading, spacing: Space.bond) {
                Text(console.name)
                Text(library.statusLine(console))
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
        } icon: {
            Image(systemName: console.stateSymbol)
                .foregroundStyle(tint)
                .contentTransition(.symbolEffect(.replace))
                // One nod when the console wakes, so the change is seen from across the room.
                .symbolEffect(.bounce, options: .nonRepeating, value: wakes)
        }
        .padding(.vertical, Space.bond)
        .onChange(of: console.state) { _, state in
            if state == .ready, !reduceMotion { wakes += 1 }
        }
        .accessibilityElement(children: .combine)
    }

    private var tint: Color {
        switch console.state {
        case .resting: Palette.rest.light
        case .unreachable: console.playsOverInternet ? .primary : .secondary
        case .ready: .primary
        }
    }
}

/// Shared by the context menu and the "…" button so both always offer the same things. Keep
/// `ActionsSheet` (the same actions for a game controller) in step with it.
struct ConsoleActions: View {
    let console: Console
    /// Off where a visible primary button already says "Set Up".
    var includesFirstSetUp = true
    @Environment(Library.self) private var library

    var body: some View {
        // Setup happens on the console's own network; one known only from the account isn't on it.
        let showsSetUp = (console.isPaired || includesFirstSetUp) && !console.isInternetOnly
        if showsSetUp {
            Button(console.isPaired ? "Set Up Again…" : "Set Up…") { library.pairingTarget = console }
        }
        if library.canPlayOverInternet(console) {
            Button("Play Over the Internet") { library.requestPlayOverInternet(console.id) }
        }
        if showsSetUp { Divider() }
        // Only the list entry; setup stays, and the console comes back if it answers a search.
        Button("Remove from List", role: .destructive) { library.remove(console.id) }
            .disabled(!library.canRemove(console.id))
        // Reachable here when the sidebar, and its Add PlayStation button, is hidden.
        Divider()
        Button("Add PlayStation…") { library.isAddingConsole = true }
    }
}
