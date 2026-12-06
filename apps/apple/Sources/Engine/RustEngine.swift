import AVFoundation
import Foundation
import Network
import os
#if os(macOS)
import AppKit
import CoreAudio
#else
import UIKit
#endif

/// Runs a stream through the Rust engine (`crates/rp-ffi`) and turns its events into the app's
/// `SessionEvent`s. One instance per stream.
final class EngineSessionRunner: Sendable {
    private let stream: EngineStream
    private let mic: MicCapture?
    /// Wired or Wi-Fi, for the connection verdict's advice.
    private let path = NWPathMonitor()
    /// Set by `stop`; a stopped runner never takes input again.
    let stopped = OSAllocatedUnfairLock(initialState: false)
    /// Keeps the engine's DualSense haptics (the pad's own actuators, USB only) in step with
    /// the Vibration setting. Off, the engine sends rumble events, which `Controllers` drops.
    private let vibrationSetting: Task<Void, Never>
    /// The session goes through PlayStation Network, which holds a session of its own for it.
    private let overInternet: Bool

    /// Sessions not yet stopped, for the app's quit.
    private static let live = OSAllocatedUnfairLock<[ObjectIdentifier: EngineSessionRunner]>(initialState: [:])
    private static let quitWatch = OSAllocatedUnfairLock(initialState: false)

    /// Quitting mid-game, or while a console is still being reached, would leave the session
    /// PlayStation Network holds open on Sony's side. So at quit every session is stopped, and
    /// if one went over the internet the app waits, a second at most, for it to be left.
    private static func watchForQuit() {
        let first = quitWatch.withLock { watching -> Bool in
            defer { watching = true }
            return !watching
        }
        guard first else { return }
        #if os(macOS)
        let quitting = NSApplication.willTerminateNotification
        #else
        let quitting = UIApplication.willTerminateNotification
        #endif
        // No queue: runs on the posting thread, before the app is gone.
        _ = NotificationCenter.default.addObserver(forName: quitting, object: nil, queue: nil) { _ in
            let open = live.withLock { Array($0.values) }
            for runner in open { runner.stop() }
            if open.contains(where: \.overInternet) { _ = psnWaitLeft(timeoutMs: 1000) }
        }
    }

    private init(stream: EngineStream, mic: MicCapture?, overInternet: Bool) {
        self.stream = stream
        self.mic = mic
        self.overInternet = overInternet
        let apply = { [weak stream] in
            let on = UserDefaults.standard.object(forKey: SettingKey.haptics) as? Bool ?? true
            stream?.setHapticsEnabled(enabled: on)
            stream?.setHapticsGain(gain: VibrationStrength.saved.scale)
        }
        apply()
        vibrationSetting = Task {
            for await _ in NotificationCenter.default.notifications(named: UserDefaults.didChangeNotification) {
                apply()
            }
        }
    }

    /// Starts connecting on this network. Events, including the final error, arrive on the
    /// returned stream; ending the consumer's iteration stops the session.
    static func connect(
        _ console: Console, keys: RegistKeys, options: StreamOptions
    ) -> (EngineSessionRunner?, AsyncThrowingStream<SessionEvent, Error>) {
        start(console, options: options, overInternet: false) { relay, microphone in
            let config = EngineConfig(
                host: console.address, registKey: keys.registKey, rpKey: keys.rpKey,
                height: UInt32(options.resolution), fps: UInt32(options.fps), hdr: options.hdr,
                microphone: microphone, highQuality: options.highQuality, bitrateKbps: options.bitrateKbps)
            return try EngineStream.start(config: config, events: relay, videoLayer: options.videoLayer)
        }
    }

    /// As `connect`, through PlayStation Network: no address and no keys, the account finds the
    /// console. Stopping also works while it is still being found.
    static func connectOverInternet(
        _ console: Console, internetID: String, options: StreamOptions
    ) -> (EngineSessionRunner?, AsyncThrowingStream<SessionEvent, Error>) {
        start(console, options: options, overInternet: true) { relay, microphone in
            let config = EngineRemoteConfig(
                consoleId: internetID, height: UInt32(options.resolution), fps: UInt32(options.fps),
                hdr: options.hdr, microphone: microphone, highQuality: options.highQuality,
                bitrateKbps: options.bitrateKbps)
            return try EngineStream.startRemote(config: config, events: relay, videoLayer: options.videoLayer)
        }
    }

