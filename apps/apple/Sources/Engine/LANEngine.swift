import Network
import os
import SwiftUI

/// Talks to real PlayStations on the local network. Discovery and the connection check use
/// the console's own discovery protocol, in Rust (`rp-ffi` over `crates/rp-proto/src/discovery.rs`).
/// Streaming goes through the Rust engine (`rp-ffi`, see `RustEngine.swift`) with the keys from
/// `~/.config/rp`, which PIN pairing (`Pairing.swift`) writes. A console that isn't on this
/// network is reached through PlayStation Network instead, with the kept sign-in and no keys.
struct LANEngine: RemotePlayEngine {
    private let known = Known()

    func discover() async throws -> [Console] {
        #if os(iOS)
        // iOS drops broadcast without Apple's multicast entitlement, which this app doesn't
        // have, so each address of this device's own subnets is also asked directly.
        let subnets = Self.localSubnets()
        async let swept = subnets.isEmpty ? [] : ((try? await Self.discovery(nil) {
            try sweepConsoles(subnets: subnets, timeoutMs: 2000)
        }) ?? [])
        var hosts: [FoundConsole] = []
        var broadcastError: Error?
        do {
            hosts = try await Self.discovery(nil) { try discoverConsoles(target: nil, timeoutMs: 2000) }
        } catch {
            broadcastError = error
        }
        let found = await swept
        // Only when both ways failed is nothing known about the consoles that didn't answer.
        if let broadcastError, found.isEmpty { throw broadcastError }
        for h in found where !hosts.contains(where: { $0.address == h.address }) { hosts.append(h) }
        #else
        let hosts = try await Self.discovery(nil) { try discoverConsoles(target: nil, timeoutMs: 2000) }
        #endif
        return await hosts.asyncMap { await remember($0) }
    }

