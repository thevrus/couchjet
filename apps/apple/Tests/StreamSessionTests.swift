import Foundation
import Synchronization
import Testing
@testable import Couchjet

/// An engine the test drives: `connect` hands back a stream whose events the test sends.
private final class ScriptedEngine: RemotePlayEngine {
    private let state = Mutex<(events: AsyncThrowingStream<SessionEvent, Error>.Continuation?,
                               passcodes: [String], pictures: [StreamOptions])>((nil, [], []))

    var passcodes: [String] { state.withLock { $0.passcodes } }
    var pictures: [StreamOptions] { state.withLock { $0.pictures } }

    func send(_ event: SessionEvent) { _ = state.withLock { $0.events }?.yield(event) }
    func end(_ error: Error? = nil) {
        let c = state.withLock { $0.events }
        if let error { c?.finish(throwing: error) } else { c?.finish() }
    }

    func connect(_ console: Console, options: StreamOptions) -> AsyncThrowingStream<SessionEvent, Error> {
        let (stream, continuation) = AsyncThrowingStream<SessionEvent, Error>.makeStream()
        state.withLock { $0.events = continuation }
        return stream
    }

    func submitPasscode(_ id: Console.ID, _ passcode: String) async throws {
        state.withLock { $0.passcodes.append(passcode) }
    }

    func changePicture(_ id: Console.ID, _ options: StreamOptions) async -> Bool {
        state.withLock { $0.pictures.append(options) }
        return true
    }

    func discover() async throws -> [Console] { [] }
    func probe(address: String) async throws -> Console { throw EngineError.noAnswer(address) }
    func pair(_ id: Console.ID, pin: String, accountID: String?) async throws {}
    func measure(_ id: Console.ID) async throws -> LinkInfo { throw EngineError.noAnswer(id) }
    func rest(_ id: Console.ID) async throws {}
    func lastFrame(_ id: Console.ID, final: Bool) async -> Data? { nil }
}

@MainActor
private struct Harness {
    let engine = ScriptedEngine()
    let library: Library
    let session = StreamSession()
    let console = Console(id: "ps5-test", name: "Test PS5", model: .ps5, address: "10.0.0.2", firmware: "",
                          state: .ready, runningApp: nil, isPaired: true, link: nil)
    let run: Task<Void, Never>

    init() async {
        library = Library(engine: engine, memory: nil)
        let (session, console, library) = (session, console, library)
        run = Task { await session.run(console, options: StreamOptions(), library: library) }
        // `run` has subscribed once the engine holds the stream's continuation.
        await until { [engine] in engine.hasStream }
    }

    func send(_ event: SessionEvent) async {
        engine.send(event)
        // Events are consumed on the main actor in order; let the consumer catch up.
        for _ in 0..<20 { await Task.yield() }
    }
}

private extension ScriptedEngine {
    var hasStream: Bool { state.withLock { $0.events != nil } }
}

/// Waits (at most 2 s) for `condition`, for work the session does on its own task.
@MainActor
private func until(_ condition: @MainActor () -> Bool) async {
    let deadline = ContinuousClock.now + .seconds(2)
    while !condition(), ContinuousClock.now < deadline {
        try? await Task.sleep(for: .milliseconds(5))
    }
}

private let good = EngineNetCheck(grade: .great, fix: .none, advice: "Great: wired, 2 ms", rttMs: nil, mtu: 0, lossPct: 0, jitterMs: 0)
private let busy = EngineNetCheck(grade: .poor, fix: .wifiBusy, advice: "Wi-Fi is busy: move closer to the router or use 5 GHz.", rttMs: nil, mtu: 0, lossPct: 0, jitterMs: 0)

@MainActor
struct StreamSessionTests {
    /// Without it the host app would start the real engine and read the saved console list.
    @Test func theHostAppRunsOnTheMockEngine() {
        #expect(ProcessInfo.processInfo.environment["COUCHJET_MOCK"] != nil)
    }

    /// The engine measures once per stream; after a drop the old verdict would describe a link
    /// that is gone, so it clears until the new stream's arrives. The console page keeps the latest.
    @Test func aReconnectDropsTheOldVerdictUntilTheNewStreamMeasures() async {
        let h = await Harness()
        await h.send(.connecting)
        await h.send(.streaming)
        await h.send(.netCheck(good))
        #expect(h.session.phase == .streaming)
        #expect(h.session.netCheck == good)

        await h.send(.reconnecting)
        #expect(h.session.phase == .reconnecting)
        #expect(h.session.netCheck == nil)
        #expect(h.library.verdicts[h.console.id] == good)

        await h.send(.streaming)
        await h.send(.netCheck(busy))
        #expect(h.session.phase == .streaming)
        #expect(h.session.netCheck == busy)
        #expect(h.library.verdicts[h.console.id] == busy)
        h.engine.end()
    }