    /// `open` starts the engine's stream; the second argument says whether the microphone is in.
    private static func start(
        _ console: Console, options: StreamOptions, overInternet: Bool,
        open: (EventRelay, Bool) throws -> EngineStream
    ) -> (EngineSessionRunner?, AsyncThrowingStream<SessionEvent, Error>) {
        let (events, continuation) = AsyncThrowingStream<SessionEvent, Error>.makeStream()
        let report = DiagnosticsReport.log.withLock { $0.begin(console, options: options, overInternet: overInternet) }
        let relay = EventRelay(console: console, overInternet: overInternet, report: report, continuation: continuation)
        // Installed before start: the engine may end the session (and finish the stream) inside
        // `start`, and onTermination must already be there to release the runner.
        let slot = OSAllocatedUnfairLock<(runner: EngineSessionRunner?, ended: Bool)>(initialState: (nil, false))
        continuation.onTermination = { _ in
            slot.withLock { state -> EngineSessionRunner? in
                defer { state = (nil, true) }
                return state.runner
            }?.stop()
        }
        // Only tell the console the mic is on when the Mac will actually capture it.
        let micAllowed = options.microphone && AVCaptureDevice.authorizationStatus(for: .audio) == .authorized
        #if os(iOS)
        AudioSession.prepare(microphone: micAllowed)
        #endif
        do {
            let stream = try open(relay, micAllowed)
            // Before audio arrives: a muted player never hears the first second at full volume.
            stream.setAudioVolume(volume: options.soundVolume)
            stream.setAudioMuted(muted: options.soundMuted)
            streamLog.info("sound muted=\(options.soundMuted, privacy: .public) volume=\(options.soundVolume, privacy: .public) (start)")
            let mic = micAllowed ? MicCapture(stream: stream) : nil
            let runner = EngineSessionRunner(stream: stream, mic: mic, overInternet: overInternet)
            watchForQuit()
            live.withLock { $0[ObjectIdentifier(runner)] = runner }
            runner.watchLink()
            relay.onStreaming.withLock {
                $0 = { [weak runner] in
                    guard let runner else { return }
                    InputRoute.attach(runner)
                    runner.mic?.start()
                    #if DEBUG
                    if ProcessInfo.processInfo.environment["COUCHJET_SMOKE_INPUT"] != nil { InputRoute.smokeTest() }
                    #endif
                }
            }
            // If the stream already ended inside start, onTermination found no runner: stop it here.
            let ended = slot.withLock { state -> Bool in
                if !state.ended { state.runner = runner }
                return state.ended
            }
            if ended { runner.stop() }
            return (runner, events)
        } catch let error as FfiError {
            DiagnosticsReport.log.withLock { $0.end("could not start: \(error)", for: report) }
            continuation.finish(throwing: EngineMessage(message: Self.message(error)))
            return (nil, events)
        } catch {
            DiagnosticsReport.log.withLock { $0.end("could not start: \(error)", for: report) }
            continuation.finish(throwing: error)
            return (nil, events)
        }
    }

    func rest() throws { try stream.rest() }

    func changePicture(_ options: StreamOptions) -> Bool {
        streamLog.info("picture change to \(options.resolution, privacy: .public)p hq=\(options.highQuality, privacy: .public) hdr=\(options.hdr, privacy: .public)")
        do {
            try stream.changePicture(height: UInt32(options.resolution), highQuality: options.highQuality, hdr: options.hdr)
            return true
        } catch {
            streamLog.error("picture change refused: \(error.localizedDescription, privacy: .public)")
            return false
        }
    }

    /// Blocks for the read, the color conversion and the encode: never on the main thread.
    func lastFrameJpeg() -> Data? { stream.lastFrameJpeg() }

    /// Never logged: the engine sends it once and keeps nothing.
    func submitPasscode(_ passcode: String) throws {
        do {
            try stream.submitPasscode(passcode: passcode)
        } catch let error as FfiError {
            throw EngineMessage(message: Self.message(error))
        }
    }

