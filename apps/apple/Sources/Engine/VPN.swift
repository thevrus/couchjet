import Network
import Observation
import SwiftUI

/// Whether a VPN or tunnel is up on this device, and the one quiet line that says so when it
/// may be why a console can't be found or reached.
///
/// Detection is a heuristic, on both platforms. Apple has no public "a VPN is on" signal for an
/// app: `NWPath` has no VPN property, and Apple's own engineers say VPNs come in several kinds
/// (packet tunnel, per-app, app proxy) and can be layered. What the Network framework does show
/// is the names of the interfaces on the path, and rp-net keeps the list of tunnel names
/// (utun, wg, tailscale…) the connection verdict uses, so this notice and that verdict agree:
/// "up" means the path offers an interface whose name is a tunnel name. On macOS the system
/// keeps a few utun interfaces of its own, which usually are not offered to the path, but a Mac
/// with a transparent proxy or another tunnel product can read as "on" without a VPN, and a
/// per-app VPN other apps use may not show at all.
/// `COUCHJET_MOCK_VPN=1` forces it on.
@Observable @MainActor
final class VPN {
    static let shared = VPN()

    /// A tunnel interface is on the current path, or the mock says so.
    private(set) var isOn: Bool

    @ObservationIgnored private let monitor = NWPathMonitor()

    private init() {
        isOn = Self.forced
        monitor.pathUpdateHandler = { [weak self] path in
            let up = Self.tunnelUp(names: path.availableInterfaces.map(\.name))
            Task { @MainActor in self?.isOn = up || Self.forced }
        }
        monitor.start(queue: DispatchQueue(label: "Couchjet.vpn"))
    }

    private nonisolated static var forced: Bool {
        ProcessInfo.processInfo.environment["COUCHJET_MOCK_VPN"] == "1"
    }

    /// A tunnel is an interface whose name is on rp-net's tunnel list, the same list the
    /// connection verdict reads.
    nonisolated static func tunnelUp(names: [String]) -> Bool {
        names.contains { isTunnelInterface(name: $0) }
    }

    /// Where the notice may show.
    enum Situation {
        /// The search is done and found no console.
        case searchFoundNothing
        /// A set-up console on this network doesn't answer.
        case consoleSilent
        /// A connect or a running session failed, at home or over the internet.
        case connectFailed
    }

    /// The line to show, or nil: only while a VPN is on, and only where something already went wrong.
    nonisolated static func notice(vpnOn: Bool, situation: Situation?) -> String? {
        guard vpnOn, let situation else { return nil }
        switch situation {
        case .searchFoundNothing, .consoleSilent:
            return "A VPN is on. It can hide your PlayStation on this network. Turn it off and search again."
        case .connectFailed:
            return "A VPN is on. It can block the connection to your PlayStation. Turn it off and try again."
        }
    }

    /// A console that should answer but doesn't; one known only from the account, or not set up, doesn't count.
    nonisolated static func situation(of console: Console) -> Situation? {
        console.state == .unreachable && console.isPaired && !console.playsOverInternet ? .consoleSilent : nil
    }
}
