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
            + "more bitrate \(options.highQuality ? "on" : "off"), microphone \(options.microphone ? "on" : "off")"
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
    static func text(_ log: DiagnosticsLog, device: DiagnosticsDevice) -> String {
        var out = [
            "Couchjet report",
            "App: \(device.app)",
            "System: \(device.system), \(device.hardware)",
            "Controllers: \(device.controllers.isEmpty ? "none" : device.controllers.joined(separator: ", "))",
            "Settings: \(device.settings.joined(separator: " "))",
            "",
        ]
        guard let session = log.session else {
            out.append("No game has been played since Couchjet was opened.")
            return out.joined(separator: "\n")
        }
        let secrets = session.secrets
        out += [
            "Last game",
            "Console: \(session.model), system software \(session.firmware.isEmpty ? "unknown" : session.firmware)",
            "Route: \(session.overInternet ? "over the internet" : "home network")",
            "Asked for: \(session.asked)",
            "Picture: \(session.picture ?? "never started")",
            "Connection check: \(session.netCheck.map { redact($0, secrets: secrets) } ?? "not measured")",
            "Ended: \(session.ending.map { redact($0, secrets: secrets) } ?? "still playing")",
            "",
            "Log, last \(Int(DiagnosticsLog.window)) seconds (time since the game started)",
        ]
        out += log.entries.map { entry in
            let seconds = entry.at.timeIntervalSince(session.started)
            return String(format: "%7.1fs ", seconds) + redact(entry.line, secrets: secrets)
        }
        if log.entries.isEmpty { out.append("(empty)") }
        out += ["", "Left out: the console's name and id, network addresses and keys."]
        return out.joined(separator: "\n")
    }

    /// Cuts the given words, network addresses (IPv4, IPv6, MAC) and long hex runs (keys, ids)
    /// from a line. Engine lines shouldn't carry any; this is the second lock on the door.
    static func redact(_ line: String, secrets: [String]) -> String {
        var text = line
        // Longest first, so a name that contains the address is cut whole. Whole words only: a
        // console named "Net" must not eat `fps_net`.
        for secret in secrets.sorted(by: { $0.count > $1.count }) where secret.count >= 3 {
            let word = "(?<![A-Za-z0-9_])" + NSRegularExpression.escapedPattern(for: secret) + "(?![A-Za-z0-9_])"
            text = text.replacingOccurrences(of: word, with: "<console>", options: [.regularExpression, .caseInsensitive])
        }
        let hex = "[0-9A-Fa-f]{1,4}"
        let patterns = [
            (#"\b\d{1,3}(?:\.\d{1,3}){3}\b"#, "<address>"),
            // IPv6 and MAC: four or more groups, or any form with "::".
            ("(?<![0-9A-Za-z:])(?:(?:\(hex):){3,7}\(hex)|(?:\(hex):)*(?:\(hex))?::(?:\(hex):)*(?:\(hex))?)(?![0-9A-Za-z:])", "<address>"),
            ("(?<![0-9A-Fa-f])[0-9A-Fa-f]{16,}(?![0-9A-Fa-f])", "<key>"),
        ]
        for (pattern, replacement) in patterns {
            text = text.replacingOccurrences(of: pattern, with: replacement, options: .regularExpression)
        }
        return text
    }

    /// The settings worth a line: what changes the picture, the sound path and the input path.
    static let settingKeys = [
        SettingKey.quality, SettingKey.hdr, SettingKey.frameRate, SettingKey.generatedFrames, SettingKey.sharpen,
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

    /// Writes the report to the clipboard.
    @MainActor
    static func copy() {
        let report = text(log.withLock { $0 }, device: device())
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(report, forType: .string)
        #else
        UIPasteboard.general.string = report
        #endif
    }
}
