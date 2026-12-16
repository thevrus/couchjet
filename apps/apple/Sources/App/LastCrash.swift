import Foundation
import MetricKit

/// The last crash, for Settings › Help › Copy Report. It comes from two places, both kept on this
/// device only: the engine's panic message (rp-ffi `keepPanics`, written as the process ends)
/// and the system's crash report (MetricKit, handed over at a later launch). Nothing is sent
/// anywhere, and the report runs both through `DiagnosticsReport.redact`.
enum LastCrash {
    static var folder: URL {
        URL.applicationSupportDirectory.appending(path: "Couchjet/Crash", directoryHint: .isDirectory)
    }
    static var panicFile: URL { folder.appending(path: "panic.txt") }
    static var systemFile: URL { folder.appending(path: "system.txt") }
    /// The oldest crash still worth a report, in days.
    static let keepDays = 30.0

    private static let subscriber = Subscriber()

    static func start() {
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        // Application Support goes into an iPad's backup: a crash report stays on the device.
        var dir = folder
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? dir.setResourceValues(values)
        keepPanics(path: panicFile.path(percentEncoded: false))
        MXMetricManager.shared.add(subscriber)
    }

    /// The report's crash section, or `nil` with no recent crash on record. The engine panic
    /// is read back through rp-ffi (`lastPanic`); the file's age decides "recent" either way.
    static func section(now: Date = .now) -> String? {
        func recent(_ url: URL) -> Bool {
            let changed = (try? url.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate
            return changed.map { now.timeIntervalSince($0) < keepDays * 86_400 } ?? false
        }
        let system = recent(systemFile) ? (try? String(contentsOf: systemFile, encoding: .utf8)) : nil
        return text(panic: recent(panicFile) ? lastPanic() : nil, system: system)
    }

    static func text(panic: PanicRecord?, system: String?) -> String? {
        var parts: [String] = []
        if let panic { parts.append(panicText(panic)) }
        if let system, !system.isEmpty { parts.append(system.trimmingCharacters(in: .newlines)) }
        return parts.isEmpty ? nil : parts.joined(separator: "\n\n")
    }

    /// The engine's last panic as two lines. `at` 0 means the file carried no time.
    static func panicText(_ panic: PanicRecord) -> String {
        let when = panic.at > 0 ? Date(timeIntervalSince1970: Double(panic.at)).ISO8601Format() : "unknown time"
        let thread = panic.thread.isEmpty ? "unknown" : panic.thread
        let location = panic.location.isEmpty ? "unknown" : panic.location
        let message = panic.message.isEmpty ? "(no message)" : panic.message
        return "Engine panicked, \(when), thread \(thread) at \(location)\n  \(message)"
    }

    /// The system's crash report in a few lines: what stopped the app, and where.
    static func summary(_ crash: MXCrashDiagnostic, at: Date) -> String {
        let meta = crash.metaData
        var lines = [
            "System crash report, \(at.ISO8601Format())",
            "  App \(crash.applicationVersion) (\(meta.applicationBuildVersion)), \(meta.osVersion), \(meta.platformArchitecture)",
        ]
        let numbers = [("exception type", crash.exceptionType), ("code", crash.exceptionCode), ("signal", crash.signal)]
            .compactMap { name, value in value.map { "\(name) \($0)" } }
        if !numbers.isEmpty { lines.append("  " + numbers.joined(separator: ", ")) }
        if let reason = crash.terminationReason { lines.append("  Termination: \(reason)") }
        if let objc = crash.exceptionReason {
            lines.append("  Exception: \(objc.exceptionName): \(objc.composedMessage)")
        }
        lines.append("  Stack of the crashed thread, as the system lists it:")
        lines += frames(crash.callStackTree.jsonRepresentation()).map { "    " + $0 }
        return lines.joined(separator: "\n")
    }

    /// "binary +offset" for each frame of the crashed thread's first stack, then each binary's
    /// UUID once, which is what symbolicating needs. The frames follow `subFrames[0]` from the
    /// root, at most `limit` of them.
    static func frames(_ json: Data, limit: Int = 30) -> [String] {
        guard let top = try? JSONSerialization.jsonObject(with: json) as? [String: Any] else { return ["(unreadable)"] }
        let tree = top["callStackTree"] as? [String: Any] ?? top
        let stacks = tree["callStacks"] as? [[String: Any]] ?? []
        let stack = stacks.first { $0["threadAttributed"] as? Bool == true } ?? stacks.first
        var frame = (stack?["callStackRootFrames"] as? [[String: Any]])?.first
        var out: [String] = []
        var binaries: [(String, String)] = []
        while let f = frame, out.count < limit {
            let name = f["binaryName"] as? String ?? "?"
            let offset = (f["offsetIntoBinaryTextSegment"] as? NSNumber)?.uint64Value ?? 0
            out.append("\(name) +0x\(String(offset, radix: 16))")
            if let uuid = f["binaryUUID"] as? String, !binaries.contains(where: { $0.0 == name }) {
                binaries.append((name, uuid))
            }
            frame = (f["subFrames"] as? [[String: Any]])?.first
        }
        if out.isEmpty { return ["(no frames)"] }
        return out + binaries.map { "\($0.0) \($0.1)" }
    }

    /// Keeps the newest crash the system hands over. Called on a system queue.
    private final class Subscriber: NSObject, MXMetricManagerSubscriber, Sendable {
        func didReceive(_ payloads: [MXDiagnosticPayload]) {
            let newest = payloads
                .flatMap { payload in (payload.crashDiagnostics ?? []).map { (payload.timeStampEnd, $0) } }
                .max { $0.0 < $1.0 }
            guard let (at, crash) = newest else { return }
            try? FileManager.default.createDirectory(at: LastCrash.folder, withIntermediateDirectories: true)
            try? LastCrash.summary(crash, at: at).write(to: LastCrash.systemFile, atomically: true, encoding: .utf8)
        }
    }
}
