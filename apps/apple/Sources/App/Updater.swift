import Sparkle
import SwiftUI

/// Automatic updates through Sparkle. The feed URL and the public EdDSA key are in Info.plist
/// (`SUFeedURL`, `SUPublicEDKey`). Sparkle refuses any update whose archive signature does not
/// match that key. A build with no key (a source build) never starts the updater, so it makes no
/// network request and the menu item stays disabled. Neither does a Debug build: it calls itself the
/// last released version, so Sparkle would offer to replace it with an older release.
///
/// Settings › Software Update picks between asking first (Sparkle's window offers Install Update,
/// Remind Me Later or Skip This Version) and installing on its own: Sparkle downloads in the
/// background and installs when Couchjet quits.
@MainActor
@Observable
final class Updater {
    @ObservationIgnored private let controller: SPUStandardUpdaterController?

    init(bundle: Bundle = .main) {
        #if DEBUG
        controller = nil
        #else
        let key = bundle.object(forInfoDictionaryKey: "SUPublicEDKey") as? String ?? ""
        let feed = bundle.object(forInfoDictionaryKey: "SUFeedURL") as? String ?? ""
        let usable = !key.trimmingCharacters(in: .whitespaces).isEmpty && feed.hasPrefix("https://")
        controller = usable
            ? SPUStandardUpdaterController(startingUpdater: true, updaterDelegate: nil, userDriverDelegate: nil)
            : nil
        #endif
    }

    var isAvailable: Bool { controller != nil }

    var updater: SPUUpdater? { controller?.updater }
}

/// "Check for Updates…" in the app menu. Disabled while a check runs or when updates are off.
struct CheckForUpdatesView: View {
    private let updater: Updater
    @State private var canCheck = false

    init(updater: Updater) { self.updater = updater }

    var body: some View {
        Button("Check for Updates…") { updater.updater?.checkForUpdates() }
            .disabled(!canCheck)
            .task {
                guard let u = updater.updater else { return }
                for await value in u.publisher(for: \.canCheckForUpdates).values { canCheck = value }
            }
    }
}