    #if os(iOS)
    /// This device's private IPv4 networks (Wi-Fi, Ethernet), as CIDR, at most a /22 each
    /// (`sweepConsoles` refuses wider). Cellular and loopback are left out.
    static func localSubnets() -> [String] {
        var head: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&head) == 0, let first = head else { return [] }
        defer { freeifaddrs(head) }
        var out: [String] = []
        for ifa in sequence(first: first, next: { $0.pointee.ifa_next }) {
            let i = ifa.pointee
            let name = String(cString: i.ifa_name)
            guard name.hasPrefix("en"), let a = i.ifa_addr, let m = i.ifa_netmask,
                  a.pointee.sa_family == UInt8(AF_INET) else { continue }
            let ip = a.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { UInt32(bigEndian: $0.pointee.sin_addr.s_addr) }
            let mask = m.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { UInt32(bigEndian: $0.pointee.sin_addr.s_addr) }
            // Link-local (169.254/16) has no console to find.
            guard ip >> 16 != 0xA9FE else { continue }
            let prefix = max(mask.nonzeroBitCount, 22)
            let net = ip & (prefix == 0 ? 0 : UInt32.max << (32 - prefix))
            let cidr = "\(net >> 24).\((net >> 16) & 255).\((net >> 8) & 255).\(net & 255)/\(prefix)"
            if !out.contains(cidr) { out.append(cidr) }
        }
        // Four /22s is the sweep's limit.
        return Array(out.prefix(4))
    }
    #endif

    func probe(address: String) async throws -> Console {
        let hosts = try await Self.discovery(address) { try discoverConsoles(target: address, timeoutMs: 2000) }
        guard let host = hosts.first else { throw EngineError.noAnswer(address) }
        return await remember(host)
    }

    /// PIN pairing through Rust (`Pairing.pair`), which saves the keys `connect` reads.
    /// `accountID` is typed for this setup only; nil uses the signed-in account.
    func pair(_ id: Console.ID, pin: String, accountID: String?) async throws {
        guard let address = await known.address(for: id) else { throw PairingProblem.unreachable }
        try await Pairing.pair(address: address, pin: pin, localAccountID: accountID)
    }

    /// Setup through the account (`Pairing.pairThroughAccount`), saved where `connect` reads.
    func pairThroughAccount(_ id: Console.ID, internetID: String) async throws {
        try await Pairing.pairThroughAccount(internetID: internetID)
    }

    /// Times a real discovery round trip to the console.
    func measure(_ id: Console.ID) async throws -> LinkInfo {
        guard let address = await known.address(for: id) else { throw LANEngineError.notYet }
        let start = ContinuousClock.now
        let host = try await Self.discovery(address) { try probeConsole(address: address, timeoutMs: 1000) }
        guard host != nil else { throw EngineError.noAnswer(address) }
        let elapsed = (ContinuousClock.now - start).components
        let ms = Double(elapsed.seconds) * 1000 + Double(elapsed.attoseconds) / 1e15
        let wired = await Self.macIsWired()
        return LinkInfo(rttMs: ms, wired: wired, resolution: ms < 10 ? 1080 : 720, fps: 60, hdr: false)
    }

    /// The app's own sign-in decides: signed out here, the account's consoles are not asked
    /// for, even while `rp` keeps a sign-in in the same Keychain item. The app never clears
    /// that item, so signing out here can't sign `rp` out.
    func internetConsoles() async throws -> [InternetConsole] {
        guard Pairing.accountID != nil else { throw EngineError.signInNeeded }
        do {
            return try await Task.detached { try psnConsoles() }.value
                .map { InternetConsole(id: $0.id, name: $0.name, remotePlay: $0.remotePlay, isPs5: $0.isPs5) }
        } catch PsnError.SignInNeeded {
            throw EngineError.signInNeeded
        } catch {
            throw EngineError.psnUnavailable
        }
    }

    /// How a game reaches the console.
    enum Route: Equatable {
        case thisNetwork
        case internet(String)
        /// Not set up here, and not on the account.
        case none
    }

    /// This network first. A set-up console that missed the last search may still be here (a
    /// lost reply, a console just waking), so it is asked once more at its address, and only
    /// one that stays silent goes over the internet. `answersHere` takes about a second.
    /// `overInternet`: the person chose Play Over the Internet, so the account is used whenever
    /// it knows the console.
    static func route(
        for console: Console, hasKeys: Bool, overInternet: Bool = false, answersHere: @Sendable () async -> Bool
    ) async -> Route {
        if overInternet, let internetID = console.internetID { return .internet(internetID) }
        guard console.playsOverInternet, let internetID = console.internetID else {
            return hasKeys ? .thisNetwork : .none
        }
        if hasKeys, !console.address.isEmpty, await answersHere() { return .thisNetwork }
        return .internet(internetID)
    }

    func connect(_ console: Console, options: StreamOptions) -> AsyncThrowingStream<SessionEvent, Error> {
        let known = known
        // The session, once there is one, so that ending the stream stops it.
        let started = OSAllocatedUnfairLock<(runner: EngineSessionRunner?, ended: Bool)>(initialState: (nil, false))
        return AsyncThrowingStream { continuation in
            let task = Task {
                let keys = RegistKeys.load(hostID: console.id, name: console.name)
                let route = await Self.route(for: console, hasKeys: keys != nil, overInternet: options.overInternet) {
                    let address = console.address
                    return (try? await Task.detached { try probeConsole(address: address, timeoutMs: 1000) }.value) != nil
                }
                if Task.isCancelled { return continuation.finish() }
                let (runner, events): (EngineSessionRunner?, AsyncThrowingStream<SessionEvent, Error>)
                switch (route, keys) {
                case let (.internet(internetID), _):
                    (runner, events) = EngineSessionRunner.connectOverInternet(console, internetID: internetID, options: options)
                case let (.thisNetwork, keys?):
                    (runner, events) = EngineSessionRunner.connect(console, keys: keys, options: options)
                default:
                    return continuation.finish(throwing: LANEngineError.notYet)
                }
                if let runner {
                    // Ended while it was being started: stop it here, nothing else will.
                    let ended = started.withLock { state -> Bool in
                        if !state.ended { state.runner = runner }
                        return state.ended
                    }
                    if ended { runner.stop() }
                    // Kept so "Stop and Turn Off" can reach the live session; replaced by the next connect.
                    await known.set(console.id, runner: runner)
                }
                do {
                    for try await event in events { continuation.yield(event) }
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: error)
                }
                if let runner { await known.clear(console.id, runner: runner) }
            }
            continuation.onTermination = { _ in
                task.cancel()
                started.withLock { state -> EngineSessionRunner? in
                    defer { state = (nil, true) }
                    return state.runner
                }?.stop()
            }
        }
    }

    func setMicMuted(_ id: Console.ID, _ muted: Bool) async {
        await known.runner(for: id)?.setMicMuted(muted)
    }

    func setGameSound(_ id: Console.ID, muted: Bool, volume: Float) async {
        await known.runner(for: id)?.setGameSound(muted: muted, volume: volume)
    }

    func setVideoVisible(_ id: Console.ID, _ visible: Bool) async {
        await known.runner(for: id)?.setVideoVisible(visible)
    }

    func changePicture(_ id: Console.ID, _ options: StreamOptions) async -> Bool {
        await known.runner(for: id)?.changePicture(options) ?? false
    }

    func submitPasscode(_ id: Console.ID, _ passcode: String) async throws {
        guard let runner = await known.runner(for: id) else { throw LANEngineError.notYet }
        try runner.submitPasscode(passcode)
    }

    func rest(_ id: Console.ID) async throws {
        guard let runner = await known.runner(for: id) else { throw LANEngineError.notYet }
        try await Task.detached { try runner.rest() }.value
    }

    func lastFrame(_ id: Console.ID, final: Bool) async -> Data? {
        guard let runner = await known.latest(for: id, forget: final) else { return nil }
        // Below the stream's own threads: the conversion is a few million pixels of arithmetic.
        return await Task.detached(priority: .utility) { runner.lastFrameJpeg() }.value
    }

    /// Runs a blocking Rust discovery call off the main actor. An address that isn't one gets
    /// the same answer as a silent console.
    private static func discovery<T: Sendable>(
        _ address: String?, _ call: @escaping @Sendable () throws -> T
    ) async throws -> T {
        do {
            return try await Task.detached(operation: call).value
        } catch DiscoveryError.NotAnAddress {
            throw EngineError.noAnswer(address ?? "")
        } catch let DiscoveryError.Network(message) {
            throw EngineMessage(message: message)
        }
    }

    private func remember(_ host: FoundConsole) async -> Console {
        let console = Console(
            id: host.hostId ?? host.address,
            name: host.name ?? "PlayStation",
            model: host.isPs5 ? .ps5 : .ps4,
            address: host.address,
            firmware: host.systemVersion ?? "",
            state: host.standby ? .resting : .ready,
            runningApp: host.runningApp.map { RunningApp(title: $0, palette: .standby) },
            // Paired once `rp regist` saved keys for it; in-app pairing comes later.
            isPaired: RegistKeys.load(hostID: host.hostId, name: host.name ?? "") != nil,
            link: nil)
        await known.set(console.id, address: host.address)
        return console
    }

    /// First path update only; a continuation resumed from `pathUpdateHandler` could resume twice.
    private static func macIsWired() async -> Bool {
        for await path in NWPathMonitor() { return path.usesInterfaceType(.wiredEthernet) }
        return false
    }
}