    /// Stats count only while the picture is up; the game lands on the console's page when it ends.
    @Test func theGameIsSummedWhileStreamingAndKeptForTheConsolePage() async {
        let h = await Harness()
        let second = EngineStats(rttMs: 20, fpsNet: 0, fpsPresented: 60, fpsGenerated: 0, mbps: 0, lossPct: 0, framesDropped: 0, assemblyMs: 0, decodeMs: 0, glassMs: 0, framegenBehind: false)
        await h.send(.connecting)
        await h.send(.stats(second))
        await h.send(.streaming)
        await h.send(.netCheck(busy))
        for _ in 0..<10 { await h.send(.stats(second)) }
        await h.send(.reconnecting)
        await h.send(.stats(second))
        #expect(h.session.summary.line().contains("1 reconnect"))
        #expect(h.library.lastGames[h.console.id] == nil)

        h.engine.end()
        await until { h.session.phase == .ended }
        let game = h.library.lastGames[h.console.id]
        #expect(game?.line() == "10 s · 20 ms average delay · no frames dropped · 1 reconnect")
        #expect(game?.cause() == busy.advice)
    }

    /// A Picture change reports as reconnecting: the summary must not count it as a dropped link.
    @Test func aPictureChangeIsNotCountedAsAReconnect() async {
        let h = await Harness()
        await h.send(.connecting)
        await h.send(.streaming)
        #expect(await h.session.changePicture(StreamOptions(resolution: 720), console: h.console.id, library: h.library))
        await h.send(.reconnecting)
        await h.send(.streaming)
        #expect(!h.session.summary.line().contains(" reconnect"))
        await h.send(.reconnecting)
        #expect(h.session.summary.line().contains("1 reconnect"))
        h.engine.end()
    }

    /// The passcode sheet follows the console: asked, checking once sent, gone when the picture comes.
    @Test func thePasscodePromptReachesTheEngineAndClosesWhenThePictureArrives() async {
        let h = await Harness()
        await h.send(.connecting)
        await h.send(.passcodeNeeded(wrong: false))
        #expect(h.session.passcode == .asking(wrong: false))

        h.session.submitPasscode("1234", console: h.console.id, library: h.library)
        #expect(h.session.passcode == .checking)
        await until { h.engine.passcodes == ["1234"] }
        #expect(h.engine.passcodes == ["1234"])

        await h.send(.passcodeNeeded(wrong: true))
        #expect(h.session.passcode == .asking(wrong: true))

        await h.send(.streaming)
        #expect(h.session.passcode == nil)
        h.engine.end()
    }

    /// A Picture or HDR change restarts a running stream; mid-connect there is nothing to restart.
    @Test func aPictureChangeGoesToTheEngineOnlyWhileStreaming() async {
        let h = await Harness()
        let sharp = StreamOptions(resolution: 1080, highQuality: true)
        await h.send(.connecting)
        #expect(await h.session.changePicture(sharp, console: h.console.id, library: h.library) == false)
        #expect(h.engine.pictures.isEmpty)

        await h.send(.streaming)
        #expect(await h.session.changePicture(sharp, console: h.console.id, library: h.library))
        #expect(h.engine.pictures == [sharp])
        h.engine.end()
    }

    @Test func theEngineEndingCleanlyEndsTheSession() async {
        let h = await Harness()
        await h.send(.streaming)
        h.engine.end()
        await h.run.value
        #expect(h.session.phase == .ended)
    }

    @Test func theEngineFailingShowsWhy() async {
        let h = await Harness()
        await h.send(.connecting)
        let error = EngineError.noAnswer("Test PS5")
        h.engine.end(error)
        await h.run.value
        #expect(h.session.phase == .failed(title: "Couldn’t connect", message: error.localizedDescription))
    }

    /// Over the internet there are two steps before connecting, and a drop is final.
    @Test func aGameOverTheInternetShowsItsStepsAndSaysWhenItDropped() async {
        let h = await Harness()
        await h.send(.askingPSN)
        #expect(h.session.phase == .connecting && h.session.reaching == .askingPSN)
        await h.send(.findingPath)
        #expect(h.session.reaching == .findingPath)
        await h.send(.connecting)
        #expect(h.session.reaching == nil)
        await h.send(.streaming)

        let error = EngineError.internetDropped("Test PS5")
        h.engine.end(error)
        await h.run.value
        #expect(h.session.phase == .failed(title: "Connection lost", message: error.localizedDescription))
    }
}

