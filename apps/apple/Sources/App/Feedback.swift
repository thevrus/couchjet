import Foundation

/// Settings › Send Feedback: the person's words, and the diagnostics report if they ask, sent as one
/// anonymous `PostHog` event answering the "Couchjet app feedback" API survey.
enum Feedback {
    /// The survey and its two open questions, as created in PostHog. The ids tie each answer to its
    /// question there, so they never change.
    static let surveyID = "01a2526f-ec37-0000-1b76-7951e8baa45e"
    static let messageQuestion = (id: "88b94c3c-b922-44b6-b3be-c8ca5a55f78d", question: "Feedback")
    static let reportQuestion = (id: "1b9a94ae-a982-4c53-8dc3-41af7ce5a7a2", question: "Diagnostics report")

    /// Longest message and report sent, so neither can push the event over PostHog's size limit.
    /// A long message loses its end, a long report its start (the newest lines are last).
    static let maxMessage = 10_000
    static let maxReport = 200_000

    /// The exact request body: one completed `survey sent` event.
    static func body(
        message: String, report: String?, key: String, platform: String, version: String,
        id: UUID = UUID(), submission: UUID = UUID()
    ) -> Data {
        var properties: [String: Any] = [
            "$survey_id": surveyID,
            "$survey_submission_id": submission.uuidString,
            "$survey_completed": true,
            "$survey_questions": [messageQuestion, reportQuestion].map { ["id": $0.id, "question": $0.question] },
            "$survey_response_\(messageQuestion.id)": String(message.prefix(maxMessage)),
        ]
        if let report { properties["$survey_response_\(reportQuestion.id)"] = String(report.suffix(maxReport)) }
        return PostHog.body("survey sent", properties: properties, key: key, platform: platform, version: version, id: id)
    }

    static func request(message: String, report: String?, config: PostHog.Config) -> URLRequest {
        PostHog.request(body(message: message, report: report, key: config.key,
                             platform: PostHog.platform, version: config.version))
    }
}
