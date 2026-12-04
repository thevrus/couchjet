import Foundation

/// An anonymous count of installs and active days, per platform, sent to PostHog. It sends the event,
/// the platform and the app version, and nothing else: no user or device ID (each event gets a fresh
/// random ID), no console or PSN data, no cookies, no location lookup. A build with no
/// `CouchjetPostHogKey` makes no network request.
enum InstallCount {
    enum Event: String, Sendable { case install, active }

    /// What is remembered between launches.
    struct State: Equatable, Sendable {
        var installSent: Bool
        /// The UTC day (yyyy-MM-dd) the last `active` was accepted.
        var lastActiveDay: String?
    }

    /// Which events this launch owes the server: the install until it is accepted, then one
    /// `active` per UTC day.
    static func events(for state: State, today: String) -> [Event] {
        var owed: [Event] = []
        if !state.installSent { owed.append(.install) }
        if state.lastActiveDay != today { owed.append(.active) }
        return owed
    }

    /// Today's UTC day as yyyy-MM-dd.
    static func day(_ date: Date) -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = TimeZone(identifier: "UTC")
        f.calendar = Calendar(identifier: .gregorian)
        f.dateFormat = "yyyy-MM-dd"
        return f.string(from: date)
    }

    /// PostHog's capture endpoint (US cloud).
    static let endpoint = URL(string: "https://us.i.posthog.com/i/v0/e/")!

    /// The configured PostHog project key; empty or malformed means counting is off.
    static func projectKey(_ raw: String?) -> String? {
        let key = (raw ?? "").trimmingCharacters(in: .whitespaces)
        guard key.hasPrefix("phc_"), key.count > 4, key.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "_") })
        else { return nil }
        return key
    }

    /// The exact request body. `distinct_id` is new on every event, so events cannot be tied together;
    /// PostHog keeps no person profile and does no location lookup for them.
    static func body(_ event: Event, key: String, platform: String, version: String, id: UUID = UUID()) -> Data {
        let json: [String: Any] = [
            "api_key": key,
            "event": "app_\(event.rawValue)",
            "distinct_id": id.uuidString,
            "properties": [
                "platform": platform,
                "version": version,
                "$process_person_profile": false,
                "$geoip_disable": true,
            ],
        ]
        return (try? JSONSerialization.data(withJSONObject: json, options: [.sortedKeys])) ?? Data()
    }

    #if os(macOS)
    static let platform = "macos"
    #else
    static let platform = ThisDevice.isPhone ? "ios" : "ipados"
    #endif

    /// The old "Count this install" switch. Only `false` is read, and nothing writes it now.

    static let optedOutKey = "privacy.countInstall"

    static func optedOut(_ defaults: UserDefaults) -> Bool {
        defaults.object(forKey: optedOutKey) as? Bool == false
    }

    private static let installSentKey = "count.installSent"
    private static let lastActiveKey = "count.lastActiveDay"

    /// Runs once at launch, in the background. Never blocks, never reports an error, never retries
    /// before the next launch.
    static func start(
        bundle: Bundle = .main, defaults: UserDefaults = .standard, now: Date = Date(),
        send: @escaping @Sendable (URLRequest) async -> Bool = InstallCount.post
    ) {
        guard let key = projectKey(bundle.object(forInfoDictionaryKey: "CouchjetPostHogKey") as? String),
              let version = bundle.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        else { return }
        // Someone who turned off "Count this install" while the switch existed stays uncounted.
        guard !optedOut(defaults) else { return }
        let today = day(now)
        let state = State(
            installSent: defaults.bool(forKey: installSentKey),
            lastActiveDay: defaults.string(forKey: lastActiveKey))
        let owed = events(for: state, today: today)
        guard !owed.isEmpty else { return }
        nonisolated(unsafe) let defaults = defaults
        Task.detached(priority: .background) {
            for event in owed {
                var request = URLRequest(url: endpoint, timeoutInterval: 10)
                request.httpMethod = "POST"
                request.setValue("application/json", forHTTPHeaderField: "Content-Type")
                request.httpBody = body(event, key: key, platform: platform, version: version)
                request.httpShouldHandleCookies = false
                guard await send(request) else { continue }
                switch event {
                case .install: defaults.set(true, forKey: installSentKey)
                case .active: defaults.set(today, forKey: lastActiveKey)
                }
            }
        }
    }

    /// True on a 2xx answer. An ephemeral session keeps no cookies, cache or credentials.
    @Sendable static func post(_ request: URLRequest) async -> Bool {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpCookieStorage = nil
        configuration.httpShouldSetCookies = false
        configuration.urlCache = nil
        configuration.timeoutIntervalForRequest = 10
        configuration.timeoutIntervalForResource = 10
        let session = URLSession(configuration: configuration)
        defer { session.finishTasksAndInvalidate() }
        guard let (_, response) = try? await session.data(for: request),
              let http = response as? HTTPURLResponse else { return false }
        return (200..<300).contains(http.statusCode)
    }
}
