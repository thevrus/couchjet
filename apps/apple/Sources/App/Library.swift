import SwiftUI

@Observable @MainActor
final class Library {
    let engine: any RemotePlayEngine
    /// Where the console list and the last selection are kept between launches; nil keeps nothing.
    private let memory: UserDefaults?
    private static let consolesKey = "library.consoles"
    private static let selectionKey = "library.selection"
    private static let lastPlayedKey = "library.lastPlayed"
    private static let hiddenInternetKey = "library.hiddenInternet"
    private static let signInOfferKey = "library.signInOfferDismissed"
    private static let welcomedKey = "library.welcomed"

    /// First launch, nothing known yet: the library opens on a page that says what the console
    /// needs before the first search, and that the system is about to ask about the local
    /// network.
    private(set) var needsWelcome = false

    /// The welcome page's button: from here on the library searches as it opens.
    func finishWelcome() {
        memory?.set(true, forKey: Self.welcomedKey)
        needsWelcome = false
    }

    /// Whether the system lets Couchjet onto the local network at all.
    let network: LocalNetworkAccess

    private(set) var consoles: [Console] = [] {
        didSet {
            // The empty library searches again and again; only a change is worth a write.
            if consoles != oldValue { memory?.set(KnownConsoles.encode(consoles), forKey: Self.consolesKey) }
            // Siri and Spotlight match "Play <console>" against these names; tell them only on a change.
            if Self.shortcutNames(oldValue) != Self.shortcutNames(consoles) {
                CouchjetShortcuts.updateAppShortcutParameters()
            }
        }
    }

    /// What the Play shortcut offers: set-up consoles, as `ConsoleQuery` suggests them.
    private static func shortcutNames(_ list: [Console]) -> [String] {
        list.filter(\.isPaired).map { "\($0.id) \($0.name)" }
    }
    /// The picture each console's page opens on: the last frame of its last session.
    let lastFrames = LastFrames()
    private(set) var isScanning = false
    private(set) var hasScanned = false
    private(set) var testing: Set<Console.ID> = []
    /// The engine's verdict from each console's latest session in this run of the app: measured
    /// on the real stream, so the console's page prefers it to the quick check. Not kept between
    /// launches, where a different network would make it wrong.
    private(set) var verdicts: [Console.ID: NetCheck] = [:]
    func remember(_ check: NetCheck, for id: Console.ID) { verdicts[id] = check }
    /// Each console's last game in this run of the app, summed up for its page.
    private(set) var lastGames: [Console.ID: SessionSummary] = [:]
    func remember(_ game: SessionSummary, for id: Console.ID) { lastGames[id] = game }
    /// The console a stream was last started on (not the one merely highlighted in the list); the
    /// widget's Play button plays it when no name is set. Kept in the app's own defaults.
    private(set) var lastPlayedID: Console.ID? {
        didSet { memory?.set(lastPlayedID, forKey: Self.lastPlayedKey) }
    }
    /// A line for the library to show once, from something started outside it (the widget).
    var notice: String?
    var selection: Console.ID? {
        didSet { memory?.set(selection, forKey: Self.selectionKey) }
    }
    var pairingTarget: Console?
    var isAddingConsole = false
    /// The PlayStation Network sign-in sheet, opened from the library's own offers.
    var isSigningIn = false

    // MARK: Play over the internet

    /// What is known of the PlayStation Network sign-in kept on this device.
    enum Account: Equatable {
        /// Not asked yet, or PlayStation Network didn't answer.
        case unknown
        case signedOut
        case signedIn
    }

    private(set) var account = Account.unknown
    /// The account's consoles, as last listed. Those that don't answer on this network play
    /// over the internet (`routed`).
    private var linked: [InternetConsole] = []
    /// Account consoles the person took off the list, by list id (`Console.internetOnlyID`, a
    /// digest): not offered again until they sign in again, ask for a new search from the empty
    /// library, or the console answers on this network.
    private var hiddenInternet: Set<String> {
        didSet { memory?.set(hiddenInternet.sorted(), forKey: Self.hiddenInternetKey) }
    }
    /// "Not Now" on the sign-in offer under a console that doesn't answer.
    private(set) var signInOfferDismissed: Bool {
        didSet { memory?.set(signInOfferDismissed, forKey: Self.signInOfferKey) }
    }
    @ObservationIgnored private var accountTask: Task<Void, Never>?
    @ObservationIgnored private var accountWatch: Task<Void, Never>?

    /// A set-up console doesn't answer and no sign-in is kept: signing in would let it play
    /// over the internet. Offered once the search is done, until dismissed.
    func offersSignIn(for c: Console) -> Bool {
        account == .signedOut && !signInOfferDismissed && hasScanned && !isScanning
            && c.isPaired && c.state == .unreachable && liveStream(c.id) == nil
    }

    func dismissSignInOffer() { signInOfferDismissed = true }

