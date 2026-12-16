import CryptoKit
import SwiftUI

enum ConsoleModel: String, Sendable {
    case ps5 = "PS5"
    case ps4 = "PS4"

    var displayName: String { self == .ps5 ? "PlayStation 5" : "PlayStation 4" }
}

enum ConsoleState: Sendable, Equatable {
    case ready
    case resting
    case unreachable
}

/// Three tones lifted from what is on screen: deep shadow, body, and the light source.
struct Palette: Hashable, Sendable {
    var shadow: Color
    var body: Color
    var light: Color

    /// Console on, at the home screen: white light-bar glow.
    static let standby = Palette(
        shadow: Color(hex: 0x0B0C0C), body: Color(hex: 0x262A2C), light: Color(hex: 0x8F999D))
    /// Rest mode: the console's amber standby light.
    static let rest = Palette(
        shadow: Color(hex: 0x0C0907), body: Color(hex: 0x3D2612), light: Color(hex: 0xE88A2E))
    /// No answer: the room with the lights off.
    static let offline = Palette(
        shadow: Color(hex: 0x0B0B0B), body: Color(hex: 0x1D1C1B), light: Color(hex: 0x4E4A46))
}

struct RunningApp: Hashable, Sendable {
    var title: String
    var palette: Palette
}

struct LinkInfo: Hashable, Sendable {
    var rttMs: Double
    var wired: Bool
    var resolution: Int
    var fps: Int
    var hdr: Bool

    enum Quality {
        /// `weak` comes only from a measured stream (`NetCheck`), never from a round trip alone.
        case excellent, good, fair, weak

        init(rttMs: Double) {
            switch rttMs {
            case ..<10: self = .excellent
            case ..<25: self = .good
            default: self = .fair
            }
        }

        /// Plain words for people who don’t think in milliseconds.
        var label: String {
            switch self {
            case .excellent: "Excellent"
            case .good: "Good"
            case .fair: "Fair"
            case .weak: "Weak"
            }
        }

        var headline: String { "\(label) connection" }

        /// 0...1 for the signal glyph.
        var bars: Double {
            switch self {
            case .excellent: 1
            case .good: 0.66
            case .fair, .weak: 0.33
            }
        }
    }

    var quality: Quality { Quality(rttMs: rttMs) }

    var headline: String { quality.headline }

    var explanation: String {
        let how = wired ? "Connected by cable" : "Connected over Wi-Fi"
        let picture = resolution >= 1080 ? (hdr ? "sharp picture with HDR" : "sharp picture")
            : resolution >= 720 ? "clear picture" : "smooth picture"
        return quality == .fair ? "\(how). Games may feel a little delayed." : "\(how), \(picture)."
    }

    /// Hover detail for the curious.
    var technical: String {
        let ms = rttMs.formatted(.number.precision(.fractionLength(1)))
        return "\(ms) ms round trip · \(resolution)p · \(fps) fps\(hdr ? " · HDR" : "")"
    }

    /// 0...1 for the signal glyph.
    var bars: Double {
        quality.bars
    }
}

struct Console: Identifiable, Hashable, Sendable {
    let id: String
    var name: String
    var model: ConsoleModel
    var address: String
    var firmware: String
    var state: ConsoleState
    var runningApp: RunningApp?
    var isPaired: Bool
    var link: LinkInfo?
    /// The signed-in account's entry for this console, when it has one; nil otherwise. Set by
    /// the library after each search, never kept between launches.
    var internet: InternetConsole? = nil
    /// Names the console to PlayStation Network. In memory only, never logged or saved.
    var internetID: String? { internet?.id }

    /// Consoles added by address carry this id until discovery tells their own.
    static func manualID(address: String) -> String { "manual-\(address)" }
    var isManual: Bool { id.hasPrefix("manual-") }

