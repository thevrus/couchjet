import os
import SwiftUI

/// What the UI needs from the Rust engine. `rp-ffi` (UniFFI) will provide the real
/// implementation; until then `MockEngine` stands in so the shell can be built and judged.
protocol RemotePlayEngine: Sendable {
    func discover() async throws -> [Console]
    func probe(address: String) async throws -> Console
    /// `accountID` is a PSN account ID typed for this setup only. Nil uses the signed-in account.
    /// A typed ID is not kept, and play over the internet still needs a sign-in.
    func pair(_ id: Console.ID, pin: String, accountID: String?) async throws
    /// Setup through the signed-in PlayStation account, no code from the TV. `internetID` is
    /// the account's id for the console (`Console.internetID`). Never replaces a setup already
    /// saved, and is never retried on its own.
    func pairThroughAccount(_ id: Console.ID, internetID: String) async throws
    func measure(_ id: Console.ID) async throws -> LinkInfo
    func connect(_ console: Console, options: StreamOptions) -> AsyncThrowingStream<SessionEvent, Error>
    /// Puts the console into rest mode. Called with an open session, just before it ends.
    func rest(_ id: Console.ID) async throws
    /// The stream window became hidden (another Space, minimized, covered) or visible again.
    /// Hidden: keep receiving and decoding, stop drawing; decoding keeps the picture current, so
    /// it comes back on the next frame.
    func setVideoVisible(_ id: Console.ID, _ visible: Bool) async
    /// Voice chat on or off for the open session. Muted also stops using the Mac's microphone.
    func setMicMuted(_ id: Console.ID, _ muted: Bool) async
    /// Game sound on this Mac for the open session; volume is linear 0...1.
    func setGameSound(_ id: Console.ID, muted: Bool, volume: Float) async
    /// Restarts the open session's stream at `options`' size, quality and HDR, keeping the session:
    /// `.reconnecting`, then `.streaming` at what the console gave. False when there is no session
    /// to change (ended, or none).
    func changePicture(_ id: Console.ID, _ options: StreamOptions) async -> Bool
    /// Answers `.passcodeNeeded`: exactly 4 digits. Sent once, never logged or kept.
    func submitPasscode(_ id: Console.ID, _ passcode: String) async throws
    /// The newest picture of the console's latest session, as an SDR JPEG; nil before its first
    /// frame. Still answers after the session ended. `final` is the last ask for that session:
    /// the engine lets go of it, and of the frame it holds, afterwards. Encodes off the main actor.
    func lastFrame(_ id: Console.ID, final: Bool) async -> Data?
    /// The PS5s linked to the signed-in PlayStation Network account, for play over the internet.
    /// Throws `EngineError.signInNeeded` when no sign-in is kept on this device, and
    /// `EngineError.psnUnavailable` when PlayStation Network didn't answer (a stream gets `psnRefused`, with the step and status).
    func internetConsoles() async throws -> [InternetConsole]
}

extension RemotePlayEngine {
    func internetConsoles() async throws -> [InternetConsole] { throw EngineError.signInNeeded }
    func pairThroughAccount(_ id: Console.ID, internetID: String) async throws { throw AccountPairingProblem.signInNeeded }
    func setVideoVisible(_ id: Console.ID, _ visible: Bool) async {}
    func setMicMuted(_ id: Console.ID, _ muted: Bool) async {}
    func setGameSound(_ id: Console.ID, muted: Bool, volume: Float) async {}
    func changePicture(_ id: Console.ID, _ options: StreamOptions) async -> Bool { false }
}

#if DEBUG
/// Mock data. `COUCHJET_MOCK` options: `empty` (no consoles, not signed in), `welcome` (the same,
/// opening on the first-launch page), `nonetwork` (the same, with Local Network turned off),
/// `late` (the same, until a console that isn't set up answers 12 s after launch), `away` (no consoles
/// on this network, signed in: the account's consoles play over the internet), `awaydrop` (the
/// same, and a game over the internet drops after 8 s for good), `drop` (link drops after 8 s and comes
/// back 7 s later, as the engine's first reconnect try would: 6 s wait, then ~1 s to connect),
/// `droplong` (link drops after 8 s and never returns; gives up 40 s later, as the engine does), `passcode` (asks for the login passcode;
/// 0000 is wrong, anything else works).
struct MockEngine: RemotePlayEngine {
    /// Where passcodes typed during a `passcode` mock session go; a new stream per connect.
    private static let passcodes = OSAllocatedUnfairLock<AsyncStream<String>.Continuation?>(initialState: nil)

