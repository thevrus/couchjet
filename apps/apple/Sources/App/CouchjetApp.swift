import AppIntents
import SwiftUI

@main
struct CouchjetApp: App {
    #if os(macOS)
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    private let updater = Updater()
    #endif
    @State private var library: Library
    @State private var controllers: Controllers
    #if os(iOS)
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @State private var updates = UpdateNotice()
    #endif

    init() {
        // Real consoles by default. COUCHJET_MOCK (any value; debug builds only) swaps in fake data for UI work.
        #if DEBUG
        let mode = ProcessInfo.processInfo.environment["COUCHJET_MOCK"]
        let mock = mode != nil
        let engine: any RemotePlayEngine = mock ? MockEngine() : LANEngine()
        #else
        let mode: String? = nil
        let mock = false
        let engine: any RemotePlayEngine = LANEngine()
        #endif
        // Fake consoles are never remembered, so they can't show up among the real ones. The
        // mock also stays off the network; `welcome` and `nonetwork` show those two states.
        let library = Library(
            engine: engine, memory: mock ? nil : .standard,
            network: LocalNetworkAccess(isLive: !mock, initiallyDenied: mode == "nonetwork"),
            startsFresh: mode == "welcome")
        let controllers = Controllers()
        controllers.library = library
        _library = State(initialValue: library)
        _controllers = State(initialValue: controllers)
        // Shortcuts and Siri reach the same library the windows use.
        AppDependencyManager.shared.add(dependency: library)
        // The anonymous install count: off with no PostHog key set, with the Settings switch off, in the
        // mock and in the unit-test host.
        let testHost = ProcessInfo.processInfo.environment["XCTestConfigurationFilePath"] != nil
        if !mock, !testHost {
            InstallCount.start()
        }
        // Kept on this device for Settings › Help › Copy Report; never sent.
        if !testHost {
            LastCrash.start()
        }
        #if os(macOS)
        AppDelegate.library = library
        // Host of the unit tests: no window, no Dock icon, never takes focus from the person playing.
        if testHost {
            NSApplication.shared.setActivationPolicy(.prohibited)
        }
        #endif
    }

    #if os(iOS)
    private var libraryRoot: some View {
        LibraryView()
            .environment(library)
            .environment(controllers)
            .environment(updates)
            .preferredColorScheme(.dark)
            .onOpenURL { url in Task { await library.play(fromLink: url) } }
            // One scene: the widget's link goes to it, and no second one opens.
            .handlesExternalEvents(preferring: ["play"], allowing: ["*"])
    }
    #endif

    var body: some Scene {
        #if os(macOS)
        Window("Couchjet", id: "library") {
            LibraryView()
                .environment(library)
                .environment(controllers)
                .preferredColorScheme(.dark)
                .frame(minWidth: 860, minHeight: 600)
                .onOpenURL { url in Task { await library.play(fromLink: url) } }
                // The library window takes the widget's link, so no second window opens.
                .handlesExternalEvents(preferring: ["couchjet://play"], allowing: ["*"])
        }
        .defaultSize(width: 1120, height: 740)
        .environment(updater)
        .windowToolbarStyle(.unified)
        .commands {
            CommandGroup(after: .appInfo) {
                CheckForUpdatesView(updater: updater)
            }
            AppCommands(library: library)
        }
        #else
        // iPadOS: settings open from the library's toolbar. Updates can only be announced (UpdateNotice).
        WindowGroup(id: "library") {
            #if DEBUG
            if TouchDemo.isOn { TouchDemo() } else { libraryRoot }
            #else
            libraryRoot
            #endif
        }
        .commands { AppCommands(library: library) }
        #endif

        #if os(macOS)
        // iPadOS plays over the library instead (LibraryView's full-screen cover).
        WindowGroup("Game", id: "stream", for: Console.ID.self) { $id in
            if let id {
                StreamView(consoleID: id)
                    .environment(library)
                    .environment(controllers)
                    .preferredColorScheme(.dark)
                    .frame(minWidth: 320, minHeight: 180)
            }
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 1280, height: 720)
        .restorationBehavior(.disabled)
        // Widget links go to the library window, never to a new empty game window.
        .handlesExternalEvents(matching: [])

        Settings {
            SettingsView()
                .environment(library)
                .environment(controllers)
                .environment(updater)
                .preferredColorScheme(.dark)
        }
        .windowResizability(.contentSize)
        #endif
    }
}

/// The menu bar items both platforms share (on iPad, the keyboard's Command-key menu).
private struct AppCommands: Commands {
    let library: Library

    var body: some Commands {
        CommandGroup(replacing: .newItem) {
            Button("Add PlayStation…") { library.isAddingConsole = true }
                .keyboardShortcut("n")
        }
        CommandMenu("Game") { StreamMenu(library: library) }
        CommandGroup(after: .sidebar) {
            Button("Search for PlayStations") { Task { await library.scan() } }
                .keyboardShortcut("r")
                .disabled(library.isScanning || library.needsWelcome)
        }
    }
}

/// The Stream menu. A view, so its body tracks the open streams' controls.
private struct StreamMenu: View {
    let library: Library

    var body: some View {
        let controls = library.streamControls
        Button("Stop Playing") { controls?.end() }
            .keyboardShortcut(".")
            #if os(macOS)
            // ⌘. cancels in the library (a sheet, a search), so it must not end a game behind it.
            .disabled(controls?.canEnd != true || library.isLibraryFrontmost)
            #else
            .disabled(controls?.canEnd != true)
            #endif
        Button("Stop and Turn Off \(controls?.consoleName ?? "Console")") { controls?.endAndRest() }
            .keyboardShortcut(".", modifiers: [.command, .shift])
            .disabled(controls?.canTurnOff != true)
        Divider()
        Button(controls?.micMuted == true ? "Unmute Microphone" : "Mute Microphone") { controls?.toggleMic() }
            .keyboardShortcut("m", modifiers: [.command, .shift])
            .disabled(controls?.micMuted == nil)
        Button(controls?.soundMuted == true ? "Unmute Game Sound" : "Mute Game Sound") { controls?.toggleSound() }
            .keyboardShortcut("m", modifiers: [.command, .control])
            .disabled(controls == nil)
        Divider()
        Button("Quick Menu") { controls?.toggleQuickMenu() }
            .keyboardShortcut("k")
            .disabled(controls?.canQuickMenu != true)
        #if os(macOS)
        Button(controls?.inPictureInPicture == true ? "Exit Picture in Picture" : "Enter Picture in Picture") {
            controls?.togglePictureInPicture()
        }
        .keyboardShortcut("p", modifiers: [.command, .option])
        .disabled(controls?.canPictureInPicture != true && controls?.inPictureInPicture != true)
        #endif
    }
}

#if os(macOS)
/// A Dock click on Couchjet while a game is live returns to the game. By default AppKit's reopen
/// brings the library forward, which leaves a full-screen stream behind in its own Space.
final class AppDelegate: NSObject, NSApplicationDelegate {
    @MainActor static weak var library: Library?

    @MainActor
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        guard let library = Self.library,
              let live = [library.streamControls].compactMap({ $0 }).first(where: \.isLive)
                ?? library.streamControlsByWindow.values.first(where: \.isLive) else {
            streamLog.info("reopen: no live stream, default (visibleWindows=\(hasVisibleWindows, privacy: .public) active=\(sender.isActive, privacy: .public))")
            return true
        }
        streamLog.info("reopen: live stream, showing it (visibleWindows=\(hasVisibleWindows, privacy: .public) active=\(sender.isActive, privacy: .public))")
        live.show()
        return false
    }
}
#endif