    /// The Mac's preferred physical interface. A VPN or proxy tunnel (utun, type `other`) can be
    /// the path's primary interface while the console sits on the LAN, so tunnels are skipped.
    private func watchLink() {
        path.pathUpdateHandler = { [stream] path in
            let physical = path.availableInterfaces.first { $0.type == .wiredEthernet || $0.type == .wifi }
            let link: EngineLink = switch physical?.type {
            case .wiredEthernet: .wired
            case .wifi: .wiFi
            default: .unknown
            }
            streamLog.info("link \(String(describing: link), privacy: .public)")
            stream.setLink(link: link)
        }
        path.start(queue: DispatchQueue(label: "Couchjet.link"))
    }

    func setVideoVisible(_ visible: Bool) {
        streamLog.info("video visible=\(visible, privacy: .public)")
        stream.setVideoVisible(visible: visible)
    }

    /// Never blocks: the engine only stores the new level.
    func setGameSound(muted: Bool, volume: Float) {
        streamLog.info("sound muted=\(muted, privacy: .public) volume=\(volume, privacy: .public)")
        stream.setAudioVolume(volume: volume)
        stream.setAudioMuted(muted: muted)
    }

    /// Tells the console, and stops or restarts capture so the Mac's microphone is really off.
    func setMicMuted(_ muted: Bool) {
        stream.setMicMuted(muted: muted)
        if muted { mic?.pause() } else { mic?.resume() }
    }

    /// Never blocks: the engine keeps the latest state and sends it on its input thread.
    func setController(_ state: EngineController) {
        stream.setController(input: state)
    }

    static func message(_ error: FfiError) -> String {
        switch error {
        case let .InvalidConfig(message), let .Refused(message): message
        }
    }

    func stop() {
        stopped.withLock { $0 = true }
        _ = Self.live.withLock { $0.removeValue(forKey: ObjectIdentifier(self)) }
        InputRoute.detach(self)
        mic?.stop()
        path.cancel()
        vibrationSetting.cancel()
        stream.stop()
    }
}

/// Where the pads' input goes: the stream that is playing, if any. One at a time; the newest
/// stream to reach the picture takes it.
enum InputRoute {
    private static let target = OSAllocatedUnfairLock<EngineSessionRunner?>(initialState: nil)

    /// Refuses a runner already stopped: `.streaming` can arrive while `stop` runs.
    static func attach(_ runner: EngineSessionRunner) {
        target.withLock { if !runner.stopped.withLock({ $0 }) { $0 = runner } }
    }

    static func detach(_ runner: EngineSessionRunner) {
        target.withLock { if $0 === runner { $0 = nil } }
    }

    /// Pads are ignored during the scripted live check, so only the script reaches the console.
    #if DEBUG
    static let padsMuted = ProcessInfo.processInfo.environment["COUCHJET_SMOKE_INPUT"] != nil
    #else
    static let padsMuted = false
    #endif

    /// From a real pad (or the app releasing one).
    static func send(_ state: EngineController) {
        guard !padsMuted else { return }
        deliver(state, from: "pad")
    }

    private static func deliver(_ state: EngineController, from source: StaticString) {
        guard let runner = target.withLock({ $0 }) else { return }
        #if DEBUG
        logButtons(state.buttons, from: source)
        #endif
        runner.setController(state)
    }

    #if DEBUG
    private static let lastButtons = OSAllocatedUnfairLock<UInt32>(initialState: 0)

    /// Every button change sent, to tell scripted from pad input in a live run.
    private static func logButtons(_ buttons: UInt32, from source: StaticString) {
        let changed = lastButtons.withLock { last -> Bool in
            defer { last = buttons }
            return last != buttons
        }
        if changed {
            streamLog.info("input \(source, privacy: .public) buttons=0x\(String(buttons, radix: 16), privacy: .public)")
        }
    }
    #endif

    #if DEBUG
    /// Live check without hands on a pad, timed from `.streaming`: PS at 5 s; D-pad right ×3 then
    /// left ×3 from about 8 s, 1 s apart; right at 25 s and left at 26 s (room for a hide/show
    /// check between). Presses last 120 ms. Pads are muted meanwhile (`padsMuted`). Logged.
    private static let smokeStarted = OSAllocatedUnfairLock(initialState: false)

