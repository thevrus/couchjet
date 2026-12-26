import AppIntents

struct ConsoleEntity: AppEntity {
    static let typeDisplayRepresentation: TypeDisplayRepresentation = "PlayStation"
    static let defaultQuery = ConsoleQuery()

    let id: Console.ID
    let name: String
    let modelName: String

    var displayRepresentation: DisplayRepresentation {
        DisplayRepresentation(title: "\(name)", subtitle: "\(modelName)")
    }

    init(_ console: Console) {
        id = console.id
        name = console.name
        modelName = console.model.displayName
    }
}

struct ConsoleQuery: EntityQuery {
    @Dependency private var library: Library

    @MainActor
    func entities(for identifiers: [Console.ID]) async throws -> [ConsoleEntity] {
        await loadConsoles()
        return identifiers.compactMap { library.console($0) }.map(ConsoleEntity.init)
    }

    @MainActor
    func suggestedEntities() async throws -> [ConsoleEntity] {
        await loadConsoles()
        return library.consoles.filter(\.isPaired).map(ConsoleEntity.init)
    }

    @MainActor
    private func loadConsoles() async {
        if library.consoles.isEmpty { await library.scan() }
    }
}

struct PlayConsoleIntent: AppIntent {
    static let title: LocalizedStringResource = "Play PlayStation"
    static let description = IntentDescription("Opens Couchjet and starts playing on your PlayStation.")
    static let supportedModes: IntentModes = .foreground(.immediate)

    @Parameter(title: "PlayStation")
    var console: ConsoleEntity?

    @Dependency private var library: Library

    static var parameterSummary: some ParameterSummary {
        Summary("Play \(\.$console)")
    }

    @MainActor
    func perform() async throws -> some IntentResult {
        // Cold launch: remembered consoles show offline until a search hears them.
        if !library.hasScanned { await library.scan() }
        guard let id = console?.id ?? library.quickPlayTarget?.id else {
            throw PlayError.noChoice
        }
        if let c = library.console(id), c.remotePlayIsOff, library.liveStream(id) == nil {
            throw PlayError.remotePlayOff(c.name)
        }
        guard library.requestPlay(id) else { throw PlayError.notFound }
        return .result()
    }
}

private enum PlayError: Error, CustomLocalizedStringResourceConvertible {
    case noChoice
    case notFound
    case remotePlayOff(String)

    var localizedStringResource: LocalizedStringResource {
        switch self {
        case .noChoice: "Choose which PlayStation to play."
        case .remotePlayOff(let name): "Turn on Remote Play on \(name) first."
        case .notFound: "Couldn’t find that PlayStation. Make sure it’s on and on the same Wi-Fi."
        }
    }
}

/// Stops the open game, as Stop Playing does in the Game menu, or with `turnOff` puts the
/// console into rest mode too.
struct StopPlayingIntent: AppIntent {
    static let title: LocalizedStringResource = "Stop Playing"
    static let description = IntentDescription("Stops the game playing in Couchjet, and can turn the PlayStation off.")

    @Parameter(title: "Turn Off PlayStation", default: false)
    var turnOff: Bool

    @Dependency private var library: Library

    init() {}
    init(turnOff: Bool) { self.turnOff = turnOff }

    static var parameterSummary: some ParameterSummary {
        Summary("Stop playing") { \.$turnOff }
    }

    @MainActor
    func perform() async throws -> some IntentResult {
        try library.perform(turnOff ? .turnOff : .stop).check()
        return .result()
    }
}

/// Mutes or unmutes the microphone in the open game. Sets it, never toggles: "mute" while muted
/// stays muted.
struct SetMicrophoneIntent: AppIntent {
    static let title: LocalizedStringResource = "Mute Microphone"
    static let description = IntentDescription("Mutes or unmutes your microphone in the game playing in Couchjet.")

    @Parameter(title: "Muted", default: true)
    var muted: Bool

    @Dependency private var library: Library

    init() {}
    init(muted: Bool) { self.muted = muted }

    static var parameterSummary: some ParameterSummary {
        Summary("Microphone muted: \(\.$muted)")
    }

    @MainActor
    func perform() async throws -> some IntentResult {
        try library.setMicMuted(muted).check()
        return .result()
    }
}

/// Mutes or unmutes the open game's sound on this device. Sets it, never toggles.
struct SetGameSoundIntent: AppIntent {
    static let title: LocalizedStringResource = "Mute Game Sound"
    static let description = IntentDescription("Mutes or unmutes the sound of the game playing in Couchjet.")

    @Parameter(title: "Muted", default: true)
    var muted: Bool

    @Dependency private var library: Library

    static var parameterSummary: some ParameterSummary {
        Summary("Game sound muted: \(\.$muted)")
    }

    @MainActor
    func perform() async throws -> some IntentResult {
        try library.setSoundMuted(muted).check()
        return .result()
    }
}

#if os(macOS)
/// Puts the open game into Picture in Picture, or back into its window.
struct TogglePictureInPictureIntent: AppIntent {
    static let title: LocalizedStringResource = "Picture in Picture"
    static let description = IntentDescription("Moves the game playing in Couchjet into Picture in Picture, or back.")

    @Dependency private var library: Library

    @MainActor
    func perform() async throws -> some IntentResult {
        try library.perform(.pictureInPicture).check()
        return .result()
    }
}
#endif

private struct StreamActionError: Error, CustomLocalizedStringResourceConvertible {
    let message: String
    var localizedStringResource: LocalizedStringResource { "\(message)" }
}

private extension StreamOutcome {
    func check() throws {
        if self != .done { throw StreamActionError(message: message) }
    }
}

struct CouchjetShortcuts: AppShortcutsProvider {
    static var appShortcuts: [AppShortcut] {
        AppShortcut(
            intent: PlayConsoleIntent(),
            phrases: [
                "Play my PlayStation with \(.applicationName)",
                "Play PS5 with \(.applicationName)",
                "Play PS4 with \(.applicationName)",
                "Wake my PlayStation with \(.applicationName)",
                "Play \(\.$console) with \(.applicationName)",
            ],
            shortTitle: "Play PlayStation",
            systemImageName: "playstation.logo"
        )
        AppShortcut(
            intent: StopPlayingIntent(),
            phrases: ["Stop playing with \(.applicationName)"],
            shortTitle: "Stop Playing",
            systemImageName: "stop.fill"
        )
        AppShortcut(
            intent: StopPlayingIntent(turnOff: true),
            phrases: ["Stop playing and turn off my PlayStation with \(.applicationName)"],
            shortTitle: "Stop and Turn Off",
            systemImageName: "power"
        )
        AppShortcut(
            intent: SetMicrophoneIntent(muted: true),
            phrases: ["Mute my microphone with \(.applicationName)"],
            shortTitle: "Mute Microphone",
            systemImageName: "mic.slash"
        )
        AppShortcut(
            intent: SetMicrophoneIntent(muted: false),
            phrases: ["Unmute my microphone with \(.applicationName)"],
            shortTitle: "Unmute Microphone",
            systemImageName: "mic"
        )
    }
}
