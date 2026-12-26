import Foundation
import Testing
@testable import Couchjet

@MainActor
struct WidgetLinkTests {
    @Test func linkNameIsTrimmedAndBounded() throws {
        func name(_ link: String) -> String? { Library.linkedName(URL(string: link)!) }
        #expect(name("couchjet://play") == "")
        #expect(name("couchjet://play?name=%20Living%20Room%20") == "Living Room")
        #expect(name("couchjet://play?name=\(String(repeating: "a", count: 64))")?.count == 64)
        #expect(name("couchjet://play?name=\(String(repeating: "a", count: 65))") == nil)
        #expect(name("couchjet://play?name=a%0Ab") == nil)
    }

    @Test func linksNeverEndAGame() {
        func action(_ link: String) -> StreamAction? { Library.linkedAction(URL(string: link)!) }
        #expect(action("couchjet://PIP") == .pictureInPicture)
        #expect(action("couchjet://mic") == .microphone)
        #expect(action("couchjet://sound") == .sound)
        // Any web page can open a link: stopping and turning off are Shortcuts only.
        #expect(action("couchjet://stop") == nil)
        #expect(action("couchjet://turn-off") == nil)
        #expect(action("couchjet://play") == nil)
        #expect(action("https://mic") == nil)
    }

    @Test func actionsNeedAGame() {
        let library = Library(engine: MockEngine(), memory: nil)
        #expect(StreamAction.allCases.allSatisfy { library.perform($0) == .nothingPlaying })
        #expect(library.setMicMuted(true) == .nothingPlaying)
    }

    /// Records what the Game menu's closures were asked to do.
    private final class Calls { var done: [String] = [] }

    private func controls(
        _ calls: Calls, live: Bool = true, canTurnOff: Bool = true, micMuted: Bool? = false,
        soundMuted: Bool = false, canPiP: Bool = true, inPiP: Bool = false
    ) -> StreamControls {
        StreamControls(
            console: "CONSOLE-1", isLive: live, isPlaying: live, show: {},
            canEnd: true, canTurnOff: canTurnOff, consoleName: "PS5", micMuted: micMuted,
            end: { calls.done.append("end") }, endAndRest: { calls.done.append("rest") },
            toggleMic: { calls.done.append("mic") }, toggleSound: { calls.done.append("sound") },
            soundMuted: soundMuted, canQuickMenu: true, toggleQuickMenu: {}, toggleBar: {},
            canPictureInPicture: canPiP, inPictureInPicture: inPiP,
            togglePictureInPicture: { calls.done.append("pip") }, isWindow: { _ in false })
    }

    @Test func actionsDoWhatTheGameMenuDoes() {
        let library = Library(engine: MockEngine(), memory: nil)
        let calls = Calls()
        library.streamControlsByWindow[UUID()] = controls(calls)
        #expect(library.perform(.stop) == .done)
        #expect(library.perform(.turnOff) == .done)
        #expect(library.perform(.microphone) == .done)
        #expect(library.perform(.sound) == .done)
        #expect(library.perform(.pictureInPicture) == .done)
        #expect(calls.done == ["end", "rest", "mic", "sound", "pip"])
    }

    @Test func actionsTheGameCantDoYetAreRefused() {
        let library = Library(engine: MockEngine(), memory: nil)
        let calls = Calls()
        library.streamControlsByWindow[UUID()] = controls(calls, canTurnOff: false, micMuted: nil, canPiP: false)
        #expect(library.perform(.turnOff) == .notNow)
        #expect(library.perform(.microphone) == .noMicrophone)
        #expect(library.perform(.pictureInPicture) == .notNow)
        #expect(calls.done.isEmpty)
    }

    @Test func leavesPictureInPicture() {
        let library = Library(engine: MockEngine(), memory: nil)
        let calls = Calls()
        library.streamControlsByWindow[UUID()] = controls(calls, canPiP: false, inPiP: true)
        #expect(library.perform(.pictureInPicture) == .done)
        #expect(calls.done == ["pip"])
    }

    @Test func actsOnTheLiveGameNotAnEndedWindow() {
        let library = Library(engine: MockEngine(), memory: nil)
        let ended = Calls(), live = Calls()
        let endedWindow = UUID()
        library.streamControlsByWindow[endedWindow] = controls(ended, live: false)
        library.streamControlsByWindow[UUID()] = controls(live)
        library.activeStream = endedWindow
        #expect(library.perform(.sound) == .done)
        #expect(ended.done.isEmpty && live.done == ["sound"])
    }

    @Test func muteSetsRatherThanToggles() {
        let library = Library(engine: MockEngine(), memory: nil)
        let calls = Calls()
        library.streamControlsByWindow[UUID()] = controls(calls, micMuted: true, soundMuted: false)
        #expect(library.setMicMuted(true) == .done)  // already muted: stays muted
        #expect(library.setMicMuted(false) == .done)
        #expect(library.setSoundMuted(false) == .done)  // already on
        #expect(library.setSoundMuted(true) == .done)
        #expect(calls.done == ["mic", "sound"])
    }

    @Test func aFailedLinkSaysWhyAndPlayLinksStillPlay() async {
        let library = Library(engine: MockEngine(), memory: nil)
        await library.open(link: URL(string: "couchjet://mic")!)
        #expect(library.notice == "Nothing is playing.")
        // `play` still goes to the widget's play path, which turns down a name no console can have.
        await library.open(link: URL(string: "couchjet://play?name=a%0Ab")!)
        #expect(library.notice == "Couldn’t find that PlayStation.")
    }

    private func console(_ id: String, _ name: String, address: String = "192.168.1.2") -> Console {
        Console(id: id, name: name, model: .ps5, address: address, firmware: "1",
                state: .ready, runningApp: nil, isPaired: true, link: nil, internet: nil)
    }

    @Test func lastPlayedFollowsAConsoleToItsNewID() {
        let manual = console("manual-1", "PS5", address: "192.168.1.9")
        let found = console("CONSOLE-1", "PS5", address: "192.168.1.9")
        #expect(Library.remapped("manual-1", before: [manual], after: [found]) == "CONSOLE-1")
        let away = console(Console.internetOnlyID("p1"), "Ann’s PS5")
        let home = console("CONSOLE-2", "ann's ps5", address: "192.168.1.5")
        #expect(Library.remapped(away.id, before: [away], after: [home]) == "CONSOLE-2")
    }

    @Test func lastPlayedIsNeverClearedByARemap() {
        let away = console(Console.internetOnlyID("p1"), "Ann’s PS5")
        let other = console("CONSOLE-3", "Den")
        // Not in the new list yet (the account's consoles come later): kept as it was.
        #expect(Library.remapped(away.id, before: [away], after: [other]) == away.id)
        // Not in the old list at all: kept too.
        #expect(Library.remapped("never-seen", before: [other], after: []) == "never-seen")
    }
}