    /// Once per process; stops if the stream it started on goes away.
    static func smokeTest() {
        let first = smokeStarted.withLock { started -> Bool in
            defer { started = true }
            return !started
        }
        guard first, let runner = target.withLock({ $0 }) else { return }
        Task.detached {
            func deliver(_ state: EngineController) {
                if target.withLock({ $0 }) === runner { InputRoute.deliver(state, from: "smoke") }
            }
            func state(_ buttons: UInt32) -> EngineController {
                EngineController(buttons: buttons, leftX: 0, leftY: 0, rightX: 0, rightY: 0, l2: 0, r2: 0, gyro: [], accel: [], touches: [])
            }
            let start = ContinuousClock.now
            func press(_ bit: UInt32, _ name: String) async {
                streamLog.info("smoke press \(name, privacy: .public)")
                deliver(state(bit))
                try? await Task.sleep(for: .milliseconds(120))
                deliver(state(0))
            }
            try? await Task.sleep(for: .seconds(5))
            streamLog.info("smoke press ps")
            deliver(state(Controllers.psBit))
            try? await Task.sleep(for: .milliseconds(120))
            deliver(state(0))
            try? await Task.sleep(for: .seconds(3))
            for (bit, name) in [(UInt32(1 << 5), "right"), (1 << 5, "right"), (1 << 5, "right"),
                                (1 << 4, "left"), (1 << 4, "left"), (1 << 4, "left")] {
                await press(bit, name)
                try? await Task.sleep(for: .milliseconds(880))
            }
            // Second burst for the hide/show check (84): right then left at 25 s and 26 s.
            try? await Task.sleep(until: start + .seconds(25), clock: .continuous)
            await press(1 << 5, "right")
            try? await Task.sleep(until: start + .seconds(26), clock: .continuous)
            await press(1 << 4, "left")
            streamLog.info("smoke done")
        }
    }
    #endif
}

let streamLog = Logger(subsystem: "Couchjet", category: "stream")

/// Receives engine events on the engine's event thread and forwards them, already in app shape.
private final class EventRelay: EngineEvents, Sendable {
    let console: Console
    /// The session goes through PlayStation Network: a drop is final.
    let overInternet: Bool
    /// This game's id in `DiagnosticsReport`.
    let report: UUID
    let continuation: AsyncThrowingStream<SessionEvent, Error>.Continuation
    /// Set right after start, read on the engine's event thread.
    let onStreaming = OSAllocatedUnfairLock<(@Sendable () -> Void)?>(initialState: nil)
    init(console: Console, overInternet: Bool, report: UUID, continuation: AsyncThrowingStream<SessionEvent, Error>.Continuation) {
        self.console = console
        self.overInternet = overInternet
        self.report = report
        self.continuation = continuation
    }