    /// A console known only from the account carries this id: it has never answered on a
    /// network this device was on. The id is kept (the last selection, the consoles taken off
    /// the list) and may be shown to Shortcuts, so it is a digest of the account's id for the
    /// console, not that id itself.
    static func internetOnlyID(_ internetID: String) -> String {
        "psn-" + SHA256.hash(data: Data(internetID.utf8)).prefix(8).map { String(format: "%02x", $0) }.joined()
    }
    var isInternetOnly: Bool { id.hasPrefix("psn-") }

    /// It didn't answer on this network and the account can reach it: Play goes through
    /// PlayStation Network. A console that answers here always plays on this network.
    var playsOverInternet: Bool { internet != nil && state == .unreachable }

    /// The account says Remote Play is switched off on it, so it can't be played from anywhere
    /// until that is turned on at the console.
    var remotePlayIsOff: Bool { playsOverInternet && internet?.remotePlay == false }

    /// Setup can go through the PlayStation account instead of a code from the TV: a PS5 that
    /// isn't set up here, that the signed-in account lists with Remote Play on. `internet` is
    /// only filled after the engine listed the account's consoles, which needs the sign-in kept
    /// on this device, so a sign-in that wasn't kept never offers it. A console set up already
    /// is set up again with a code: account setup never replaces keys.
    var canPairThroughAccount: Bool { !isPaired && model == .ps5 && internet?.remotePlay == true }

    /// Play would start a game: set up and answering here, or reachable over the internet
    /// (which needs no setup on this device).
    var canPlay: Bool { (playsOverInternet && !remotePlayIsOff) || (isPaired && state != .unreachable) }

    var palette: Palette {
        switch state {
        case .ready: runningApp?.palette ?? .standby
        case .resting: .rest
        case .unreachable: playsOverInternet ? .standby : .offline
        }
    }

    var statusLine: String {
        switch state {
        case .unreachable: remotePlayIsOff ? "Remote Play is off" : playsOverInternet ? "Over the internet" : "Offline"
        case .resting: isPaired ? "Asleep" : "Asleep · Needs setup"
        case .ready:
            if !isPaired { "Needs setup" }
            else if let app = runningApp { "Playing \(app.title)" }
            else { "Ready to play" }
        }
    }

    var stateSymbol: String {
        switch state {
        case .unreachable: playsOverInternet ? "globe" : "wifi.slash"
        case .resting: "moon.fill"
        case .ready: runningApp == nil ? "power" : "play.fill"
        }
    }
}

/// The console list kept between launches, and how fresh answers fold into it.
/// Stores only what shows a console and finds it again; pairing keys stay in `Pairing.keysDirectory`.
enum KnownConsoles {
    private struct Entry: Codable {
        var id: String
        var address: String
        var name: String?
        var model: String?
        var firmware: String?
        var paired: Bool?
    }

    /// Skips an entry it can't read instead of failing the whole list.
    private struct Lossy: Decodable {
        var entry: Entry?
        init(from decoder: Decoder) throws { entry = try? Entry(from: decoder) }
    }

    /// Consoles known only from the account are left out: the account lists them again.
    static func encode(_ consoles: [Console]) -> Data? {
        try? JSONEncoder().encode(consoles.filter { !$0.isInternetOnly }.map {
            Entry(id: $0.id, address: $0.address, name: $0.name, model: $0.model.rawValue,
                  firmware: $0.firmware, paired: $0.isPaired)
        })
    }

    /// Offline until they answer. Missing or unreadable data gives an empty list.
    static func decode(_ data: Data?) -> [Console] {
        guard let data, let rows = try? JSONDecoder().decode([Lossy].self, from: data) else { return [] }
        var out: [Console] = []
        for case let e? in rows.map(\.entry) where !out.contains(where: { $0.id == e.id }) {
            out.append(Console(
                id: e.id, name: e.name ?? "PlayStation", model: e.model.flatMap(ConsoleModel.init) ?? .ps5,
                address: e.address, firmware: e.firmware ?? "", state: .unreachable, runningApp: nil,
                isPaired: e.paired ?? false, link: nil))
        }
        return out
    }

