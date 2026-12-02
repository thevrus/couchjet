import Foundation
import Testing
@testable import Couchjet

struct DiagnosticsReportTests {
    private let start = Date(timeIntervalSince1970: 1_000_000)
    private let device = DiagnosticsDevice(
        app: "1.0 (7) on Mac", system: "Version 26.1", hardware: "Mac16,1", controllers: ["DualSense"],
        settings: ["stream.quality=auto"])

    private func console() -> Console {
        Console(id: "0011223344556677", name: "Den PS5", model: .ps5, address: "192.168.1.20", firmware: "10.01",
                state: .ready, runningApp: nil, isPaired: true, link: nil)
    }

    private func began() -> DiagnosticsLog {
        var log = DiagnosticsLog()
        log.begin(console(), options: StreamOptions(), overInternet: false, at: start)
        return log
    }

    @Test func saysSoWhenNothingWasPlayed() {
        let text = DiagnosticsReport.text(DiagnosticsLog(), device: device)
        #expect(text.contains("App: 1.0 (7) on Mac"))
        #expect(text.contains("Controllers: DualSense"))
        #expect(text.hasSuffix("No game has been played since Couchjet was opened."))
    }

    @Test func keepsOnlyTheLastMinute() {
        var log = began()
        for second in 0..<200 { log.note("line \(second)", at: start.addingTimeInterval(Double(second))) }
        #expect(log.entries.first?.line == "line 139")
        #expect(log.entries.last?.line == "line 199")
    }

    @Test func neverGrowsPastTheLimit() {
        var log = began()
        for n in 0..<(DiagnosticsLog.limit + 50) { log.note("line \(n)", at: start) }
        #expect(log.entries.count == DiagnosticsLog.limit)
        #expect(log.entries.last?.line == "line \(DiagnosticsLog.limit + 49)")
    }

    @Test func aNewGameReplacesTheLastOne() {
        var log = began()
        log.note("old", at: start)
        log.end("stopped")
        log.begin(console(), options: StreamOptions(), overInternet: true, at: start.addingTimeInterval(500))
        #expect(log.entries.isEmpty)
        #expect(log.session?.ending == nil)
        #expect(log.session?.overInternet == true)
    }

    @Test func leavesOutTheConsoleAddressesAndKeys() {
        var log = began()
        log.netCheck("Great: wired, 2 ms")
        log.note("connect to 192.168.1.20 failed", at: start.addingTimeInterval(1))
        log.note("peer fe80::1c2a:3bff:fe4d:5e6f mac a4:83:e7:12:34:56", at: start.addingTimeInterval(2))
        log.note("key 00112233445566778899aabbccddeeff for DEN PS5", at: start.addingTimeInterval(3))
        log.end("other(message: \"host 10.0.0.7:9295 refused\")")
        let text = DiagnosticsReport.text(log, device: device)
        for secret in ["192.168.1.20", "10.0.0.7", "fe80", "a4:83", "00112233", "Den PS5", "DEN PS5"] {
            #expect(!text.contains(secret), "\(secret) is in the report")
        }
        #expect(text.contains("connect to <console> failed"))
        #expect(text.contains("Ended: other(message: \"host <address>:9295 refused\")"))
        #expect(text.contains("Connection check: Great: wired, 2 ms"))
    }

    @Test func keepsStatsLinesWhole() {
        let line = "stats fps_presented=59.9 fps_net=60.0 dropped=0 glass_ms=4.2 rtt_ms=1.5 mbps=28.75 loss_pct=0.0"
        #expect(DiagnosticsReport.redact(line, secrets: ["Living Room", "", "ab"]) == line)
        let engine = "engine frames=60 fec=0 corrupt=0 lost=0 recv=1020 kbytes=3500 late=0 pool=0 gated=0 idr=0"
        #expect(DiagnosticsReport.redact(engine, secrets: []) == engine)
    }

    @Test func timesAreSinceTheGameStarted() {
        var log = began()
        log.note("connecting", at: start.addingTimeInterval(2.5))
        let text = DiagnosticsReport.text(log, device: device)
        #expect(text.contains("    2.5s connecting"))
        #expect(text.contains("Console: PS5, system software 10.01"))
        #expect(text.contains("Ended: still playing"))
    }
}