    func onEvent(event: EngineEvent) {
        keepForReport(event)
        switch event {
        case .waking: continuation.yield(.waking)
        case .askingPsn: continuation.yield(.askingPSN)
        case .findingPath: continuation.yield(.findingPath)
        case let .pathFound(sameNetwork): continuation.yield(.pathFound(sameNetwork: sameNetwork))
        case .connecting: continuation.yield(.connecting)
        case let .streaming(width, height, hevc, hdr):
            continuation.yield(.format(VideoFormat(width: Int(width), height: Int(height), hevc: hevc, hdr: hdr)))
            continuation.yield(.streaming)
            onStreaming.withLock { $0 }?()
        case .reconnecting: continuation.yield(.reconnecting)
        case let .passcodeNeeded(wrong): continuation.yield(.passcodeNeeded(wrong: wrong))
        case let .stats(s):
            // `log stream --predicate 'subsystem == "Couchjet"'` to compare with `rp play`.
            streamLog.info("""
                stats fps_presented=\(s.fpsPresented, privacy: .public) fps_net=\(s.fpsNet, privacy: .public) \
                dropped=\(s.framesDropped, privacy: .public) lost_net=\(s.framesLostNetwork, privacy: .public) \
                late=\(s.framesLate, privacy: .public) dropped_display=\(s.framesDroppedDisplay, privacy: .public) glass_ms=\(s.glassMs, privacy: .public) \
                decode_ms=\(s.decodeMs, privacy: .public) assembly_ms=\(s.assemblyMs, privacy: .public) \
                rtt_ms=\(s.rttMs, privacy: .public) mbps=\(s.mbps, privacy: .public) loss_pct=\(s.lossPct, privacy: .public) \
                framegen_behind=\(s.framegenBehind, privacy: .public)
                """)
            continuation.yield(.stats(StreamStats(
                rttMs: Double(s.rttMs), fps: Int(s.fpsPresented.rounded()), mbps: Double(s.mbps),
                fpsNet: Int(s.fpsNet.rounded()), fpsGenerated: Int(s.fpsGenerated.rounded()), lossPct: Double(s.lossPct), framesDropped: s.framesDropped,
                framesLostNetwork: s.framesLostNetwork, framesLate: s.framesLate, framesDroppedDisplay: s.framesDroppedDisplay,
                receiveMs: Double(s.assemblyMs), decodeMs: Double(s.decodeMs), displayMs: Double(s.glassMs),
                framegenBehind: s.framegenBehind)))
        case let .netCheck(engine):
            let check = Self.netCheck(engine)
            streamLog.info("net check: \(check.advice, privacy: .public)")
            continuation.yield(.netCheck(check))
        case let .diagnostics(lines):
            for line in lines { streamLog.info("\(line, privacy: .public)") }
        case let .rumble(low, high): continuation.yield(.rumble(low: low, high: high))
        case let .triggers(left, right):
            continuation.yield(.triggers(left: Self.effect(left), right: Self.effect(right)))
        case let .ended(failure):
            if let failure {
                continuation.finish(throwing: Self.error(failure, console, overInternet: overInternet))
            } else {
                continuation.finish()
            }
        }
    }

    /// Keeps the event for Settings › Help › Copy Report (`DiagnosticsReport`).
    private func keepForReport(_ event: EngineEvent) {
        let id = report
        DiagnosticsReport.log.withLock { log in
            switch event {
            case .waking: log.note("waking the console", for: id)
            case .askingPsn: log.note("asking PlayStation Network", for: id)
            case .findingPath: log.note("finding a path", for: id)
            case let .pathFound(sameNetwork): log.note(sameNetwork ? "path found on the home network" : "path found over the internet", for: id)
            case .connecting: log.note("connecting", for: id)
            case let .streaming(width, height, hevc, hdr):
                let format = VideoFormat(width: Int(width), height: Int(height), hevc: hevc, hdr: hdr)
                log.picture(format.summary, for: id)
                log.note("streaming \(format.summary)", for: id)
            case .reconnecting: log.note("reconnecting", for: id)
            case let .passcodeNeeded(wrong): log.note("passcode needed wrong=\(wrong)", for: id)
            case let .stats(s):
                log.note(
                    "stats fps_presented=\(s.fpsPresented) fps_net=\(s.fpsNet) fps_generated=\(s.fpsGenerated) "
                        + "dropped=\(s.framesDropped) lost_net=\(s.framesLostNetwork) late=\(s.framesLate) "
                        + "dropped_display=\(s.framesDroppedDisplay) glass_ms=\(s.glassMs) decode_ms=\(s.decodeMs) "
                        + "assembly_ms=\(s.assemblyMs) rtt_ms=\(s.rttMs) mbps=\(s.mbps) loss_pct=\(s.lossPct) "
                        + "framegen_behind=\(s.framegenBehind)",
                    for: id)
            case let .netCheck(check):
                let rtt = check.rttMs.map { "\($0)" } ?? "none"
                let measured = "rtt_ms=\(rtt) mtu=\(check.mtu) loss_pct=\(check.lossPct) jitter_ms=\(check.jitterMs)"
                log.netCheck("\(check.advice) (\(measured))", for: id)
                log.note("net check: \(check.advice) \(measured)", for: id)
            case let .diagnostics(lines): lines.forEach { log.note($0, for: id) }
            case .rumble, .triggers: break
            case let .ended(failure):
                let how = failure.map { "\($0)" } ?? "stopped"
                log.end(how, for: id)
                log.note("ended: \(how)", for: id)
            }
        }
    }