    /// One console: the same id, or a manual entry at the same address.
    static func same(_ a: Console, _ b: Console) -> Bool {
        a.id == b.id || (a.address == b.address && (a.isManual || b.isManual))
    }

    /// Folds what answered into the list in place: a new address updates the entry, and a manual
    /// entry takes the console's own id once discovery tells it. `asked` is the list as it was when
    /// the search began: of those, the ones that didn't answer go offline, and an answer from one
    /// removed since is dropped. `live` consoles have a session open, so the stream knows better.
    static func merge(_ found: [Console], into list: [Console], asked: [Console] = [],
                      live: Set<Console.ID> = []) -> [Console] {
        let removed = asked.filter { a in !list.contains { same($0, a) } }
        var out = list
        for fresh in found where !removed.contains(where: { same($0, fresh) }) {
            let byID = out.firstIndex { $0.id == fresh.id }
            let byAddress = out.firstIndex { $0.id != fresh.id && same($0, fresh) }
            guard let i = byID ?? byAddress else { out.append(fresh); continue }
            out[i] = combined(out[i], fresh, live: live.contains(out[i].id))
            if byID != nil, let j = byAddress, out[j].isManual { out.remove(at: j) }
        }
        return out.map { c in
            guard asked.contains(where: { $0.id == c.id }), !live.contains(c.id),
                  !found.contains(where: { same($0, c) }) else { return c }
            var c = c
            c.state = .unreachable
            c.runningApp = nil
            return c
        }
    }

    /// The fresh answer, keeping what only this Mac knows (setup, link). In a session that is waking
    /// the console, an answer from before it woke doesn't put it back to sleep.
    private static func combined(_ old: Console, _ fresh: Console, live: Bool) -> Console {
        var c = Console(
            id: fresh.isManual && !old.isManual ? old.id : fresh.id, name: fresh.name, model: fresh.model,
            address: fresh.address, firmware: fresh.firmware, state: fresh.state,
            runningApp: fresh.runningApp, isPaired: fresh.isPaired || old.isPaired, link: fresh.link ?? old.link)
        if live, old.state == .ready, c.state == .resting { c.state = .ready }
        return c
    }
}

/// A PS5 linked to the signed-in PlayStation Network account. It need not be on, or nearby.
struct InternetConsole: Hashable, Sendable {
    /// Names the console to PlayStation Network. Not shown; in memory only, never logged or saved.
    let id: String
    /// As set on the console: the same name it answers with on the home network.
    var name: String
    /// Remote Play is turned on in the console's settings.
    var remotePlay: Bool
}

struct StreamStats: Sendable, Equatable {
    var rttMs: Double = 0
    var fps: Int = 0
    var mbps: Double = 0
    /// Frames arriving from the console, per second; `fps` is what reaches the screen.
    var fpsNet: Int = 0
    /// Of `fps`, the frames made between real ones (smoother motion); 0 when it is off.
    var fpsGenerated: Int = 0
    var lossPct: Double = 0
    /// Since the stream started: the sum of the three causes below.
    var framesDropped: UInt64 = 0
    /// Of `framesDropped`: never fully arrived, or held back because they predict from one that didn't.
    var framesLostNetwork: UInt64 = 0
    /// Of `framesDropped`: replaced by a newer frame before the display took them (frames arrived bunched).
    var framesLate: UInt64 = 0
    /// Of `framesDropped`: dropped on this device (buffers, decoder, display pacing).
    var framesDroppedDisplay: UInt64 = 0
    /// Per-frame averages: collecting a frame's packets, decoding it, decoded to on screen.
    var receiveMs: Double = 0
    var decodeMs: Double = 0
    var displayMs: Double = 0
    /// Smoother motion is paused: this computer makes the extra frames too slowly. The engine
    /// turns it back on after about ten seconds of keeping up.
    var framegenBehind = false
}

