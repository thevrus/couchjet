import Foundation
import Testing
@testable import Couchjet

struct DiagnosticsReportTests {
    private let start = Date(timeIntervalSince1970: 1_000_000)
    private let device = DiagnosticsDevice(
        app: "1.0 (7) on Mac", system: "Version 26.1", hardware: "Mac16,1", controllers: ["DualSense"],
        settings: ["stream.quality=auto"])

    private func console(name: String = "Den PS5", address: String = "192.168.1.20") -> Console {
        Console(id: "ab12cd34", name: name, model: .ps5, address: address, firmware: "10.01",
                state: .ready, runningApp: nil, isPaired: true, link: nil,
                internet: InternetConsole(id: "psn-console-77", name: name, remotePlay: true))
    }

    private func began(_ console: Console? = nil) -> (DiagnosticsLog, UUID) {
        var log = DiagnosticsLog()
        let id = log.begin(console ?? self.console(), options: StreamOptions(), overInternet: false, at: start)
        return (log, id)
    }

    @Test func saysSoWhenNothingWasPlayed() {
        let text = DiagnosticsReport.text(DiagnosticsLog(), device: device)
        #expect(text.contains("App: 1.0 (7) on Mac"))
        #expect(text.contains("Controllers: DualSense"))
        #expect(text.hasSuffix("No game has been played since Couchjet was opened."))
    }

    @Test func saysWhetherTheBitrateWasAskedFor() {
        var log = DiagnosticsLog()
        log.begin(console(), options: StreamOptions(), overInternet: false, at: start)
        #expect(DiagnosticsReport.text(log, device: device).contains("bitrate automatic"))
        log.begin(console(), options: StreamOptions(bitrateKbps: StreamBitrate.kbps(manual: true, mbps: 20)), overInternet: false, at: start)
        #expect(DiagnosticsReport.text(log, device: device).contains("bitrate manual 20 Mbps"))
        #expect(StreamBitrate.kbps(manual: false, mbps: 20) == nil)
        #expect(StreamBitrate.kbps(manual: true, mbps: 500) == UInt32(StreamBitrate.maxMbps * 1000))
    }

    @Test func keepsOnlyTheLastMinute() {
        var (log, id) = began()
        for second in 0..<200 { log.note("line \(second)", for: id, at: start.addingTimeInterval(Double(second))) }
        #expect(log.entries.first?.line == "line 139")
        #expect(log.entries.last?.line == "line 199")
    }

    @Test func neverGrowsPastTheLimit() {
        var (log, id) = began()
        for n in 0..<(DiagnosticsLog.limit + 50) { log.note("line \(n)", for: id, at: start) }
        #expect(log.entries.count == DiagnosticsLog.limit)
        #expect(log.entries.last?.line == "line \(DiagnosticsLog.limit + 49)")
    }

    @Test func aNewGameReplacesTheLastOne() {
        var (log, id) = began()
        log.note("old", for: id, at: start)
        log.end("stopped", for: id)
        log.begin(console(), options: StreamOptions(), overInternet: true, at: start.addingTimeInterval(500))
        #expect(log.entries.isEmpty)
        #expect(log.session?.ending == nil)
        #expect(log.session?.overInternet == true)
    }

    @Test func leavesOutTheConsoleAddressesAndKeys() {
        var (log, id) = began()
        log.netCheck("Great: wired, 2 ms", for: id)
        log.note("connect to 192.168.1.20 failed", for: id, at: start.addingTimeInterval(1))
        log.note("peer fe80::1c2a:3bff:fe4d:5e6f mac a4:83:e7:12:34:56", for: id, at: start.addingTimeInterval(2))
        log.note("key 00112233445566778899aabbccddeeff for DEN PS5", for: id, at: start.addingTimeInterval(3))
        log.end("other(message: \"host 10.0.0.7:9295 refused\")", for: id)
        log.note("id ab12cd34 psn psn-console-77 key 0x00112233445566778899aabbccddeeff", for: id, at: start.addingTimeInterval(4))
        log.note("loopback ::1 and fe80::1 answered", for: id, at: start.addingTimeInterval(5))
        let text = DiagnosticsReport.text(log, device: device)
        let secrets = ["192.168.1.20", "10.0.0.7", "fe80", "a4:83", "00112233", "Den PS5", "DEN PS5", "ab12cd34",
                       "psn-console-77", "::1"]
        for secret in secrets {
            #expect(!text.contains(secret), "\(secret) is in the report")
        }
        #expect(text.contains("connect to <console> failed"))
        #expect(text.contains("peer <address> mac <address>"))
        #expect(text.contains("loopback <address> and <address> answered"))
        #expect(text.contains("id <console> psn <console> key 0x<key>"))
        #expect(text.contains("Ended: other(message: \"host <address>:9295 refused\")"))
        #expect(text.contains("Connection check: Great: wired, 2 ms"))
    }

    @Test func keepsStatsLinesWhole() {
        let line = "stats fps_presented=59.9 fps_net=60.0 dropped=0 lost_net=0 late=0 dropped_display=0 glass_ms=4.2 rtt_ms=1.5 mbps=28.75 loss_pct=0.0"
        #expect(DiagnosticsReport.redact(line, secrets: ["Living Room", "", "ab"]) == line)
        let engine = "engine frames=60 fec=0 corrupt=0 lost=0 recv=1020 kbytes=3500 late=0 pool=0 gated=0 idr=0"
        #expect(DiagnosticsReport.redact(engine, secrets: []) == engine)
    }

    @Test func timesAreSinceTheGameStarted() {
        var (log, id) = began()
        log.note("connecting", for: id, at: start.addingTimeInterval(2.5))
        let text = DiagnosticsReport.text(log, device: device)
        #expect(text.contains("    2.5s connecting"))
        #expect(text.contains("Console: PS5, system software 10.01"))
        #expect(text.contains("Ended: still playing"))
    }

    @Test func aConsoleFoundByNameIsLeftOutToo() {
        var (log, id) = began(console(address: "ps5-den.local"))
        log.note("not an IP address: ps5-den.local", for: id, at: start)
        #expect(DiagnosticsReport.text(log, device: device).contains("not an IP address: <console>"))
    }

    @Test func aShortConsoleNameDoesNotEatTheStats() {
        var (log, id) = began(console(name: "Net"))
        log.note("stats fps_net=60.0 for Net", for: id, at: start)
        #expect(DiagnosticsReport.text(log, device: device).contains("stats fps_net=60.0 for <console>"))
    }

    @Test func aStoppedGamesLateEventsStayOutOfTheNextReport() {
        var (log, old) = began()
        let new = log.begin(console(), options: StreamOptions(), overInternet: false, at: start.addingTimeInterval(10))
        log.note("ended: stopped", for: old, at: start.addingTimeInterval(11))
        log.end("stopped", for: old)
        log.picture("old picture", for: old)
        log.netCheck("old check", for: old)
        #expect(log.entries.isEmpty)
        #expect(log.session?.ending == nil && log.session?.picture == nil && log.session?.netCheck == nil)
        log.note("connecting", for: new, at: start.addingTimeInterval(12))
        #expect(log.entries.map(\.line) == ["connecting"])
    }

    @Test func rustPathsAndClockTimesSurvive() {
        let line = "io::Error at 12:30 in rp_core::engine: timed out"
        #expect(DiagnosticsReport.redact(line, secrets: []) == line)
    }
}