/// An engine with a fixed answer from this network and from the account.
private struct AccountEngine: RemotePlayEngine {
    var found: [Console] = []
    /// nil: no sign-in is kept.
    var linked: [InternetConsole]? = []

    func discover() async throws -> [Console] { found }
    func internetConsoles() async throws -> [InternetConsole] {
        guard let linked else { throw EngineError.signInNeeded }
        return linked
    }
    func probe(address: String) async throws -> Console { throw EngineError.noAnswer(address) }
    func pair(_ id: Console.ID, pin: String, accountID: String?) async throws {}
    func measure(_ id: Console.ID) async throws -> LinkInfo { throw EngineError.noAnswer(id) }
    func connect(_ console: Console, options: StreamOptions) -> AsyncThrowingStream<SessionEvent, Error> {
        AsyncThrowingStream { $0.finish() }
    }
    func rest(_ id: Console.ID) async throws {}
    func submitPasscode(_ id: Console.ID, _ passcode: String) async throws {}
    func lastFrame(_ id: Console.ID, final: Bool) async -> Data? { nil }
}

@MainActor
struct InternetPlayTests {
    private let home = Console(id: "aabbccddeeff", name: "Living Room", model: .ps5, address: "10.0.0.2", firmware: "",
                               state: .ready, runningApp: nil, isPaired: true, link: nil)
    private let atHome = InternetConsole(id: "duid-1", name: "living room", remotePlay: true)
    private let cabin = InternetConsole(id: "duid-2", name: "Cabin", remotePlay: true)

    private func searched(_ engine: AccountEngine, memory: UserDefaults? = nil) async -> Library {
        let library = Library(engine: engine, memory: memory)
        await library.scan()
        await until { library.account != .unknown }
        return library
    }

    /// A store of its own, holding the list a previous launch left. Emptied first, so a run
    /// leaves one small file per test at most.
    private func remembering(_ consoles: [Console], test: String) -> UserDefaults {
        let name = "dev.couchjet.tests.\(test)"
        let memory = UserDefaults(suiteName: name)!
        memory.removePersistentDomain(forName: name)
        memory.set(KnownConsoles.encode(consoles), forKey: "library.consoles")
        return memory
    }

    /// This network first: a console that answers here plays here, whatever the account says.
    @Test func aConsoleThatAnswersHerePlaysHereAndOneThatDoesNotPlaysOverTheInternet() async {
        let library = await searched(AccountEngine(found: [home], linked: [atHome, cabin]))

        #expect(library.consoles.map(\.name) == ["Living Room", "Cabin"])
        guard library.consoles.count == 2 else { return }
        #expect(!library.consoles[0].playsOverInternet)
        #expect(library.consoles[1].playsOverInternet && library.consoles[1].canPlay)

        // Away from home the next time: the same entry goes over the internet.
        let away = await searched(AccountEngine(found: [], linked: [atHome]), memory: remembering([home], test: "away"))
        #expect(away.consoles.map(\.id) == [home.id])
        #expect(away.consoles.first?.playsOverInternet == true)
    }

    @Test func withoutASignInNothingPlaysOverTheInternetAndTheOfferCanBeDismissed() async {
        let library = await searched(AccountEngine(found: [], linked: nil), memory: remembering([home], test: "signedOut"))

        #expect(library.account == .signedOut)
        guard let console = library.consoles.first else { return }
        #expect(!console.canPlay)
        #expect(library.offersSignIn(for: console))
        library.dismissSignInOffer()
        #expect(!library.offersSignIn(for: console))
    }

    /// A set-up console that missed one search is asked again at its address before the game
    /// goes over the internet; only silence there sends it through PlayStation Network.
    @Test func aSetUpConsoleIsAskedOnThisNetworkBeforeGoingOverTheInternet() async {
        var away = home
        away.state = .unreachable
        away.internet = atHome

        #expect(await LANEngine.route(for: away, hasKeys: true) { true } == .thisNetwork)
        #expect(await LANEngine.route(for: away, hasKeys: true) { false } == .internet("duid-1"))
        // Never set up here: there is nothing to ask this network with.
        #expect(await LANEngine.route(for: away, hasKeys: false) { true } == .internet("duid-1"))
        // Answered the search: this network, whatever the account says.
        var here = home
        here.internet = atHome
        #expect(await LANEngine.route(for: here, hasKeys: true) { false } == .thisNetwork)
        #expect(await LANEngine.route(for: home, hasKeys: false) { false } == .none)
    }

    /// Play Over the Internet: from home, through the account, without asking this network first.
    /// Only a console the account knows can go that way.
    @Test func playOverInternetUsesTheAccountEvenAtHome() async {
        var here = home
        here.internet = atHome
        #expect(await LANEngine.route(for: here, hasKeys: true, overInternet: true) { true } == .internet("duid-1"))
        #expect(await LANEngine.route(for: home, hasKeys: true, overInternet: true) { true } == .thisNetwork)
    }

