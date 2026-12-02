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
    }
}
