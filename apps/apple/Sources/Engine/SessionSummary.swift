import Foundation

/// One game, added up from the engine's 1 Hz stats: how long it ran, the average delay, the frames
/// dropped and the likely cause. Shown when the stream ends and on the console's page after.
struct SessionSummary: Sendable, Equatable {
    /// Seconds of picture: stats reports with frames on screen.
    private(set) var seconds = 0
    private(set) var framesDropped: UInt64 = 0
    /// Of `framesDropped`, the frames lost on the network. The rest were dropped on this device.
    private(set) var framesLostNetwork: UInt64 = 0
    /// Seconds where the network lost enough data to show (at or above `lossyPct`).
    private(set) var lossySeconds = 0
    private(set) var reconnects = 0
    /// The engine's verdict on the link, the worst one when a reconnect measured again.
    private(set) var netCheck: NetCheck?
    private var delaySumMs = 0.0
    private var delaySamples = 0
    /// `framesDropped` counts from each stream's start; a reconnect starts it again from zero.
    private var droppedBefore: UInt64 = 0
    private var droppedNow: UInt64 = 0
    private var lostBefore: UInt64 = 0
    private var lostNow: UInt64 = 0

    /// Loss below this is noise that FEC covers; the HUD never mentions it either.
    static let lossyPct = 2.0
    /// Shorter games say too little to sum up.
    static let minimumSeconds = 10

    mutating func add(_ s: StreamStats) {
        guard s.fps > 0 else { return }
        seconds += 1
        if s.rttMs.isFinite, s.rttMs > 0 {
            delaySumMs += s.rttMs
            delaySamples += 1
        }
        if s.lossPct >= Self.lossyPct { lossySeconds += 1 }
        if s.framesDropped < droppedNow { droppedBefore += droppedNow }
        droppedNow = s.framesDropped
        framesDropped = droppedBefore + droppedNow
        if s.framesLostNetwork < lostNow { lostBefore += lostNow }
        lostNow = s.framesLostNetwork
        framesLostNetwork = lostBefore + lostNow
    }

    /// A new stream inside the same game: its drop counter starts again from zero. `linkDropped`
    /// is false for a Picture change, which restarts the stream on purpose and is no reconnect.
    mutating func restarted(linkDropped: Bool) {
        droppedBefore += droppedNow
        droppedNow = 0
        lostBefore += lostNow
        lostNow = 0
        if linkDropped { reconnects += 1 }
    }

    mutating func measured(_ check: NetCheck) {
        if netCheck.map({ Self.rank(check.grade) > Self.rank($0.grade) }) ?? true { netCheck = check }
    }

    var isWorthShowing: Bool { seconds >= Self.minimumSeconds }

    var averageDelayMs: Double? { delaySamples > 0 ? delaySumMs / Double(delaySamples) : nil }

    /// "42 min · 31 ms average delay · 12 frames dropped"
    var line: String {
        var parts = [Self.duration(seconds)]
        if let averageDelayMs { parts.append("\(Int(averageDelayMs.rounded())) ms average delay") }
        let dropped = switch framesDropped {
        case 0: "no frames dropped"
        case 1: "1 frame dropped"
        default: "\(framesDropped.formatted()) frames dropped"
        }
        parts.append(dropped)
        if reconnects > 0 { parts.append(reconnects == 1 ? "1 reconnect" : "\(reconnects) reconnects") }
        return parts.joined(separator: " · ")
    }

    /// The likely cause of a rough game in one sentence, nil when it went well.
    var cause: String? {
        let lossy = lossySeconds >= max(3, seconds / 20)
        // At most one dropped frame a minute goes unnoticed.
        let dropping = framesDropped > UInt64(seconds / 60)
        guard dropping || lossy || reconnects > 0 else { return nil }
        if let netCheck, netCheck.fix != .nothing, netCheck.fix != .useCable { return netCheck.advice }
        if lossy { return "Data was lost on the way, so the network is the likely cause." }
        if reconnects > 0 { return "The connection dropped, so the network is the likely cause." }
        // Low loss can still cost whole frames: FEC could not rebuild them, or they never came.
        if framesLostNetwork > 0 { return "Frames were lost on the way, so the network is the likely cause." }
        return "The network kept up, so the frames were dropped on this device."
    }

    private static func rank(_ grade: NetCheck.Grade) -> Int {
        switch grade {
        case .great: 0
        case .ok: 1
        case .poor: 2
        }
    }

    private static func duration(_ seconds: Int) -> String {
        if seconds < 60 { return "\(seconds) s" }
        let minutes = seconds / 60
        if minutes < 60 { return "\(minutes) min" }
        return minutes % 60 == 0 ? "\(minutes / 60) h" : "\(minutes / 60) h \(minutes % 60) min"
    }
}
