import Foundation
import Testing
@testable import Couchjet

struct FeedbackTests {
    private func properties(_ data: Data) throws -> [String: Any] {
        let json = try #require(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        #expect(json["event"] as? String == "survey sent")
        return try #require(json["properties"] as? [String: Any])
    }

    @Test func aResponseAnswersTheSurveyAnonymously() throws {
        let data = Feedback.body(message: "Stutters on 5 GHz", report: nil, key: "phc_x", platform: "macos", version: "1.0")
        let p = try properties(data)
        #expect(p["$survey_id"] as? String == Feedback.surveyID)
        #expect(p["$survey_completed"] as? Bool == true)
        #expect(p["$survey_submission_id"] is String)
        #expect(p["$survey_response_\(Feedback.messageQuestion.id)"] as? String == "Stutters on 5 GHz")
        #expect(p["$survey_response_\(Feedback.reportQuestion.id)"] == nil)
        #expect(p["$process_person_profile"] as? Bool == false)
        #expect(p["$geoip_disable"] as? Bool == true)
    }

    @Test func theReportGoesOnlyWhenAsked() throws {
        let data = Feedback.body(message: "hi", report: "REPORT", key: "phc_x", platform: "ios", version: "1.0")
        #expect(try properties(data)["$survey_response_\(Feedback.reportQuestion.id)"] as? String == "REPORT")
    }

    @Test func aLongMessageIsCut() throws {
        let long = String(repeating: "a", count: Feedback.maxMessage + 50)
        let data = Feedback.body(message: long, report: nil, key: "phc_x", platform: "macos", version: "1.0")
        let sent = try #require(try properties(data)["$survey_response_\(Feedback.messageQuestion.id)"] as? String)
        #expect(sent.count == Feedback.maxMessage)
    }

    @Test func aLongReportKeepsItsEnd() throws {
        let report = "OLD" + String(repeating: "a", count: Feedback.maxReport) + "NEW"
        let data = Feedback.body(message: "hi", report: report, key: "phc_x", platform: "macos", version: "1.0")
        let sent = try #require(try properties(data)["$survey_response_\(Feedback.reportQuestion.id)"] as? String)
        #expect(sent.count == Feedback.maxReport)
        #expect(sent.hasSuffix("NEW") && !sent.hasPrefix("OLD"))
    }
}