    /// Asks PlayStation Network for the account's consoles, off to the side of the search on
    /// this network: it can take longer, and the list updates when it answers.
    private func refreshAccount() {
        accountTask?.cancel()
        accountTask = Task {
            do {
                let found = try await engine.internetConsoles()
                if Task.isCancelled { return }
                linked = found
                account = .signedIn
            } catch EngineError.signInNeeded {
                if Task.isCancelled { return }
                linked = []
                account = .signedOut
            } catch {
                // PlayStation Network didn't answer: keep what the last answer said.
                return
            }
            settle { $0 }
        }
    }

    /// A sign-in or sign-out just happened (`Pairing.accountChanged`).
    private func accountChanged(signedIn: Bool) async {
        if signedIn {
            // A fresh sign-in is a fresh start: offer the account's consoles again.
            hiddenInternet = []
            signInOfferDismissed = false
            refreshAccount()
        } else {
            signInLapsed()
        }
    }

    /// After a sign-in: waits, 5 s at most, until the account's consoles are listed again.
    func signedInSettled() async {
        let deadline = ContinuousClock.now + .seconds(5)
        while account != .signedIn, ContinuousClock.now < deadline {
            try? await Task.sleep(for: .milliseconds(50))
        }
    }

    /// The sign-in is gone: signed out here, or PlayStation Network refused it as a game was
    /// starting. Nothing plays over the internet until the next sign-in.
    func signInLapsed() {
        accountTask?.cancel()
        linked = []
        account = .signedOut
        settle { $0 }
    }

    /// Console names compare without case, accents or the curly apostrophe: the PlayStation's
    /// "Ann’s PS5" and a typed "Ann's PS5" are one name.
    static func sameName(_ a: String, _ b: String) -> Bool {
        func straight(_ s: String) -> String { s.replacingOccurrences(of: "\u{2019}", with: "'") }
        return straight(a).compare(straight(b), options: [.caseInsensitive, .diacriticInsensitive]) == .orderedSame
    }

    /// The list with the account folded in. A console has one name on its own network and on
    /// the account, and nothing else ties the two together, so a console here takes the
    /// account's way to it only when that name is one console here and one on the account.
    /// Every other account console is listed on its own, to be played over the internet.
    /// What this can't tell apart: a friend's console set up on this device that has the same
    /// name as the one console on the account. Away from the friend's network, Play on that
    /// entry would start the account's own console.
    /// Not before the first search is done: until then a console that is about to answer here
    /// would read as away.
    private func routed(_ list: [Console]) -> [Console] {
        guard hasScanned else { return list }
        let met = list.filter { !$0.isInternetOnly }
        // Answering on this network again: whatever was taken off the list under its name is
        // offered again the next time it is away.
        for console in linked where met.contains(where: { $0.state != .unreachable && Self.sameName($0.name, console.name) }) {
            hiddenInternet.remove(Console.internetOnlyID(console.id))
        }
        var mine: [Console.ID: InternetConsole] = [:]
        for console in linked {
            let here = met.filter { Self.sameName($0.name, console.name) }
            let twins = linked.filter { Self.sameName($0.name, console.name) }
            if here.count == 1, twins.count == 1 { mine[here[0].id] = console }
        }
        // An account console with Remote Play off can't be played from anywhere, and only the
        // console itself can turn it on, so it isn't listed; it shows once Remote Play is on.
        let alone = linked.filter { console in
            console.remotePlay && !mine.values.contains(console)
                && !hiddenInternet.contains(Console.internetOnlyID(console.id))
        }
        var out: [Console] = []
        for var console in list {
            if console.isInternetOnly {
                // Refreshed from the account; one no longer on it stays only while a stream
                // window is open for it, playing or showing why it stopped: the window needs the entry.
                if let now = alone.first(where: { Console.internetOnlyID($0.id) == console.id }) {
                    console.name = now.name
                    console.internet = now
                } else if !streamControlsByWindow.values.contains(where: { $0.console == console.id }) {
                    continue
                }
            } else {
                console.internet = mine[console.id]
            }
            out.append(console)
        }
        for console in alone where !out.contains(where: { $0.id == Console.internetOnlyID(console.id) }) {
            out.append(Console(
                id: Console.internetOnlyID(console.id), name: console.name, model: .ps5, address: "",
                firmware: "", state: .unreachable, runningApp: nil, isPaired: false, link: nil,
                internet: console))
        }
        return out
    }

    /// A console just added by address, set up once the Add sheet has closed: iOS drops a sheet
    /// asked for while another is still up, and `pairingTarget` would then stick with no sheet.
    private var pairingAfterAdd: Console?
    /// The "…" actions as a sheet, opened from a game controller (it can't drive a menu).
    var actionsTarget: Console?
    /// Opens a stream window. Set by the library window once it appears.
    var openStream: ((Console.ID) -> Void)?
    /// A play request made before any window could open it; the library window consumes it on appear.
    var playRequest: Console.ID?
    /// Runs once the Settings sheet has gone (iPad): a game or a setup sheet can't open over it.
    @ObservationIgnored var afterSettings: (() -> Void)?
    /// Each open stream's actions, by stream window, for the Stream menu.
    var streamControlsByWindow: [UUID: StreamControls] = [:]
    /// The stream window that was key most recently.
    var activeStream: UUID?
    /// What the Stream menu acts on: the stream last in front, whichever window is key now.
    var streamControls: StreamControls? {
        activeStream.flatMap { streamControlsByWindow[$0] } ?? streamControlsByWindow.values.first
    }