    static func netCheck(_ engine: EngineNetCheck) -> NetCheck {
        let grade: NetCheck.Grade = switch engine.grade {
        case .great: .great
        case .ok: .ok
        case .poor: .poor
        }
        let fix: NetCheck.Fix = switch engine.fix {
        case .none: .nothing
        case .wifiBusy: .wifiBusy
        case .droppingData: .droppingData
        case .uneven: .uneven
        case .slowOnWifi: .slowOnWifi
        case .slowNetwork: .slowNetwork
        case .useCable: .useCable
        case .turnOffVpn: .turnOffVpn
        }
        return NetCheck(grade: grade, fix: fix, advice: engine.advice)
    }

    static func effect(_ t: EngineTrigger) -> TriggerEffect {
        switch t {
        case .off: .off
        case let .feedback(start, strength): .feedback(start: start, strength: strength)
        case let .feedbackZones(strengths): .feedbackZones(strengths)
        case let .weapon(start, end, strength): .weapon(start: start, end: end, strength: strength)
        case let .vibration(start, amplitude, frequency): .vibration(start: start, amplitude: amplitude, frequency: frequency)
        case let .vibrationZones(amplitudes, frequency): .vibrationZones(amplitudes: amplitudes, frequency: frequency)
        }
    }

    /// The raw text is for the log and bug reports; the person gets the error's fixed copy.
    private static func logged(_ what: String, _ raw: String, _ error: EngineError) -> Error {
        streamLog.error("\(what, privacy: .public): \(raw, privacy: .public)")
        return error
    }

    static func error(_ f: EngineFailure, _ c: Console, overInternet: Bool) -> Error {
        switch f {
        case .connectionLost where overInternet: EngineError.internetDropped(c.name)
        case .signInNeeded: EngineError.signInNeeded
        case .psnUnavailable(let detail):
            logged("PSN refused", detail, EngineError.psnRefused(detail: detail))
        case .noPath: EngineError.noPath(c.name)
        case .unreachable: EngineError.unreachable(c.name)
        case .cannotWake: EngineError.cannotWake(c.name, c.model)
        case .busy: EngineError.busy(c.name)
        case .remotePlayOff: EngineError.remotePlayOff(c.name, c.model)
        case .connectionLost: EngineError.connectionLost(c.name)
        // A few of the engine's messages are written for the person and say what to do next
        // (rp-core engine/remote.rs and policy.rs, rp-ffi remote.rs): those show as they are.
        case let .other(message) where personFacing.contains(where: message.hasPrefix): EngineMessage(message: message)
        case let .other(message): logged("Engine failure", message, EngineError.startFailed(c.name))
        }
    }

    private static let personFacing = [
        "The console asked for its login passcode",
        "This PlayStation is no longer linked",
    ]
}

struct EngineMessage: LocalizedError {
    let message: String
    var errorDescription: String? { message }
}

/// Keys from pairing, in `<Pairing.keysDirectory>/<mac>.regist`. Rust reads the files
/// (`rp_core::RegistFile`, through `consoleKeys`).
struct RegistKeys: Sendable {
    let registKey: Data
    let rpKey: Data

    /// The file whose `mac` matches the console's discovery host-id; else, only when either side
    /// has no MAC, the file whose `nickname` matches its name.
    static func load(hostID: String?, name: String) -> RegistKeys? {
        let dir = Pairing.keysDirectory.path(percentEncoded: false)
        guard let keys = consoleKeys(keysDir: dir, hostId: hostID, name: name) else { return nil }
        return RegistKeys(registKey: keys.registKey, rpKey: keys.rpKey)
    }
}

#if os(iOS)
/// iPadOS plays and records by the audio session's category, which nothing else sets (cpal only
/// watches it). Set once before the stream starts: cpal reports a category change mid-stream as a
/// route error.
enum AudioSession {
    static func prepare(microphone: Bool) {
        let session = AVAudioSession.sharedInstance()
        do {
            if microphone {
                // Game sound stays on the speaker (not the earpiece-style receiver) and on
                // Bluetooth headphones while the iPad's microphone is in use.
                try session.setCategory(.playAndRecord, mode: .default,
                                        options: [.defaultToSpeaker, .allowBluetoothA2DP, .allowAirPlay])
            } else {
                try session.setCategory(.playback, mode: .default)
            }
            try session.setActive(true)
        } catch {
            streamLog.error("audio session: \(String(describing: error), privacy: .public)")
        }
    }
}
#endif