    func submitPasscode(_ id: Console.ID, _ passcode: String) async throws {
        Self.passcodes.withLock { $0 }?.yield(passcode)
    }

    private static let ghost = Palette(
        shadow: Color(hex: 0x0E0606), body: Color(hex: 0x5C1616), light: Color(hex: 0xE3B768))

    private static let seed: [Console] = [
        Console(
            id: "living-room", name: "Living Room", model: .ps5, address: "192.168.1.24",
            firmware: "25.04-10.00", state: .ready,
            runningApp: RunningApp(title: "Ghost of Yōtei", palette: ghost), isPaired: true,
            link: LinkInfo(rttMs: 3.8, wired: true, resolution: 1080, fps: 60, hdr: true)),
        Console(
            id: "bedroom", name: "Bedroom", model: .ps4, address: "192.168.1.31",
            firmware: "12.02", state: .resting, runningApp: nil, isPaired: true,
            link: LinkInfo(rttMs: 6.1, wired: false, resolution: 1080, fps: 60, hdr: false)),
        Console(
            id: "studio", name: "Studio", model: .ps5, address: "192.168.1.40",
            firmware: "25.04-10.00", state: .ready, runningApp: nil, isPaired: false, link: nil),
        Console(
            id: "cabin", name: "Cabin", model: .ps5, address: "Away from home",
            firmware: "25.02-09.40", state: .unreachable, runningApp: nil, isPaired: true, link: nil),
    ]

    private static var mode: String? { ProcessInfo.processInfo.environment["COUCHJET_MOCK"] }
    /// The modes that start as a fresh install: nothing on this network, no sign-in.
    private static let fresh = ["empty", "welcome", "nonetwork", "late"]
    private static let launched = ContinuousClock.now

    func discover() async throws -> [Console] {
        try await Task.sleep(for: .seconds(1.1))
        if Self.mode == "late", ContinuousClock.now - Self.launched > .seconds(12) {
            return Self.seed.filter { $0.id == "studio" }
        }
        return (Self.fresh + ["away", "awaydrop"]).contains(Self.mode) ? [] : Self.seed
    }

    /// Cabin is also in the seed, where it doesn't answer: it plays over the internet. Lake
    /// House is known from the account alone, with Remote Play off, to show what that looks like.
    func internetConsoles() async throws -> [InternetConsole] {
        try await Task.sleep(for: .seconds(0.6))
        if Self.fresh.contains(Self.mode ?? "") { throw EngineError.signInNeeded }
        return [
            InternetConsole(id: "mock-cabin", name: "Cabin", remotePlay: true),
            InternetConsole(id: "mock-lake-house", name: "Lake House", remotePlay: false),
            InternetConsole(id: "ps4-main", name: "PS4", remotePlay: true, isPs5: false),
        ]
    }

    func probe(address: String) async throws -> Console {
        try await Task.sleep(for: .seconds(1.2))
        guard !address.hasSuffix(".0") else { throw EngineError.noAnswer(address) }
        return Console(
            id: Console.manualID(address: address), name: "Console", model: .ps5, address: address,
            firmware: "25.04-10.00", state: .ready, runningApp: nil, isPaired: false, link: nil)
    }

    func pair(_ id: Console.ID, pin: String, accountID: String?) async throws {
        try await Task.sleep(for: .seconds(1.4))
        if pin == "00000000" { throw EngineError.wrongCode }
    }

    func pairThroughAccount(_ id: Console.ID, internetID: String) async throws {
        try await Task.sleep(for: .seconds(2.4))
    }

    func measure(_ id: Console.ID) async throws -> LinkInfo {
        try await Task.sleep(for: .seconds(1.8))
        let wifi = id == "bedroom"
        return LinkInfo(
            rttMs: wifi ? Double.random(in: 5...8) : Double.random(in: 2.6...4.2),
            wired: !wifi, resolution: wifi ? 720 : 1080, fps: 60, hdr: !wifi)
    }

    func rest(_ id: Console.ID) async throws {
        try await Task.sleep(for: .milliseconds(400))
    }

    /// The mock draws no picture, so it has none to keep.
    func lastFrame(_ id: Console.ID, final: Bool) async -> Data? { nil }

