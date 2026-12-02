import SwiftUI

extension ScreenStep {
    static let power = ScreenStep(symbol: "power", text: "Turn your PlayStation on, or leave it asleep (rest mode).")
    static let remotePlay = ScreenStep(
        symbol: "gearshape",
        text: "On your PS5, turn on Enable Remote Play in Settings ›\u{00A0}System ›\u{00A0}Remote Play.")
    static let network = ScreenStep(symbol: "wifi", text: "Keep it on the same network as this \(ThisDevice.name).")
    /// Said before the first search, which is what brings the system's question up.
    static let allow = ScreenStep(
        symbol: "hand.raised",
        text: "If you’re asked to let Couchjet find devices on your network, choose Allow.")
    static let signIn = ScreenStep(
        symbol: "globe",
        text: "Away from home? Sign in to PlayStation Network to play over the internet.")
}

/// The library with no console in it. On the first launch it says what the console needs, and
/// that the system's Local Network question comes next, before anything touches the network.
/// After that it searches, and `Library.keepSearchingWhileEmpty` goes on searching once the
/// first search has found nothing, so a console that is turned on shows up by itself.
/// One screen throughout, so the backdrop stays put while the words change.
struct FindingView: View {
    @Environment(Library.self) private var library
    @Environment(\.appearsActive) private var appearsActive

    var body: some View {
        screen
            .animation(Motion.settle, value: library.needsWelcome)
            .animation(Motion.settle, value: library.hasScanned)
            .animation(Motion.settle, value: library.network.isDenied)
            // Only while this page is in front; each return to the front starts it afresh.
            .task(id: [appearsActive, library.needsWelcome]) {
                if appearsActive { await library.keepSearchingWhileEmpty() }
            }
            .onDisappear { library.network.stop() }
    }

    private var screen: MessageScreen {
        if library.needsWelcome {
            return MessageScreen(
                palette: .standby,
                title: "Find your PlayStation",
                steps: [.power, .remotePlay, .network, .allow],
                primary: ScreenAction(title: "Search This Network", shortcut: .defaultAction) {
                    library.finishWelcome()
                })
        }
        if library.network.isDenied {
            return MessageScreen(
                title: "Couchjet can’t see your network",
                message: EngineError.localNetworkOff.localizedDescription,
                primary: ScreenAction(title: LocalNetworkAccess.settingsTitle) { library.network.openSettings() },
                // A way on if the system's answer was wrong, or was just changed.
                secondary: ScreenAction(title: "Search Again") { Task { await library.searchAgain() } })
        }
        guard library.hasScanned else {
            return MessageScreen(
                palette: .standby, title: "Looking for your PlayStation", progress: "Searching this network…")
        }
        // Without a sign-in there is one more thing to try: the account can reach a console
        // that isn't on this network.
        let signedOut = library.account == .signedOut
        return MessageScreen(
            palette: .standby,
            title: "No PlayStation found yet",
            progress: "Still looking…",
            steps: [.power, .remotePlay, .network] + (signedOut ? [.signIn] : []),
            primary: ScreenAction(title: "Search Again") { Task { await library.searchAgain() } },
            secondary: ScreenAction(title: "Add PlayStation…") { library.isAddingConsole = true },
            tertiary: signedOut ? ScreenAction(title: "Sign In…") { library.isSigningIn = true } : nil,
            note: VPN.notice(vpnOn: VPN.shared.isOn, situation: .searchFoundNothing))
    }
}