    /// What the library says about a console: its session if one is open, and "Checking…" for a
    /// remembered console the first search hasn't heard from yet.
    func statusLine(_ c: Console) -> String {
        if let live = liveStream(c.id) { return live.statusLine }
        return c.state == .unreachable && !hasScanned ? "Checking…" : c.statusLine
    }

    /// The session open for this console, if one is connecting or playing.
    func liveStream(_ id: Console.ID) -> StreamControls? {
        streamControlsByWindow.values.first { $0.console == id && $0.isLive }
    }

    /// `network` nil stays off the network (tests). `startsFresh` opens on the first-launch page
    /// whatever `memory` says (the mock's `welcome`).
    init(
        engine: any RemotePlayEngine, memory: UserDefaults? = .standard,
        network: LocalNetworkAccess? = nil, startsFresh: Bool = false
    ) {
        self.engine = engine
        self.memory = memory
        self.network = network ?? LocalNetworkAccess(isLive: false)
        hiddenInternet = Set(memory?.stringArray(forKey: Self.hiddenInternetKey) ?? [])
        signInOfferDismissed = memory?.bool(forKey: Self.signInOfferKey) ?? false
        consoles = KnownConsoles.decode(memory?.data(forKey: Self.consolesKey))
        let last = memory?.string(forKey: Self.selectionKey)
        selection = consoles.first { $0.id == last }?.id ?? consoles.first?.id
        lastPlayedID = memory?.string(forKey: Self.lastPlayedKey)
        // Someone with a console or a sign-in from before has been here: no welcome for them.
        let known = !consoles.isEmpty || Pairing.accountID != nil
        if known { memory?.set(true, forKey: Self.welcomedKey) }
        needsWelcome = startsFresh || memory.map { !known && !$0.bool(forKey: Self.welcomedKey) } ?? false
        // Just allowed: look now instead of at the next turn.
        self.network.allowedAgain = { [weak self] in Task { await self?.scanNetwork() } }
        accountWatch = Task { [weak self] in
            let changes = NotificationCenter.default.notifications(named: Pairing.accountChanged)
                .map { $0.object as? Bool ?? false }
            for await signedIn in changes { await self?.accountChanged(signedIn: signedIn) }
        }
    }

    var selected: Console? { selection.flatMap(console) }

    func console(_ id: Console.ID) -> Console? {
        consoles.first { $0.id == id }
    }

    private var scanTask: Task<Void, Never>?

    /// Discovers consoles on this network and, with a sign-in kept, lists the account's for play
    /// over the internet. A call during a scan in flight waits for that scan instead of returning early.
    func scan() async {
        if scanTask == nil { refreshAccount() }
        await scanNetwork()
    }

    /// This network only: the empty library repeats it, and PlayStation Network shouldn't be
    /// asked that often.
    private func scanNetwork() async {
        if let scanTask { return await scanTask.value }
        let task = Task { await performScan() }
        scanTask = task
        await task.value
        scanTask = nil
    }

    /// For the library with no console in it, until cancelled: asks this network again every
    /// 5 s for the first minute, then every 30 s (on iPad each ask is a few hundred packets),
    /// so a console that is turned on shows up by itself. Waits while a sheet is up or Local
    /// Network is turned off, and watches for that being turned off or back on.
    func keepSearchingWhileEmpty() async {
        guard !needsWelcome else { return }
        var asked = 0
        while !Task.isCancelled, consoles.isEmpty {
            network.watch()
            if hasScanned, !isSheetOpen, !network.isDenied {
                await scanNetwork()
                asked += 1
            }
            try? await Task.sleep(for: .seconds(asked < 12 && !network.isDenied ? 5 : 30))
        }
    }

    /// "Search Again" on the empty library: a deliberate ask, so consoles taken off the list
    /// are offered again.
    func searchAgain() async {
        hiddenInternet = []
        network.restart()
        await scan()
    }

    private func performScan() async {
        isScanning = true
        defer {
            isScanning = false
            hasScanned = true
        }
        // What this search asks about; changes made while it runs (Remove, Add) are kept.
        let asked = consoles
        // Each remembered console is also asked at its last address, at the same time as the
        // broadcast: a console added by number may not answer a broadcast.
        async let broadcast = try? engine.discover()
        // (A console known only from the account has no address to ask at.)
        let probed = await probe(Set(asked.map(\.address).filter { !$0.isEmpty }))
        // Discovery failed: nothing is known about the consoles that didn't answer a probe.
        let discovered = await broadcast
        let found = (discovered ?? []) + probed.filter { p in
            !(discovered ?? []).contains { KnownConsoles.same($0, p) }
        }
        let live = Set(consoles.map(\.id).filter { liveStream($0) != nil })
        // From here on, a console that didn't answer may be offered over the internet.
        hasScanned = true
        settle { KnownConsoles.merge(found, into: $0, asked: discovered == nil ? [] : asked, live: live) }
    }

