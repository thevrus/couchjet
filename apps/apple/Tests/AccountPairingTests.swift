import Testing
@testable import Couchjet

struct AccountPairingTests {
    private func console(
        _ model: ConsoleModel = .ps5, paired: Bool = false, internet: InternetConsole? = nil
    ) -> Console {
        Console(id: "c", name: "Den", model: model, address: "192.168.1.2", firmware: "1",
                state: .ready, runningApp: nil, isPaired: paired, link: nil, internet: internet)
    }

    private let linked = InternetConsole(id: "duid", name: "Den", remotePlay: true)

    /// Offered only for a PS5 the account lists (which needs the sign-in kept) with Remote Play
    /// on, and never for one set up already: account setup never replaces keys.
    @Test func offeredOnlyForALinkedPS5ThatIsNotSetUp() {
        #expect(console(internet: linked).canPairThroughAccount)
        #expect(!console().canPairThroughAccount)
        #expect(!console(paired: true, internet: linked).canPairThroughAccount)
        #expect(!console(.ps4, internet: linked).canPairThroughAccount)
        #expect(!console(internet: InternetConsole(id: "duid", name: "Den", remotePlay: false)).canPairThroughAccount)
    }

    /// Every failure is plain words, with no semicolon or em dash, and none names an id.
    @Test func everyFailureReadsPlainly() {
        let all: [PsnPairingError] = [
            .AlreadyPaired, .AlreadyRunning, .NotLinked, .RemotePlayOff, .SignInNeeded, .PsnUnavailable(detail: "session: HTTP 503"),
            .Unreachable, .NoPath, .NotSaved, .Other(detail: "udp clone: refused"),
        ]
        for error in all {
            let text = AccountPairingProblem(error).localizedDescription
            #expect(!text.isEmpty)
            #expect(!text.contains(";") && !text.contains("\u{2014}"))
            #expect(!text.contains("HTTP") && !text.contains("udp"))
        }
        #expect(AccountPairingProblem(.NoPath) == .unreachable)
        #expect(AccountPairingProblem(.AlreadyPaired).localizedDescription.contains("Nothing was changed"))
    }
}