    func connect(_ console: Console, options: StreamOptions) -> AsyncThrowingStream<SessionEvent, Error> {
        let mode = ProcessInfo.processInfo.environment["COUCHJET_MOCK"]
        return AsyncThrowingStream { continuation in
            let task = Task {
                do {
                    if console.state == .resting {
                        continuation.yield(.waking)
                        try await Task.sleep(for: .seconds(2.4))
                    }
                    let overInternet = console.playsOverInternet
                    if overInternet {
                        continuation.yield(.askingPSN)
                        try await Task.sleep(for: .seconds(1.8))
                        continuation.yield(.findingPath)
                        try await Task.sleep(for: .seconds(2.4))
                        continuation.yield(.pathFound(sameNetwork: false))
                    }
                    continuation.yield(.connecting)
                    try await Task.sleep(for: .seconds(1.4))
                    if mode == "passcode" {
                        let (codes, typed) = AsyncStream.makeStream(of: String.self)
                        Self.passcodes.withLock { $0 = typed }
                        defer {
                            typed.finish()
                            Self.passcodes.withLock { $0 = nil }
                        }
                        continuation.yield(.passcodeNeeded(wrong: false))
                        for await code in codes {
                            try await Task.sleep(for: .seconds(0.8))
                            guard code == "0000" else { break }
                            continuation.yield(.passcodeNeeded(wrong: true))
                        }
                        try Task.checkCancellation()
                    }
                    if console.state == .unreachable, !overInternet { throw EngineError.unreachable(console.name) }
                    continuation.yield(.format(VideoFormat(
                        width: options.resolution * 16 / 9, height: options.resolution, hevc: true, hdr: options.hdr)))
                    continuation.yield(.streaming)
                    let base = console.link?.rttMs ?? 4
                    let started = ContinuousClock.now
                    var dropped = false
                    var checked = false
                    while true {
                        // COUCHJET_MOCK_NET=poor shows the bad-network verdict, =vpn the VPN one.
                        if !checked, ContinuousClock.now - started > .seconds(6) {
                            checked = true
                            let check: EngineNetCheck = switch ProcessInfo.processInfo.environment["COUCHJET_MOCK_NET"] {
                            case "poor": EngineNetCheck(grade: .poor, fix: .wifiBusy, advice: "Wi-Fi is busy: move closer to the router or use 5 GHz.", rttMs: nil, mtu: 0, lossPct: 0, jitterMs: 0)
                            case "vpn": EngineNetCheck(grade: .great, fix: .turnOffVpn, advice: "A VPN is carrying the stream: turn it off for less lag.", rttMs: nil, mtu: 0, lossPct: 0, jitterMs: 0)
                            default: EngineNetCheck(grade: .great, fix: .none, advice: "Great: wired, \(Int(base.rounded())) ms", rttMs: nil, mtu: 0, lossPct: 0, jitterMs: 0)
                            }
                            continuation.yield(.netCheck(check))
                        }
                        // No reconnecting over the internet: the session just ends.
                        if overInternet, mode == "awaydrop", ContinuousClock.now - started > .seconds(8) {
                            throw EngineError.internetDropped(console.name)
                        }
                        if !dropped, mode == "drop" || mode == "droplong",
                           ContinuousClock.now - started > .seconds(8) {
                            dropped = true
                            continuation.yield(.reconnecting)
                            if mode == "droplong" {
                                try await Task.sleep(for: .seconds(40))
                                throw EngineError.connectionLost(console.name)
                            }
                            try await Task.sleep(for: .seconds(7))
                            continuation.yield(.format(VideoFormat(
                                width: options.resolution * 16 / 9, height: options.resolution, hevc: true, hdr: options.hdr)))
                            continuation.yield(.streaming)
                        }
                        continuation.yield(.stats(EngineStats(
                            rttMs: Float(base + Double.random(in: -0.6...0.9)),
                            fpsNet: 60, fpsPresented: Int.random(in: 0..<10) == 0 ? 59 : 60, fpsGenerated: 0,
                            mbps: Float(Double.random(in: 24...31)), lossPct: 0, framesDropped: 3,
                            assemblyMs: Float(Double.random(in: 1.6...2.4)), decodeMs: Float(Double.random(in: 2.8...3.6)),
                            glassMs: Float(Double.random(in: 6.5...9)), framegenBehind: false,
                            framesLostNetwork: 1, framesLate: 1, framesDroppedDisplay: 1)))
                        try await Task.sleep(for: .milliseconds(500))
                    }
                } catch is CancellationError {
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: error)
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }
}
#endif