    private func probe(_ addresses: Set<String>) async -> [Console] {
        await withTaskGroup(of: Console?.self) { group in
            for address in addresses {
                group.addTask { [engine] in try? await engine.probe(address: address) }
            }
            var out: [Console] = []
            for await case let c? in group { out.append(c) }
            return out
        }
    }

    /// Applies a list change; a selected entry merged into another stays selected.
    private func settle(_ change: ([Console]) -> [Console]) {
        let old = selected
        let before = consoles
        withAnimation(.smooth) { consoles = routed(change(consoles)) }
        // A console added by address takes its own id once discovery tells it; its verdict follows.
        for gone in before where console(gone.id) == nil {
            guard let check = verdicts.removeValue(forKey: gone.id) else { continue }
            if let now = consoles.first(where: { KnownConsoles.same($0, gone) }) { verdicts[now.id] = check }
        }
        for gone in before where console(gone.id) == nil {
            guard let game = lastGames.removeValue(forKey: gone.id) else { continue }
            if let now = consoles.first(where: { KnownConsoles.same($0, gone) }) { lastGames[now.id] = game }
        }
        if let old, console(old.id) == nil {
            // Also a console known from the account that has now answered here, under its own id.
            selection = (consoles.first { KnownConsoles.same($0, old) }
                ?? consoles.first { old.isInternetOnly && Self.sameName($0.name, old.name) })?.id
        }
        if selection.flatMap(console) == nil { selection = consoles.first?.id }
        if let last = lastPlayedID, console(last) == nil {
            lastPlayedID = Self.remapped(last, before: before, after: consoles)
        }
    }

    func add(address: String) async throws {
        let found: Console
        do {
            found = try await engine.probe(address: address)
        } catch {
            // No address can answer while the system keeps Couchjet off the network.
            throw network.isDenied ? EngineError.localNetworkOff : error
        }
        settle { KnownConsoles.merge([found], into: $0) }
        // Added from the welcome page's menu: the library now has a console, so searching starts.
        if needsWelcome { finishWelcome() }
        let added = consoles.first { KnownConsoles.same($0, found) } ?? found
        selection = added.id
        // Swiped away mid-search, the Add sheet has already closed: open setup now.
        if isAddingConsole { pairingAfterAdd = added } else { pairingTarget = added }
    }

    /// The Add sheet's `onDismiss`: opens setup for the console it added, if any.
    func addSheetClosed() {
        guard let added = pairingAfterAdd else { return }
        pairingAfterAdd = nil
        pairingTarget = added
    }

    func pair(_ id: Console.ID, pin: String, accountID: String? = nil) async throws {
        try await engine.pair(id, pin: pin, accountID: accountID)
        update(id) { $0.isPaired = true }
    }

    /// Setup through the signed-in account, for a console that `canPairThroughAccount`.
    func pairThroughAccount(_ console: Console) async throws {
        guard let internetID = console.internetID else { throw AccountPairingProblem.notLinked }
        try await engine.pairThroughAccount(console.id, internetID: internetID)
        update(console.id) { $0.isPaired = true }
    }

    func testConnection(_ id: Console.ID) async {
        guard !testing.contains(id) else { return }
        testing.insert(id)
        defer { testing.remove(id) }
        if let link = try? await engine.measure(id) {
            update(id) { $0.link = link }
        }
    }

    /// The console a one-press "play" should start: the selected one if it can play, else the
    /// only console that can, else the only one that can on this network.
    var quickPlayTarget: Console? {
        if let c = selected, c.canPlay { return c }
        let candidates = consoles.filter(\.canPlay)
        let here = candidates.filter { !$0.playsOverInternet }
        if candidates.count != 1, here.count == 1 { return here[0] }
        return candidates.count == 1 ? candidates[0] : nil
    }

    /// Offered when the console plays on this network but the account can also reach it:
    /// a way to try the internet path from home.
    /// Not while that console's game is on: it would only come forward.
    func canPlayOverInternet(_ console: Console) -> Bool {
        console.internetID != nil && !console.playsOverInternet && console.internet?.remotePlay != false
            && liveStream(console.id) == nil
    }

    /// The next game on this console goes through PlayStation Network. Taken by the game's window
    /// as it opens; a request no window took (one was already open) lapses, so a later Play
    /// doesn't inherit it.
    private(set) var internetRequest: (id: Console.ID, at: Date)?
    static let internetRequestLifetime: TimeInterval = 5

    func requestPlayOverInternet(_ id: Console.ID, now: Date = .now) {
        guard let c = console(id), canPlayOverInternet(c) else { return }
        internetRequest = (id, now)
        requestPlay(id)
    }

    /// Whether the game starting for `id` was asked to go over the internet; asks only once.
    func takeInternetRequest(_ id: Console.ID, now: Date = .now) -> Bool {
        defer { internetRequest = nil }
        guard let request = internetRequest else { return false }
        return request.id == id && now.timeIntervalSince(request.at) < Self.internetRequestLifetime
    }