/// Captures the Mac's microphone as 48 kHz mono float and hands it to the engine, which
/// Opus-encodes it. Only created when voice chat is on; starts once the picture arrives.
final class MicCapture: @unchecked Sendable {
    private let engine = AVAudioEngine()
    private let stream: EngineStream
    /// Audio setup can block; never do it on the engine's event thread.
    private let queue = DispatchQueue(label: "Couchjet.MicCapture")
    private var running = false
    private var stopped = false
    /// Muted in the stream: capture is off until `resume`.
    private var paused = false
    private var observer: NSObjectProtocol?
    #if os(macOS)
    /// Restarts capture when the default input changes, since the device is pinned.
    private var deviceListener: AudioObjectPropertyListenerBlock?
    #endif

    init(stream: EngineStream) {
        self.stream = stream
    }

    /// First start, when the picture arrives. Stays off if the player muted already.
    func start() {
        queue.async { self.startNow() }
    }

    /// Unmute.
    func resume() {
        queue.async {
            self.paused = false
            self.startNow()
        }
    }

    /// Mute: releases the microphone until `resume`.
    func pause() {
        queue.async {
            self.paused = true
            self.stopNow()
        }
    }

    func stop() {
        queue.sync {
            stopped = true
            if let observer { NotificationCenter.default.removeObserver(observer) }
            observer = nil
            #if os(macOS)
            if let deviceListener { MicDevice.unwatchDefaults(deviceListener, queue: queue) }
            deviceListener = nil
            #endif
            stopNow()
        }
    }

    /// On queue.
    private func startNow() {
        guard !running, !stopped, !paused, AVCaptureDevice.authorizationStatus(for: .audio) == .authorized else { return }
        if observer == nil {
            // The input device or its format changed: the engine has stopped; rebuild the tap.
            observer = NotificationCenter.default.addObserver(
                forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
            ) { [weak self] _ in
                guard let self else { return }
                self.queue.async {
                    self.stopNow()
                    self.startNow()
                }
            }
        }
        let input = engine.inputNode
        #if os(macOS)
        if deviceListener == nil {
            deviceListener = MicDevice.watchDefaults(queue: queue) { [weak self] in
                guard let self else { return }
                self.stopNow()
                self.startNow()
            }
        }
        if let unit = input.audioUnit, let device = MicDevice.capture() {
            MicDevice.pin(unit, to: device)
        }
        #endif
        let source = input.outputFormat(forBus: 0)
        guard source.sampleRate > 0,
              let target = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48_000, channels: 1, interleaved: false),
              let converter = AVAudioConverter(from: source, to: target) else { return }
        let stream = self.stream
        // ~10 ms of input per callback; the engine buffers to exact 480-sample frames.
        input.installTap(onBus: 0, bufferSize: AVAudioFrameCount(source.sampleRate / 100), format: source) { buffer, _ in
            let capacity = AVAudioFrameCount(Double(buffer.frameLength) * 48_000 / source.sampleRate) + 16
            guard let out = AVAudioPCMBuffer(pcmFormat: target, frameCapacity: capacity) else { return }
            nonisolated(unsafe) var fed = false
            var error: NSError?
            converter.convert(to: out, error: &error) { _, status in
                if fed {
                    status.pointee = .noDataNow
                    return nil
                }
                fed = true
                status.pointee = .haveData
                return buffer
            }
            guard error == nil, let samples = out.floatChannelData?[0], out.frameLength > 0 else { return }
            stream.pushMicPcm(samples: Array(UnsafeBufferPointer(start: samples, count: Int(out.frameLength))))
        }
        do {
            try engine.start()
            running = true
        } catch {
            input.removeTap(onBus: 0)
        }
    }

    /// On queue.
    private func stopNow() {
        guard running else { return }
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        running = false
    }
}

#if os(macOS)
/// Which microphone the Mac records from. A Bluetooth headset (AirPods included) whose own
/// microphone opens leaves stereo playback for its call mode, and game sound drops to low-quality
/// mono for the whole session. So when the system microphone is Bluetooth, record from the Mac's
/// built-in microphone instead and the headset keeps playing in stereo. The output isn't checked:
/// AirPods become the default input a moment before the default output, and opening their mic in
/// that gap would already switch them. Macs without a built-in microphone keep the system one.
enum MicDevice {
    /// The device to record from: the built-in microphone in place of a Bluetooth one, else the
    /// system's default input. nil when there is no input at all.
    static func capture() -> AudioDeviceID? {
        guard let input = defaultDevice(kAudioHardwarePropertyDefaultInputDevice) else { return nil }
        guard isBluetooth(input), let builtIn = builtInMicrophone() else { return input }
        return builtIn
    }

