import Foundation
import GameController
import os
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// What Settings › Help › Copy Report puts on the clipboard: the app and system versions, the
/// picture settings, and the last stream's connection check and final minute of log lines.
/// Kept in memory only; a new stream replaces the last one. The console's name, id and address
/// and anything that looks like an address or a key are left out when the report is written.
struct DiagnosticsLog: Sendable {
    /// How much of the stream's end is kept, in seconds before its newest line.
    static let window: TimeInterval = 60
    /// Three engine lines and one stats line a second fit four times over.
    static let limit = 1000

    struct Session: Sendable, Equatable {
        /// Names this game: a stopped game's late events must not land in the next one's report.
        var id = UUID()
        var started: Date
        var model: String
        var firmware: String
        var overInternet: Bool
        var asked: String
        /// The console's name, id and address: never written, and cut from every line.
        var secrets: [String]
        var picture: String?
        var netCheck: String?
        /// `nil` while the stream runs.
        var ending: String?
    }

    struct Entry: Sendable, Equatable {
        var at: Date
        var line: String
    }

    private(set) var session: Session?
    private(set) var entries: [Entry] = []

    /// Starts a new report and returns its id, which every later call passes back.
    @discardableResult
    mutating func begin(_ console: Console, options: StreamOptions, overInternet: Bool, at now: Date = .now) -> UUID {
        let asked = "\(options.resolution)p, \(options.fps) fps, HDR \(options.hdr ? "on" : "off"), "
            + "more bitrate \(options.highQuality ? "on" : "off"), "
            + "bitrate \(options.bitrateKbps.map { "manual \($0 / 1000) Mbps" } ?? "automatic"), microphone \(options.microphone ? "on" : "off")"
        let session = Session(
            started: now, model: console.model.rawValue, firmware: console.firmware, overInternet: overInternet,
            asked: asked, secrets: [console.name, console.id, console.address, console.internetID ?? ""])
        self.session = session
        entries = []
        return session.id
    }

    mutating func note(_ line: String, for id: UUID, at now: Date = .now) {
        guard session?.id == id else { return }
        entries.append(Entry(at: now, line: line))
        let oldest = now.addingTimeInterval(-Self.window)
        if let keep = entries.firstIndex(where: { $0.at >= oldest }), keep > 0 { entries.removeFirst(keep) }
        if entries.count > Self.limit { entries.removeFirst(entries.count - Self.limit) }
    }

    mutating func picture(_ summary: String, for id: UUID) { if session?.id == id { session?.picture = summary } }
    mutating func netCheck(_ advice: String, for id: UUID) { if session?.id == id { session?.netCheck = advice } }
    mutating func end(_ how: String, for id: UUID) { if session?.id == id { session?.ending = how } }
}

/// This device's side of the report, read when the report is made.
struct DiagnosticsDevice: Sendable, Equatable {
    var app: String
    var system: String
    var hardware: String
    var controllers: [String]
    /// "name=value" for each picture and control setting that shapes a stream.
    var settings: [String]
}

enum DiagnosticsReport {
    static let log = OSAllocatedUnfairLock(initialState: DiagnosticsLog())

    /// The report as plain text, ready to paste into an issue.
    /// `crash`: the last crash on record (`LastCrash.section()`), if any. `known`: the saved
    /// consoles' names, ids and addresses, cut from every line like the last game's.
    static func text(_ log: DiagnosticsLog, device: DiagnosticsDevice, crash: String? = nil, known: [String] = []) -> String {
        let redact = Redactor(secrets: (log.session?.secrets ?? []) + known)
        var out = [
            "Couchjet report",
            "App: \(device.app)",
            "System: \(device.system), \(device.hardware)",
            "Controllers: \(device.controllers.isEmpty ? "none" : device.controllers.joined(separator: ", "))",
            "Settings: \(device.settings.joined(separator: " "))",
            "",
        ]
        if let session = log.session {
            out += [
                "Last game",
                "Console: \(session.model), system software \(session.firmware.isEmpty ? "unknown" : session.firmware)",
                "Route: \(session.overInternet ? "over the internet" : "home network")",
                "Asked for: \(session.asked)",
                "Picture: \(session.picture ?? "never started")",
                "Connection check: \(session.netCheck.map(redact.callAsFunction) ?? "not measured")",
                "Ended: \(session.ending.map(redact.callAsFunction) ?? "still playing")",
                "",
                "Log, last \(Int(DiagnosticsLog.window)) seconds (time since the game started)",
            ]
            out += log.entries.map { entry in
                String(format: "%7.1fs ", entry.at.timeIntervalSince(session.started)) + redact(entry.line)
            }
            if log.entries.isEmpty { out.append("(empty)") }
        } else {
            out.append("No game has been played since Couchjet was opened.")
        }
        if let crash {
            out += ["", "Last crash"] + crash.split(separator: "\n", omittingEmptySubsequences: false).map { redact(String($0)) }
        }
        if log.session != nil || crash != nil {
            out += ["", "Left out: the console's name and id, network addresses and keys."]
        }
        return out.joined(separator: "\n")
    }

