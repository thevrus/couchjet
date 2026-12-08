import Foundation

/// The one way the app talks to PostHog, for the install count and for feedback. Every event is
/// anonymous: a fresh random ID (events can't be tied together), no person profile, no location
/// lookup, no cookies. A build with no `CouchjetPostHogKey` sends nothing.
enum PostHog {
    /// PostHog's capture endpoint (US cloud).
    static let endpoint = URL(string: "https://us.i.posthog.com/i/v0/e/")!

    #if os(macOS)
    static let platform = "macos"
    #else
    static let platform = ThisDevice.isPhone ? "ios" : "ipados"
    #endif

    /// The configured PostHog project key; empty or malformed means sending is off.
    static func projectKey(_ raw: String?) -> String? {
        let key = (raw ?? "").trimmingCharacters(in: .whitespaces)
        guard key.hasPrefix("phc_"), key.count > 4, key.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "_") })
        else { return nil }
        return key
    }

    /// What every event needs from the build: the project key and the app version.
    struct Config: Sendable {
        var key: String
        var version: String
    }

    /// Nil when the build has no valid key, so nothing is sent.
    static func config(_ bundle: Bundle = .main) -> Config? {
        guard let key = projectKey(bundle.object(forInfoDictionaryKey: "CouchjetPostHogKey") as? String),
              let version = bundle.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        else { return nil }
        return Config(key: key, version: version)
    }

    /// The exact request body: `event` with `properties`, plus the platform, the version and the
    /// two properties that keep it anonymous.
    static func body(
        _ event: String, properties: [String: Any] = [:], key: String, platform: String, version: String,
        id: UUID = UUID()
    ) -> Data {
        var properties = properties
        properties["platform"] = platform
        properties["version"] = version
        properties["$process_person_profile"] = false
        properties["$geoip_disable"] = true
        let json: [String: Any] = ["api_key": key, "event": event, "distinct_id": id.uuidString, "properties": properties]
        return (try? JSONSerialization.data(withJSONObject: json, options: [.sortedKeys])) ?? Data()
    }

    /// One event, sent without cookies.
    static func request(_ body: Data) -> URLRequest {
        var request = URLRequest(url: endpoint, timeoutInterval: 10)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = body
        request.httpShouldHandleCookies = false
        return request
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