    /// Points the input unit at `device`. Skips the call when it already is: setting it changes
    /// the engine's configuration, which restarts capture.
    static func pin(_ unit: AudioUnit, to device: AudioDeviceID) {
        var current = AudioDeviceID(0)
        var size = UInt32(MemoryLayout<AudioDeviceID>.size)
        if AudioUnitGetProperty(unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                                &current, &size) == noErr, current == device { return }
        var id = device
        let status = AudioUnitSetProperty(unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                                          &id, UInt32(MemoryLayout<AudioDeviceID>.size))
        if status != noErr { streamLog.error("mic device \(device, privacy: .public): \(status, privacy: .public)") }
    }

    /// Calls `changed` on `queue` whenever the default input device changes.
    static func watchDefaults(queue: DispatchQueue, _ changed: @escaping () -> Void) -> AudioObjectPropertyListenerBlock {
        let block: AudioObjectPropertyListenerBlock = { _, _ in changed() }
        var address = systemAddress(kAudioHardwarePropertyDefaultInputDevice)
        AudioObjectAddPropertyListenerBlock(AudioObjectID(kAudioObjectSystemObject), &address, queue, block)
        return block
    }

    /// Undoes `watchDefaults`; `queue` must be the one passed there.
    static func unwatchDefaults(_ block: @escaping AudioObjectPropertyListenerBlock, queue: DispatchQueue) {
        var address = systemAddress(kAudioHardwarePropertyDefaultInputDevice)
        AudioObjectRemovePropertyListenerBlock(AudioObjectID(kAudioObjectSystemObject), &address, queue, block)
    }

    private static func systemAddress(_ selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress(mSelector: selector, mScope: kAudioObjectPropertyScopeGlobal,
                                   mElement: kAudioObjectPropertyElementMain)
    }

    private static func defaultDevice(_ selector: AudioObjectPropertySelector) -> AudioDeviceID? {
        var address = systemAddress(selector)
        var id = AudioDeviceID(0)
        var size = UInt32(MemoryLayout<AudioDeviceID>.size)
        let status = AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &size, &id)
        return status == noErr && id != kAudioObjectUnknown ? id : nil
    }

    private static func transport(_ device: AudioDeviceID) -> UInt32 {
        var address = systemAddress(kAudioDevicePropertyTransportType)
        var value = UInt32(0)
        var size = UInt32(MemoryLayout<UInt32>.size)
        return AudioObjectGetPropertyData(device, &address, 0, nil, &size, &value) == noErr ? value : 0
    }

    private static func isBluetooth(_ device: AudioDeviceID) -> Bool {
        let t = transport(device)
        return t == kAudioDeviceTransportTypeBluetooth || t == kAudioDeviceTransportTypeBluetoothLE
    }

    private static func hasInput(_ device: AudioDeviceID) -> Bool {
        var address = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyStreams, mScope: kAudioObjectPropertyScopeInput,
                                                 mElement: kAudioObjectPropertyElementMain)
        var size = UInt32(0)
        return AudioObjectGetPropertyDataSize(device, &address, 0, nil, &size) == noErr && size > 0
    }

    private static func builtInMicrophone() -> AudioDeviceID? {
        var address = systemAddress(kAudioHardwarePropertyDevices)
        var size = UInt32(0)
        let system = AudioObjectID(kAudioObjectSystemObject)
        guard AudioObjectGetPropertyDataSize(system, &address, 0, nil, &size) == noErr, size > 0 else { return nil }
        var ids = [AudioDeviceID](repeating: 0, count: Int(size) / MemoryLayout<AudioDeviceID>.size)
        guard AudioObjectGetPropertyData(system, &address, 0, nil, &size, &ids) == noErr else { return nil }
        return ids.first { transport($0) == kAudioDeviceTransportTypeBuiltIn && hasInput($0) }
    }
}
#endif