/// What the console actually sends, which may be less than what was asked for.
struct VideoFormat: Sendable, Equatable {
    var width: Int
    var height: Int
    var hevc: Bool
    /// The console streams HDR, as the engine reports it.
    var hdr: Bool

    var summary: String {
        "\(width) × \(height) · \(hevc ? "H.265" : "H.264")" + (hdr ? " · HDR" : "")
    }
}

/// The engine's connection verdict, measured once per stream start.
struct NetCheck: Sendable, Equatable {
    enum Grade: Sendable { case great, ok, poor }
    /// The one change that would help most; `nothing` for a great or plainly good link.
    enum Fix: Sendable { case nothing, wifiBusy, droppingData, uneven, slowOnWifi, slowNetwork, useCable, turnOffVpn }
    var grade: Grade
    var fix: Fix
    /// One plain sentence from the engine, shown as is ("Great: wired, 2 ms").
    var advice: String

    /// The verdict as the engine reports it, for `SessionSummary.measured` (which reads only
    /// the grade, the fix and the advice).
    var engineNetCheck: EngineNetCheck {
        let grade: EngineGrade = switch grade { case .great: .great; case .ok: .ok; case .poor: .poor }
        let fix: EngineFix = switch fix {
        case .nothing: .none
        case .wifiBusy: .wifiBusy
        case .droppingData: .droppingData
        case .uneven: .uneven
        case .slowOnWifi: .slowOnWifi
        case .slowNetwork: .slowNetwork
        case .useCable: .useCable
        case .turnOffVpn: .turnOffVpn
        }
        return EngineNetCheck(grade: grade, fix: fix, advice: advice, rttMs: nil, mtu: 0, lossPct: 0, jitterMs: 0)
    }
}

extension StreamStats {
    /// The stats as the engine reports them, for `SessionSummary.addStats`.
    var engineStats: EngineStats {
        EngineStats(
            rttMs: Float(rttMs), fpsNet: Float(fpsNet), fpsPresented: Float(fps), fpsGenerated: Float(fpsGenerated),
            mbps: Float(mbps), lossPct: Float(lossPct), framesDropped: framesDropped,
            assemblyMs: Float(receiveMs), decodeMs: Float(decodeMs), glassMs: Float(displayMs),
            framegenBehind: framegenBehind, framesLostNetwork: framesLostNetwork,
            framesLate: framesLate, framesDroppedDisplay: framesDroppedDisplay, upscale: nil)
    }
}

/// The Picture setting. `nil` resolution means fit the screen.
enum StreamQuality: String, CaseIterable {
    case auto, sharp, balanced, light

    /// Rows to ask for. `nil` (Automatic) means fit the picture. Sharpest and Balanced both ask
    /// for the console's best and differ only in `highQuality`.
    func resolution(max: Int) -> Int? {
        switch self {
        case .auto: nil
        case .sharp, .balanced: max
        case .light: 540
        }
    }

    /// The engine's higher bitrate at 1080p (see `StreamOptions.highQuality`).
    var highQuality: Bool { self == .sharp }
}

/// The manual Bitrate setting: Automatic leaves the bitrate to the Picture setting, Manual asks
/// for a fixed one at the starting size (the engine still steps down on loss).
enum StreamBitrate {
    static let minMbps = 5
    /// The most a person can ask for. A live run still has to show whether a PS5 accepts more.
    static let maxMbps = 50
    static let stepMbps = 5
    static let defaultMbps = 15

    /// The setting as the engine takes it, in kbps. `nil` is Automatic.
    static func kbps(manual: Bool, mbps: Int) -> UInt32? {
        manual ? UInt32(min(max(mbps, minMbps), maxMbps) * 1000) : nil
    }
}