    /// Cuts the given words, network addresses (IPv4, IPv6, MAC) and long hex runs (keys, ids)
    /// from a line. Engine lines shouldn't carry any; this is the second lock on the door.
    static func redact(_ line: String, secrets: [String]) -> String { Redactor(secrets: secrets)(line) }

    /// `redact` for a whole report: its patterns are compiled once, not once per line.
    struct Redactor {
        private let rules: [(NSRegularExpression, String)]

        init(secrets: [String]) {
            // Longest first, so a name that contains the address is cut whole. Whole words only: a
            // console named "Net" must not eat `fps_net`.
            let words = Set(secrets.filter { $0.count >= 3 }).sorted { $0.count > $1.count }
                .map(NSRegularExpression.escapedPattern(for:))
            let console = words.isEmpty ? nil : try? NSRegularExpression(
                pattern: "(?<![A-Za-z0-9_])(?:" + words.joined(separator: "|") + ")(?![A-Za-z0-9_])",
                options: .caseInsensitive)
            rules = (console.map { [($0, "<console>")] } ?? []) + Self.fixed
        }

        func callAsFunction(_ line: String) -> String {
            rules.reduce(line) { text, rule in
                rule.0.stringByReplacingMatches(in: text, range: NSRange(text.startIndex..., in: text), withTemplate: rule.1)
            }
        }

        private nonisolated(unsafe) static let fixed: [(NSRegularExpression, String)] = {
            let hex = "[0-9A-Fa-f]{1,4}"
            return [
                // A home folder names its owner.
                (#"(/Users|/home)/[^/\s]+"#, "$1/<user>"),
                // An app container's id is this device's own.
                ("/[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}", "/<id>"),
                (#"\b\d{1,3}(?:\.\d{1,3}){3}\b"#, "<address>"),
                // IPv6 and MAC: four or more groups, or any form with "::".
                ("(?<![0-9A-Za-z:])(?:(?:\(hex):){3,7}\(hex)|(?:\(hex):)*(?:\(hex))?::(?:\(hex):)*(?:\(hex))?)(?![0-9A-Za-z:])", "<address>"),
                ("(?<![0-9A-Fa-f])[0-9A-Fa-f]{16,}(?![0-9A-Fa-f])", "<key>"),
            ].map { (try! NSRegularExpression(pattern: $0.0), $0.1) }
        }()
    }

    /// The settings worth a line: what changes the picture, the sound path and the input path.
    static let settingKeys = [
        SettingKey.quality, SettingKey.hdr, SettingKey.frameRate, SettingKey.bitrateManual, SettingKey.bitrateMbps, SettingKey.generatedFrames, SettingKey.sharpen,
        SettingKey.upscale, SettingKey.deband, SettingKey.chroma, SettingKey.microphone, SettingKey.haptics,
        SettingKey.adaptiveTriggers, SettingKey.keyboardMouse, SettingKey.pictureInPicture,
    ]

    @MainActor
    static func device(defaults: UserDefaults = .standard) -> DiagnosticsDevice {
        let info = Bundle.main.infoDictionary
        let version = info?["CFBundleShortVersionString"] as? String ?? "?"
        let build = info?["CFBundleVersion"] as? String ?? "?"
        return DiagnosticsDevice(
            app: "\(version) (\(build)) on \(ThisDevice.name)",
            system: ProcessInfo.processInfo.operatingSystemVersionString,
            hardware: hardware(),
            controllers: GCController.controllers().map { $0.productCategory },
            settings: settingKeys.map { key in
                "\(key)=\(defaults.object(forKey: key).map { "\($0)" } ?? "default")"
            })
    }

    /// The model identifier ("Mac16,1", "iPad14,3"), which names no one.
    private static func hardware() -> String {
        #if os(macOS)
        let name = "hw.model"
        #else
        let name = "hw.machine"
        #endif
        var size = 0
        guard sysctlbyname(name, nil, &size, nil, 0) == 0, size > 0 else { return "unknown" }
        var bytes = [CChar](repeating: 0, count: size)
        guard sysctlbyname(name, &bytes, &size, nil, 0) == 0 else { return "unknown" }
        return String(decoding: bytes.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }, as: UTF8.self)
    }

    /// The report as of now, secrets removed.
    @MainActor
    static func current() -> String {
        text(log.withLock { $0 }, device: device(), crash: LastCrash.section(), known: Library.savedSecrets())
    }

    /// Writes the report to the clipboard.
    @MainActor
    static func copy() {
        let report = current()
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(report, forType: .string)
        #else
        UIPasteboard.general.string = report
        #endif
    }
}