    /// One entry point for the PS button and Shortcuts. Unpaired consoles go to setup instead.
    @discardableResult
    func requestPlay(_ id: Console.ID) -> Bool {
        guard let c = console(id) else { return false }
        selection = id
        // Already playing (a Shortcut, or the library while the game is in another Space).
        if let live = liveStream(id) {
            internetRequest = nil
            live.show()
            return true
        }
        // Nothing to start until Remote Play is turned on at the console; its page says so.
        if c.remotePlayIsOff { return false }
        // Over the internet needs no setup here: the account vouches for this device.
        guard c.isPaired || c.playsOverInternet || internetRequest?.id == id else {
            pairingTarget = c
            return true
        }
        lastPlayedID = id
        if let openStream { openStream(id) } else { playRequest = id }
        return true
    }

    /// The same console under its new id stays the last played. Never clears it: a console that is
    /// only missing for now (an account console before its list arrives; internet-only consoles
    /// aren't kept between launches) is still the one to play when it is back. `remove` clears it.
    static func remapped(_ last: Console.ID, before: [Console], after: [Console]) -> Console.ID {
        guard let gone = before.first(where: { $0.id == last }),
              let now = after.first(where: { KnownConsoles.same($0, gone) })
                ?? after.first(where: { gone.isInternetOnly && sameName($0.name, gone.name) })
        else { return last }
        return now.id
    }

    /// The `name` a widget link carries: "" when it has none, nil when it can't be a console's
    /// name (a link from outside the app is input, not something to trust).
    static func linkedName(_ url: URL) -> String? {
        let name = URLComponents(url: url, resolvingAgainstBaseURL: false)?
            .queryItems?.first { $0.name == "name" }?.value?
            .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return name.count <= 64 && !name.contains(where: \.isNewline) ? name : nil
    }

    /// The widget's Play link, `couchjet://play` with an optional `name`: plays that console, or
    /// else the one last played, or the one a one-press play would pick; with none, Couchjet just
    /// comes forward on its list.
    func play(fromLink url: URL) async {
        guard url.scheme == "couchjet", url.host == "play" else { return }
        // Not behind the first-launch page or a sheet the person is working in.
        guard !needsWelcome, !isSheetOpen else { return }
        guard let name = Self.linkedName(url) else {
            notice = "Couldn’t find that PlayStation."
            return
        }
        // Cold launch: remembered consoles show offline until a search hears them.
        if !hasScanned { await scan() }
        // After any wait: a sheet may have opened or a game started meanwhile; it stays in front.
        func blocked() -> Bool {
            if needsWelcome || isSheetOpen { return true }
            if let live = streamControlsByWindow.values.first(where: \.isLive) { live.show(); return true }
            return false
        }
        if blocked() { return }
        func pick() -> Console? {
            if !name.isEmpty { return consoles.first { Self.sameName($0.name, name) || $0.id == name } }
            return lastPlayedID.flatMap(console) ?? quickPlayTarget
        }
        var target = pick()
        if target == nil {
            // The account's consoles arrive after the first search; give them one chance.
            await accountTask?.value
            if blocked() { return }
            target = pick()
        }
        guard let target else {
            if !name.isEmpty { notice = "Couldn’t find a PlayStation called “\(name)”." }
            return
        }
        if !requestPlay(target.id) { notice = "Turn on Remote Play on \(target.name) first." }
    }

    /// Any `couchjet://` link: `play` starts a game, the rest act on the open one.
    func open(link url: URL) async {
        if let action = Self.linkedAction(url) {
            let outcome = perform(action)
            if outcome != .done { notice = outcome.message }
        } else {
            await play(fromLink: url)
        }
    }

    /// What a link like `couchjet://mic` asks of the open game; nil for `play` and anything else.
    /// A link can come from any web page or app, so it never ends a game or turns a console off:
    /// those are Shortcuts only, where the person set them up.
    static func linkedAction(_ url: URL) -> StreamAction? {
        guard url.scheme == "couchjet", let host = url.host?.lowercased(),
              let action = StreamAction(rawValue: host), action.isSafeFromLinks
        else { return nil }
        return action
    }

    /// The open game an action acts on: the one the Game menu acts on, or else any that is live.
    private var liveControls: StreamControls? {
        if let c = streamControls, c.isLive { return c }
        return streamControlsByWindow.values.first(where: \.isLive)
    }

    /// Does `action` to the open game, as its Game menu item does. `.microphone` and `.sound`
    /// toggle; `setMicMuted` and `setSoundMuted` set them.
    @discardableResult
    func perform(_ action: StreamAction) -> StreamOutcome {
        guard let c = liveControls else { return .nothingPlaying }
        switch action {
        case .stop:
            guard c.canEnd else { return .notNow }
            c.end()
        case .turnOff:
            guard c.canTurnOff else { return .notNow }
            c.endAndRest()
        case .pictureInPicture:
            guard c.canPictureInPicture || c.inPictureInPicture else { return .notNow }
            c.togglePictureInPicture()
        case .microphone:
            guard c.micMuted != nil else { return .noMicrophone }
            c.toggleMic()
        case .sound:
            c.toggleSound()
        }
        return .done
    }

