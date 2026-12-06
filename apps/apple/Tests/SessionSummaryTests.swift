import Testing
@testable import Couchjet

private func second(rtt: Double = 20, loss: Double = 0, dropped: UInt64 = 0, lost: UInt64 = 0, fps: Int = 60) -> StreamStats {
    StreamStats(rttMs: rtt, fps: fps, lossPct: loss, framesDropped: dropped, framesLostNetwork: lost)
}

private func game(_ seconds: Int, _ make: (Int) -> StreamStats) -> SessionSummary {
    var s = SessionSummary()
    for i in 0..<seconds { s.add(make(i)) }
    return s
}

struct SessionSummaryTests {
    @Test func aCleanGameSaysHowLongItRanAndTheDelayWithNoCause() {
        let s = game(42 * 60) { _ in second(rtt: 31) }
        #expect(s.line == "42 min · 31 ms average delay · no frames dropped")
        #expect(s.cause == nil)
    }

    /// Seconds before the first frame, or while the picture is gone, are not play time.
    @Test func secondsWithoutAPictureDoNotCount() {
        let s = game(20) { i in second(fps: i < 5 ? 0 : 60) }
        #expect(s.line.hasPrefix("15 s ·"))
    }

    @Test func aShortGameIsNotWorthSummingUp() {
        #expect(!game(SessionSummary.minimumSeconds - 1) { _ in second() }.isWorthShowing)
        #expect(game(SessionSummary.minimumSeconds) { _ in second() }.isWorthShowing)
    }

    /// The engine's counters run on through a reconnect (one pipeline per session): the drops
    /// from before it are counted once, not again.
    @Test func aReconnectDoesNotCountEarlierDropsTwice() {
        var s = SessionSummary()
        for (d, l): (UInt64, UInt64) in [(0, 0), (2, 1), (5, 2)] { s.add(second(dropped: d, lost: l)) }
        s.restarted(linkDropped: true)
        for (d, l): (UInt64, UInt64) in [(5, 2), (6, 3)] { s.add(second(dropped: d, lost: l)) }
        #expect(s.framesDropped == 6)
        #expect(s.framesLostNetwork == 3)
        #expect(s.line.hasSuffix("6 frames dropped · 1 reconnect"))
    }

    /// Should a counter ever start again from zero, the drops before it still count.
    @Test func aCountThatGoesDownKeepsTheEarlierDrops() {
        var s = SessionSummary()
        for (d, l): (UInt64, UInt64) in [(0, 0), (2, 1), (5, 2)] { s.add(second(dropped: d, lost: l)) }
        for (d, l): (UInt64, UInt64) in [(0, 0), (1, 0), (3, 1)] { s.add(second(dropped: d, lost: l)) }
        #expect(s.framesDropped == 8)
        #expect(s.framesLostNetwork == 3)
    }

    /// A Picture change restarts the stream on purpose: no reconnect, and no blame on the network.
    @Test func aPictureChangeIsNoReconnect() {
        var s = game(60) { _ in second() }
        s.restarted(linkDropped: false)
        #expect(s.reconnects == 0)
        #expect(s.cause == nil)
    }

    @Test func aDroppedLinkWithoutLossStillBlamesTheNetwork() {
        var s = game(60) { _ in second() }
        s.restarted(linkDropped: true)
        #expect(s.cause == "The connection dropped, so the network is the likely cause.")
    }

    /// The engine's own measurement names the fix better than a guess from the counters.
    @Test func aMeasuredNetworkProblemIsTheCause() {
        var s = game(120) { i in second(loss: i % 10 == 0 ? 5 : 0, dropped: UInt64(i)) }
        s.measured(NetCheck(grade: .great, fix: .nothing, advice: "Great: wired, 2 ms"))
        s.measured(NetCheck(grade: .poor, fix: .wifiBusy, advice: "Wi-Fi is busy."))
        s.measured(NetCheck(grade: .ok, fix: .uneven, advice: "Uneven."))
        #expect(s.netCheck?.fix == .wifiBusy)
        #expect(s.cause == "Wi-Fi is busy.")
    }

    @Test func lossWithoutAVerdictBlamesTheNetwork() {
        let s = game(120) { i in second(loss: i % 10 == 0 ? 5 : 0) }
        #expect(s.cause == "Data was lost on the way, so the network is the likely cause.")
    }

    @Test func dropsOnAGoodNetworkBlameThisDevice() {
        var s = game(120) { i in second(dropped: UInt64(i / 10)) }
        s.measured(NetCheck(grade: .great, fix: .nothing, advice: "Great: wired, 2 ms"))
        #expect(s.cause == "The network kept up, so the frames were dropped on this device.")
    }

    /// Frames lost on the network with loss under `lossyPct` are still the network's, not this device's.
    @Test func framesLostOnTheNetworkUnderLowLossBlameTheNetwork() {
        var s = game(120) { i in second(loss: 0.5, dropped: UInt64(i / 10), lost: UInt64(i / 20)) }
        s.measured(NetCheck(grade: .great, fix: .nothing, advice: "Great: wired, 2 ms"))
        #expect(s.lossySeconds == 0)
        #expect(s.framesLostNetwork == 5)
        #expect(s.cause == "Frames were lost on the way, so the network is the likely cause.")
    }

    /// One dropped frame a minute goes unnoticed: no cause to name.
    @Test func aFewDropsInALongGameAreNotACause() {
        let s = game(600) { i in second(dropped: i >= 300 ? 3 : 0) }
        #expect(s.framesDropped == 3)
        #expect(s.cause == nil)
    }
}