/// What the app asks the console for. Built from settings and the screen the stream window is on.
struct StreamOptions: Sendable, Equatable {
    var resolution: Int = 1080
    var fps: Int = 60
    var hdr = false
    var microphone = false
    /// More bitrate at 1080p; the engine applies it once the console settles the size.
    var highQuality = false
    /// A bitrate asked for in kbps, over the one `highQuality` and the size would pick. `nil`:
    /// Automatic, so `highQuality` and the size decide.
    var bitrateKbps: UInt32?
    /// Address of the window's `CAMetalLayer` (`VideoLayer`), 0 for none.
    var videoLayer: UInt64 = 0
    /// Game sound from the first packet; changes later go through `setGameSound`.
    var soundMuted = false
    var soundVolume: Float = 1
    /// Play Over the Internet: through PlayStation Network even when the console is on this
    /// network. It still stays on this network if the console answers there (`PlayRoute`).
    var overInternet = false

    /// The picture as the engine takes it. `hdr` already has the screen and console gates
    /// applied where the options were built.
    var enginePicture: EnginePicture {
        EnginePicture(
            height: UInt32(resolution), fps: UInt32(fps), codec: hdr ? .h265Hdr : .h265,
            highQuality: highQuality, bitrateKbps: bitrateKbps)
    }
}

/// DualSense adaptive-trigger effect sent by the game. Positions and strengths are 0...1.
enum TriggerEffect: Sendable, Equatable {
    case off
    case feedback(start: Float, strength: Float)
    case weapon(start: Float, end: Float, strength: Float)
    case vibration(start: Float, amplitude: Float, frequency: Float)
    /// One resistance per trigger position (10), for effects that aren't a single run.
    case feedbackZones([Float])
    /// One amplitude per trigger position (10).
    case vibrationZones(amplitudes: [Float], frequency: Float)
}

/// How a game reaches the console, said in the game's bar and its details.
enum PlayRoute: Equatable, Sendable {
    /// Found on this network and played on it.
    case homeNetwork
    /// Started through PlayStation Network, and the console was on this network all along.
    case homeNetworkThroughPSN
    /// Through PlayStation Network, across the internet.
    case internet

    var title: String {
        switch self {
        case .homeNetwork: "Home network"
        case .homeNetworkThroughPSN: "Home network, through PSN"
        case .internet: "Internet, through PSN"
        }
    }

    var symbol: String { self == .internet ? "globe" : "house" }
}

enum SessionEvent: Sendable {
    case waking
    /// Over the internet, first: PlayStation Network is asked for the console.
    case askingPSN
    /// Over the internet, second: the console answered and a direct connection is being made.
    /// `.connecting` follows.
    case findingPath
    /// Over the internet, third: the way the game will go. `sameNetwork`: the console answered
    /// on its home-network address, so the game stays on this network after all.
    case pathFound(sameNetwork: Bool)
    case connecting
    case streaming
    /// The picture's size and codec, sent along with `.streaming`.
    case format(VideoFormat)
    /// The link dropped; the engine is trying to get it back. `.streaming` follows on success.
    case reconnecting
    /// The console asks for its 4-digit login passcode before it starts; answer with
    /// `submitPasscode`. `wrong`: the last one was refused. Again on every wrong passcode.
    case passcodeNeeded(wrong: Bool)
    case stats(StreamStats)
    /// About 6 s after the picture starts; the engine measures once per stream.
    case netCheck(NetCheck)
    /// Controller rumble from the game, 0...1 per motor.
    case rumble(low: Float, high: Float)
    case triggers(left: TriggerEffect, right: TriggerEffect)
}