    /// Mutes or unmutes voice chat; already that way is done too.
    @discardableResult
    func setMicMuted(_ muted: Bool) -> StreamOutcome {
        guard let c = liveControls else { return .nothingPlaying }
        guard let now = c.micMuted else { return .noMicrophone }
        if now != muted { c.toggleMic() }
        return .done
    }

    /// Mutes or unmutes the game's sound; already that way is done too.
    @discardableResult
    func setSoundMuted(_ muted: Bool) -> StreamOutcome {
        guard let c = liveControls else { return .nothingPlaying }
        if c.soundMuted != muted { c.toggleSound() }
        return .done
    }

    // MARK: Controller navigation

    /// The library window is key. Set by the window; L1 and R1 step through consoles only then.
    var isLibraryFrontmost = false

    /// A sheet (setup, Add Console) is up; the pad works inside it, not on the list behind.
    private var isSheetOpen: Bool { pairingTarget != nil || isAddingConsole || actionsTarget != nil || isSigningIn }

    /// The previous or next console in the list, stopping at either end.
    func moveSelection(by step: Int) {
        guard !isSheetOpen, !consoles.isEmpty else { return }
        let i = selection.flatMap { id in consoles.firstIndex { $0.id == id } } ?? 0
        let next = consoles[max(0, min(consoles.count - 1, i + step))].id
        if next != selection { selection = next }
    }

    /// Not while a session is open for it: its stream window still needs the entry.
    func canRemove(_ id: Console.ID) -> Bool { liveStream(id) == nil }

    func remove(_ id: Console.ID) {
        guard canRemove(id) else { return }
        // An account console would come straight back with the next search: keep it away.
        if console(id)?.isInternetOnly == true { hiddenInternet.insert(id) }
        withAnimation(.smooth) { consoles.removeAll { $0.id == id } }
        lastFrames.remove(for: id)
        verdicts[id] = nil
        lastGames[id] = nil
        if selection == id { selection = consoles.first?.id }
        if lastPlayedID == id { lastPlayedID = nil }
    }

    func update(_ id: Console.ID, _ change: (inout Console) -> Void) {
        guard let i = consoles.firstIndex(where: { $0.id == id }) else { return }
        withAnimation(.smooth) { change(&consoles[i]) }
    }
}

@Observable @MainActor
final class StreamSession {
    enum Phase: Equatable {
        case waking, connecting, streaming, reconnecting, ended
        case failed(title: String, message: String)

        /// Connecting, playing or reconnecting.
        var isLive: Bool {
            switch self {
            case .ended, .failed: false
            default: true
            }
        }
    }

    /// The console wants its login passcode, or is checking the one just sent.
    enum PasscodePrompt: Equatable {
        case asking(wrong: Bool)
        case checking
    }

    /// A backstop: the engine retries a dropped link itself (a try every 6 s or more, none
    /// started past 30 s) and ends the session when it gives up. This only covers an engine
    /// that never answers.
    static let reconnectGrace: Duration = .seconds(60)

    /// How often the console's page picture is refreshed while playing, so a crash or quit still
    /// leaves a recent one.
    static let frameSaveInterval: Duration = .seconds(60)

    private(set) var phase: Phase = .connecting
    private(set) var stats = StreamStats()
    private(set) var netCheck: NetCheck?
    /// This game so far, added up from the stats; saved to the library when it ends.
    private(set) var summary = SessionSummary()
    /// A Picture change is restarting the stream: its reconnect is no dropped link.
    private var changingPicture = false
    private(set) var format: VideoFormat?
    /// Over the internet, what comes before connecting: asking PlayStation Network for the
    /// console, then finding a way to it.
    enum Reaching: Equatable {
        case askingPSN, findingPath
    }

    /// Set while the console is being reached over the internet; nil from `.connecting` on.
    private(set) var reaching: Reaching?
    /// How this game reaches the console, once known: nil until it connects.
    private(set) var route: PlayRoute?
    /// The session failed because PlayStation Network wants a new sign-in: the failure screen
    /// offers it in place of Try Again.
    private(set) var needsSignIn = false
    /// Set while the console asks for its login passcode; nil once it starts, ends or fails.
    private(set) var passcode: PasscodePrompt?
    /// True while a "Stop and Turn Off" request is on its way to the console.
    private(set) var isTurningOff = false
    /// Shown briefly when the console didn't accept "turn off".
    private(set) var turnOffError: String?
    /// Receives rumble and trigger effects from the game.
    var onFeedback: (@MainActor (SessionEvent) -> Void)?

    private var consumer: Task<Void, Never>?
    private var watchdog: Task<Void, Never>?

