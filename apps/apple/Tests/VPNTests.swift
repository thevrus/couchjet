import Network
import Testing
@testable import Couchjet

struct VPNTests {
    @Test func tunnelInterfaceMeansVPN() {
        #expect(VPN.tunnelUp(names: ["en0", "utun4"]))
        #expect(VPN.tunnelUp(names: ["tailscale0"]))
        #expect(!VPN.tunnelUp(names: ["en0", "en7", "lo0", "awdl0"]))
        #expect(!VPN.tunnelUp(names: []))
    }

    @Test func silentUnlessSomethingFailed() {
        #expect(VPN.notice(vpnOn: true, situation: nil) == nil)
        #expect(VPN.notice(vpnOn: false, situation: .searchFoundNothing) == nil)
        #expect(VPN.notice(vpnOn: false, situation: .connectFailed) == nil)
    }

    @Test func namesTheVPNWhereItMatters() throws {
        let search = try #require(VPN.notice(vpnOn: true, situation: .searchFoundNothing))
        let failed = try #require(VPN.notice(vpnOn: true, situation: .connectFailed))
        #expect(search.hasPrefix("A VPN is on.") && search.hasSuffix("search again."))
        #expect(failed.hasPrefix("A VPN is on.") && failed.hasSuffix("try again."))
        #expect(VPN.notice(vpnOn: true, situation: .consoleSilent) == search)
    }

    @Test func onlyASetUpConsoleOnThisNetworkThatIsSilentCounts() {
        func console(_ state: ConsoleState, paired: Bool, internet: InternetConsole? = nil) -> Console {
            Console(id: "c", name: "C", model: .ps5, address: "192.168.1.2", firmware: "1",
                    state: state, runningApp: nil, isPaired: paired, link: nil, internet: internet)
        }
        #expect(VPN.situation(of: console(.unreachable, paired: true)) == .consoleSilent)
        #expect(VPN.situation(of: console(.ready, paired: true)) == nil)
        #expect(VPN.situation(of: console(.resting, paired: true)) == nil)
        #expect(VPN.situation(of: console(.unreachable, paired: false)) == nil)
        let remote = InternetConsole(id: "p", name: "C", remotePlay: true)
        #expect(VPN.situation(of: console(.unreachable, paired: true, internet: remote)) == nil)
    }
}