enum LANEngineError: LocalizedError {
    case notYet

    var errorDescription: String? {
        "Couchjet doesn’t have the setup for this PlayStation anymore. Set it up again to play."
    }
}

private actor Known {
    private var addresses: [Console.ID: String] = [:]
    private var runners: [Console.ID: EngineSessionRunner] = [:]
    /// The newest session per console, kept after it ends: its last picture is read once the
    /// stream has stopped, and that read lets it go. Replaced by the next connect.
    private var latest: [Console.ID: EngineSessionRunner] = [:]
    func set(_ id: Console.ID, address: String) { addresses[id] = address }
    func address(for id: Console.ID) -> String? { addresses[id] }
    func set(_ id: Console.ID, runner: EngineSessionRunner) {
        runners[id] = runner
        latest[id] = runner
    }
    func runner(for id: Console.ID) -> EngineSessionRunner? { runners[id] }
    func latest(for id: Console.ID, forget: Bool) -> EngineSessionRunner? {
        forget ? latest.removeValue(forKey: id) : latest[id]
    }
    func clear(_ id: Console.ID, runner: EngineSessionRunner) {
        if runners[id] === runner { runners[id] = nil }
    }
}

private extension Array where Element: Sendable {
    func asyncMap<T>(_ transform: (Element) async -> T) async -> [T] {
        var out: [T] = []
        for e in self { out.append(await transform(e)) }
        return out
    }
}