    func run(_ console: Console, options: StreamOptions, library: Library) async {
        phase = console.state == .resting ? .waking : .connecting
        micMuted = false
        stats = StreamStats()
        netCheck = nil
        summary = SessionSummary()
        changingPicture = false
        format = nil
        passcode = nil
        reaching = nil
        needsSignIn = false
        let consumer = Task { await consume(console, options: options, library: library) }
        self.consumer = consumer
        await withTaskCancellationHandler {
            await consumer.value
        } onCancel: {
            consumer.cancel()
        }
        watchdog?.cancel()
    }

    /// Puts the console to sleep, then ends the session. Returns false (and keeps playing) if it refused.
    func endAndRest(_ console: Console, library: Library) async -> Bool {
        guard phase == .streaming, !isTurningOff else { return false }
        isTurningOff = true
        turnOffError = nil
        defer { isTurningOff = false }
        do {
            try await library.engine.rest(console.id)
        } catch {
            let message = "Couldn’t turn off \(console.name). It’s still on."
            turnOffError = message
            Task {
                try? await Task.sleep(for: .seconds(4))
                if turnOffError == message { turnOffError = nil }
            }
            return false
        }
        consumer?.cancel()
        library.update(console.id) {
            $0.state = .resting
            $0.runningApp = nil
        }
        return true
    }

    /// Voice chat muted by the player during this session.
    private(set) var micMuted = false

    private var micTask: Task<Void, Never>?

    func setMicMuted(_ muted: Bool, console: Console.ID, library: Library) {
        guard muted != micMuted else { return }
        micMuted = muted
        // In order: quick toggles (a held ⇧⌘M repeats) must end in the state the HUD shows.
        micTask = Task { [previous = micTask] in
            await previous?.value
            await library.engine.setMicMuted(console, muted)
        }
    }

    private var soundTask: Task<Void, Never>?

    /// The Sound settings, applied to the open session. In order, so the last change wins.
    func setGameSound(muted: Bool, volume: Double, console: Console.ID, library: Library) {
        soundTask = Task { [previous = soundTask] in
            await previous?.value
            await library.engine.setGameSound(console, muted: muted, volume: Float(volume))
        }
    }

    /// The window's visibility, forwarded to the engine on change.
    private var videoVisible = true

    func setVideoVisible(_ visible: Bool, console: Console.ID, library: Library) {
        guard visible != videoVisible else { return }
        videoVisible = visible
        Task { await library.engine.setVideoVisible(console, visible) }
    }

    /// A new Picture or HDR setting for the running stream; the session carries on through it.
    func changePicture(_ options: StreamOptions, console: Console.ID, library: Library) async -> Bool {
        guard phase == .streaming else { return false }
        changingPicture = true
        let changed = await library.engine.changePicture(console, options)
        if !changed { changingPicture = false }
        return changed
    }

    /// Ends the session here, before its window closes (the passcode sheet's Cancel).
    func end() {
        consumer?.cancel()
        watchdog?.cancel()
        passcode = nil
        if phase.isLive { phase = .ended }
    }

    /// Hands the passcode to the engine; the view has already cleared its copy.
    func submitPasscode(_ code: String, console: Console.ID, library: Library) {
        guard case .asking = passcode else { return }
        passcode = .checking
        Task {
            do {
                try await library.engine.submitPasscode(console, code)
            } catch {
                // Refused only when the console stopped asking; the session's end follows.
                streamLog.info("passcode not sent: the console is not asking")
            }
        }
    }

    private func consume(_ console: Console, options: StreamOptions, library: Library) async {
        route = nil
        defer {
            passcode = nil
            reaching = nil
        }
        // Once the picture is up: a save every minute, and one when the session ends.
        var frameSaver: Task<Void, Never>?
        do {
            for try await event in library.engine.connect(console, options: options) {
                // A cancelled session (watchdog, End, window closed) must not overwrite its final phase.
                if Task.isCancelled { break }
                switch event {
                case .waking: phase = .waking
                case .askingPSN:
                    reaching = .askingPSN
                    route = nil
                    phase = .connecting
                case .findingPath: reaching = .findingPath
                case .pathFound(let sameNetwork): route = sameNetwork ? .homeNetworkThroughPSN : .internet
                case .connecting:
                    if phase == .waking { library.update(console.id) { $0.state = .ready } }
                    // On this network the engine says nothing before connecting.
                    if reaching == nil, route == nil { route = .homeNetwork }
                    reaching = nil
                    phase = .connecting
                case .streaming:
                    watchdog?.cancel()
                    passcode = nil
                    changingPicture = false
                    phase = .streaming
                    if frameSaver == nil { frameSaver = saveFrames(console.id, library: library) }
                case .reconnecting:
                    // Retries may repeat this event; the grace period counts from the first one.
                    if phase != .reconnecting {
                        // The engine measures once per stream; an old verdict would mislead.
                        netCheck = nil
                        summary.restarted(linkDropped: phase == .streaming && !changingPicture)
                        phase = .reconnecting
                        startWatchdog(console.name)
                    }
                case .passcodeNeeded(let wrong):
                    // A picture change can ask mid-session: the engine bounds the wait (3 min)
                    // and reports the end, so the reconnect backstop must not cut the person off.
                    watchdog?.cancel()
                    passcode = .asking(wrong: wrong)
                case .stats(let s):
                    stats = s
                    if phase == .streaming { summary.add(s) }
                case .netCheck(let c):
                    netCheck = c
                    summary.measured(c)
                    library.remember(c, for: console.id)
                case .format(let f): format = f
                case .rumble, .triggers: onFeedback?(event)
                }
            }
            if !Task.isCancelled { phase = .ended }
        } catch {
            if !Task.isCancelled, !(error is CancellationError) {
                // A game that was up didn't fail to connect: it dropped.
                let wasPlaying = phase == .streaming || phase == .reconnecting
                if error as? EngineError == .signInNeeded {
                    needsSignIn = true
                    // No console plays over the internet until the next sign-in.
                    library.signInLapsed()
                }
                phase = .failed(title: wasPlaying ? "Connection lost" : "Couldn’t connect", message: error.localizedDescription)
            }
        }
        if summary.isWorthShowing { library.remember(summary, for: console.id) }
        // However it ended (Stop, Turn Off, the console, the link): the engine keeps the last
        // picture past the end of the stream.
        if let frameSaver {
            frameSaver.cancel()
            await saveFrame(console.id, final: true, library: library)
        }
    }