    /// A Play Over the Internet that no new game window took (one was already open) lapses:
    /// a later Play goes the usual way.
    @Test func anUntakenInternetRequestLapses() async {
        let library = await searched(AccountEngine(found: [home], linked: [atHome]))
        let here = library.consoles.first { $0.name == "Living Room" }!
        #expect(library.canPlayOverInternet(here))
        let t0 = Date(timeIntervalSince1970: 1_000)
        library.requestPlayOverInternet(here.id, now: t0)
        #expect(library.takeInternetRequest(here.id, now: t0.addingTimeInterval(1)))
        #expect(!library.takeInternetRequest(here.id, now: t0.addingTimeInterval(2)), "taken once")
        library.requestPlayOverInternet(here.id, now: t0)
        #expect(!library.takeInternetRequest(here.id, now: t0.addingTimeInterval(Library.internetRequestLifetime + 1)))
    }

    /// Names are all that tie a console here to one on the account. Two of a name on either
    /// side can't be told apart, so the account's consoles are listed on their own instead.
    @Test func consolesThatShareANameAreNotMatchedToTheAccount() async {
        var twin = home
        twin.state = .unreachable
        let other = InternetConsole(id: "duid-3", name: "Living Room", remotePlay: true)
        let library = await searched(AccountEngine(linked: [atHome, other]), memory: remembering([twin], test: "twins"))

        #expect(library.consoles.count == 3)
        #expect(library.consoles.first?.id == home.id && library.consoles.first?.internet == nil)
        #expect(library.consoles.dropFirst().map(\.internet) == [atHome, other])
        // The kept id is a digest: the account's id for the console is in memory only.
        #expect(library.consoles.dropFirst().allSatisfy { $0.isInternetOnly && !$0.id.contains("duid") })
    }

    /// A lone console on this network is the one-press play, even with others playable over the
    /// internet. An account console with Remote Play off isn't listed at all.
    @Test func onePressPlayPrefersTheConsoleOnThisNetwork() async {
        let off = InternetConsole(id: "duid-4", name: "Lake House", remotePlay: false)
        let library = await searched(AccountEngine(found: [home], linked: [cabin, off]))
        library.selection = nil

        #expect(!library.consoles.contains { $0.name == off.name })
        #expect(library.quickPlayTarget?.id == home.id)
    }

    /// A console set up here, taken off the list while away, is only hidden as an account
    /// console when that entry is removed too, and comes back once it answers here again.
    @Test func removingAConsoleHidesOnlyItsAccountEntryUntilItAnswersHereAgain() async {
        let memory = remembering([home], test: "rehide")
        let library = await searched(AccountEngine(linked: [atHome]), memory: memory)
        library.remove(home.id)
        await library.scan()
        #expect(library.consoles.map(\.isInternetOnly) == [true])
        if let id = library.consoles.first?.id { library.remove(id) }
        await library.scan()
        #expect(library.consoles.isEmpty)

        // Home again, then away again: the account's way to it is back.
        let atHomeAgain = await searched(AccountEngine(found: [home], linked: [atHome]), memory: memory)
        #expect(atHomeAgain.consoles.map(\.id) == [home.id])
        let awayAgain = await searched(AccountEngine(linked: [atHome]), memory: memory)
        #expect(awayAgain.consoles.first?.playsOverInternet == true)
    }

    /// PlayStation Network refusing the sign-in as a game starts signs the library out, and the
    /// failure offers to sign in.
    @Test func aRefusedSignInDuringPlaySignsTheLibraryOut() async {
        let h = await Harness()
        await h.send(.askingPSN)
        h.engine.end(EngineError.signInNeeded)
        await h.run.value

        #expect(h.session.needsSignIn)
        #expect(h.library.account == .signedOut)
    }

    /// Taken off the list, an account console stays off through later searches and launches.
    @Test func aRemovedAccountConsoleIsNotOfferedAgain() async {
        let memory = remembering([], test: "removed")
        let library = await searched(AccountEngine(linked: [cabin]), memory: memory)
        #expect(library.consoles.map(\.name) == ["Cabin"])
        if let id = library.consoles.first?.id { library.remove(id) }
        await library.scan()
        #expect(library.consoles.isEmpty)

        let relaunched = await searched(AccountEngine(linked: [cabin]), memory: memory)
        #expect(relaunched.consoles.isEmpty)
        // Asking from the empty library brings it back.
        await relaunched.searchAgain()
        await until { !relaunched.consoles.isEmpty }
        #expect(relaunched.consoles.map(\.name) == ["Cabin"])
    }
}