enum EngineError: LocalizedError, Equatable {
    case noAnswer(String)
    case wrongCode
    case unreachable(String)
    /// The console is in rest mode and ignored the wake request.
    case cannotWake(String, ConsoleModel)
    /// Another device is already using Remote Play on this console.
    case busy(String)
    /// The connection dropped and didn’t come back.
    case connectionLost(String)
    /// Remote Play is switched off on the console.
    case remotePlayOff(String, ConsoleModel)
    /// Over the internet: no PlayStation Network sign-in is kept, or Sony ended it.
    case signInNeeded
    /// Over the internet: PlayStation Network didn't answer.
    case psnUnavailable
    /// Over the internet: PlayStation Network didn't answer, turned the request down or answered
    /// oddly; the detail names the step and status, for a bug report.
    case psnRefused(detail: String)
    /// The engine failed to start the game for a reason the person can't act on; the raw text goes to the log.
    case startFailed(String)
    /// Over the internet: the console answered, but this network lets no direct connection through.
    case noPath(String)
    /// Over the internet: the game was up and the connection dropped. The engine can't
    /// reconnect such a session; the person starts a new one.
    case internetDropped(String)
    /// The system keeps Couchjet off the local network (`LocalNetworkAccess`), so no console can answer.
    case localNetworkOff

    var errorDescription: String? {
        switch self {
        case .noAnswer(let address): "No console answered at \(address). Check the number and try again."
        case .wrongCode: "That code didn’t match. Check the TV and try again."
        case .unreachable(let name): "\(name) isn’t answering. Make sure it’s plugged in and connected to the internet, then try again."
        case .cannotWake(let name, .ps5):
            "\(name) didn’t wake up. On your PS5, go to Settings ›\u{00A0}System ›\u{00A0}Power Saving ›\u{00A0}Features Available in Rest Mode, and turn on Stay Connected to the Internet and Enable Turning On PS5 from Network."
        case .cannotWake(let name, .ps4):
            "\(name) didn’t wake up. On your PS4, go to Settings ›\u{00A0}Power Saving Settings ›\u{00A0}Set Features Available in Rest Mode, and turn on Stay Connected to the Internet and Enable Turning On PS4 from Network."
        case .busy(let name): "Someone else is playing \(name) remotely. When they stop, try again."
        case .connectionLost(let name): "The connection to \(name) dropped and didn’t come back. Moving closer to your Wi-Fi router can help."
        case .remotePlayOff(let name, .ps5):
            "Remote Play is turned off on \(name). On your PS5, go to Settings ›\u{00A0}System ›\u{00A0}Remote Play and turn on Enable Remote Play."
        case .remotePlayOff(let name, .ps4):
            "Remote Play is turned off on \(name). On your PS4, go to Settings ›\u{00A0}Remote Play Connection Settings and turn on Enable Remote Play."
        case .signInNeeded: "Your PlayStation Network sign-in has run out. Sign in again, then try again."
        case .psnUnavailable: "PlayStation Network isn’t answering right now. Check your internet connection and try again in a moment."
        case .psnRefused: "PlayStation Network couldn’t start this connection. Check your internet connection and try again in a moment."
        case .startFailed(let name): "\(name) stopped the game. Try again. If it keeps happening, restart the console."
        case .noPath(let name):
            "Couldn’t find a path to \(name) from this network. Some networks, like hotel or office Wi-Fi, don’t let games through. Try another network or your phone’s hotspot."
        case .localNetworkOff:
            "Local Network is turned off for Couchjet, so it can’t reach your PlayStation. Turn it on in \(ThisDevice.privacySettings) ›\u{00A0}Local Network."
        case .internetDropped(let name): "The connection to \(name) dropped. Over the internet, a game can’t pick up where it left off on its own. Try again to get back in."
        }
    }
}

extension Color {
    init(hex: UInt32) {
        self.init(
            .sRGB,
            red: Double((hex >> 16) & 0xFF) / 255,
            green: Double((hex >> 8) & 0xFF) / 255,
            blue: Double(hex & 0xFF) / 255)
    }

    /// The near-black under everything: the backdrop's floor and the connecting screen.
    static let ink = Color(hex: 0x030509)
}