    /// Saves the picture every `frameSaveInterval` while streaming, until cancelled.
    private func saveFrames(_ id: Console.ID, library: Library) -> Task<Void, Never> {
        Task {
            while true {
                try? await Task.sleep(for: Self.frameSaveInterval)
                if Task.isCancelled { return }
                if phase == .streaming { await saveFrame(id, final: false, library: library) }
            }
        }
    }

    /// The engine encodes off the main actor; only the save happens here.
    private func saveFrame(_ id: Console.ID, final: Bool, library: Library) async {
        guard let jpeg = await library.engine.lastFrame(id, final: final) else { return }
        library.lastFrames.save(jpeg: jpeg, for: id)
    }

    private func startWatchdog(_ name: String) {
        watchdog?.cancel()
        watchdog = Task {
            try? await Task.sleep(for: Self.reconnectGrace)
            guard !Task.isCancelled, phase == .reconnecting else { return }
            phase = .failed(title: "Connection lost", message: EngineError.connectionLost(name).localizedDescription)
            consumer?.cancel()
        }
    }
}

/// What a link or a Shortcut can do to the open game, each the same as its Game menu item.
/// The raw value is the link's host for the ones a link may ask for: `couchjet://pip`,
/// `couchjet://mic`, `couchjet://sound`.
enum StreamAction: String, CaseIterable, Sendable {
    case stop
    case turnOff = "turn-off"
    case pictureInPicture = "pip"
    case microphone = "mic"
    case sound

    /// Changes nothing at the console, so a link from anywhere may ask for it.
    var isSafeFromLinks: Bool { self != .stop && self != .turnOff }
}

/// How a link or a Shortcut's action went.
enum StreamOutcome: Equatable, Sendable {
    case done
    case nothingPlaying
    /// A game is open but can't do it yet: connecting, turning off, or not on this device.
    case notNow
    case noMicrophone

    var message: String {
        switch self {
        case .done: ""
        case .nothingPlaying: "Nothing is playing."
        case .notNow: "Couldn’t do that right now."
        case .noMicrophone: "This game isn’t using your microphone."
        }
    }
}

/// What the Stream menu can do to the open stream. Published by the stream window.
struct StreamControls {
    let console: Console.ID
    /// Connecting, playing or reconnecting: not yet ended or failed.
    var isLive: Bool
    /// The picture is up (not waking, connecting or reconnecting).
    var isPlaying: Bool
    /// For the library, in place of the console's own status.
    var statusLine: String { isPlaying ? "Playing now" : "Connecting…" }
    /// Brings the stream window to the front, from any Space.
    let show: () -> Void
    var canEnd: Bool
    var canTurnOff: Bool
    var consoleName: String
    /// nil when voice chat isn't part of the session.
    var micMuted: Bool?
    let end: () -> Void
    let endAndRest: () -> Void
    let toggleMic: () -> Void
    let toggleSound: () -> Void
    var soundMuted: Bool
    /// The game is up, so the quick menu can open.
    var canQuickMenu: Bool
    let toggleQuickMenu: () -> Void
    /// Shows the stream bar and keeps it up, or hides it (hold PS).
    let toggleBar: () -> Void
    /// The game is up on a Mac, so it can go into Picture in Picture.
    var canPictureInPicture: Bool
    var inPictureInPicture: Bool
    let togglePictureInPicture: () -> Void
    /// Whether a window is this stream's game window (on a Mac, F10 there opens its quick menu).
    let isWindow: (AnyObject) -> Bool
}

extension Library {
    /// Every saved console's name, id and address: the diagnostics report leaves them out of the
    /// crash section too, where no game names the console.
    static func savedSecrets(_ defaults: UserDefaults = .standard) -> [String] {
        KnownConsoles.decode(defaults.data(forKey: consolesKey)).flatMap { [$0.name, $0.id, $0.address] }
    }
}
