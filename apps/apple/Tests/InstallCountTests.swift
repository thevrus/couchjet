import Foundation
import Testing
@testable import Couchjet

struct InstallCountTests {
    private let today = "2026-11-29"

    @Test func firstLaunchOwesInstallThenActive() {
        let state = InstallCount.State(installSent: false, lastActiveDay: nil)
        #expect(InstallCount.events(for: state, today: today) == [.install, .active])
    }

    @Test func oneActivePerUTCDay() {
        let same = InstallCount.State(installSent: true, lastActiveDay: today)
        #expect(InstallCount.events(for: same, today: today).isEmpty)
        let older = InstallCount.State(installSent: true, lastActiveDay: "2026-11-28")
        #expect(InstallCount.events(for: older, today: today) == [.active])
    }

    @Test func aRefusedInstallIsOwedAgain() {
        let state = InstallCount.State(installSent: false, lastActiveDay: today)
        #expect(InstallCount.events(for: state, today: today) == [.install])
    }

    @Test func anOldOptOutIsKept() throws {
        let defaults = try #require(UserDefaults(suiteName: "optOut-\(UUID().uuidString)"))
        #expect(!InstallCount.optedOut(defaults))
        defaults.set(true, forKey: InstallCount.optedOutKey)
        #expect(!InstallCount.optedOut(defaults))
        defaults.set(false, forKey: InstallCount.optedOutKey)
        #expect(InstallCount.optedOut(defaults))
    }

    @Test func dayIsUTC() {
        #expect(InstallCount.day(Date(timeIntervalSince1970: 0)) == "1970-01-01")
        #expect(InstallCount.day(Date(timeIntervalSince1970: 86_399)) == "1970-01-01")
        #expect(InstallCount.day(Date(timeIntervalSince1970: 86_400)) == "1970-01-02")
    }

    @Test func onlyPostHogProjectKeysCount() {
        #expect(InstallCount.projectKey(nil) == nil)
        #expect(InstallCount.projectKey("") == nil)
        #expect(InstallCount.projectKey("  ") == nil)
        #expect(InstallCount.projectKey("phc_") == nil)
        #expect(InstallCount.projectKey("sk_abc") == nil)
        #expect(InstallCount.projectKey("phc_a\"b") == nil)
        #expect(InstallCount.projectKey(" phc_Ab12 ") == "phc_Ab12")
    }

    @Test func bodyCarriesOnlyEventPlatformAndVersion() throws {
        let id = UUID(uuidString: "00000000-0000-0000-0000-000000000001")!
        let data = InstallCount.body(.active, key: "phc_k", platform: "macos", version: "0.1.0", id: id)
        #expect(String(decoding: data, as: UTF8.self) ==
            #"{"api_key":"phc_k","distinct_id":"00000000-0000-0000-0000-000000000001","event":"app_active","properties":{"$geoip_disable":true,"$process_person_profile":false,"platform":"macos","version":"0.1.0"}}"#)
    }

    @Test func everyEventGetsAFreshID() {
        let a = InstallCount.body(.active, key: "phc_k", platform: "macos", version: "0.1.0")
        let b = InstallCount.body(.active, key: "phc_k", platform: "macos", version: "0.1.0")
        #expect(a != b)
    }
}
