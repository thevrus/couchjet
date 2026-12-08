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

    /// The exact request body: the event name and nothing beyond `PostHog.body`'s anonymous base.
    static func body(_ event: Event, key: String, platform: String, version: String, id: UUID = UUID()) -> Data {
        PostHog.body("app_\(event.rawValue)", key: key, platform: platform, version: version, id: id)
    }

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
        send: @escaping @Sendable (URLRequest) async -> Bool = PostHog.post
    ) {
        guard let config = PostHog.config(bundle) else { return }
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
                let request = PostHog.request(
                    body(event, key: config.key, platform: PostHog.platform, version: config.version))
                guard await send(request) else { continue }
                switch event {
                case .install: defaults.set(true, forKey: installSentKey)
                case .active: defaults.set(today, forKey: lastActiveKey)
                }
            }
        }
    }
}
