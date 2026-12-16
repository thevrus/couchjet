import Foundation
import Testing
@testable import Couchjet

struct LastCrashTests {
    private let device = DiagnosticsDevice(
        app: "1.0 (7) on Mac", system: "Version 26.1", hardware: "Mac16,1", controllers: [], settings: [])

    @Test func noFilesMeansNoSection() {
        #expect(LastCrash.text(panic: nil, system: nil) == nil)
        #expect(LastCrash.text(panic: nil, system: "") == nil)
        #expect(!DiagnosticsReport.text(DiagnosticsLog(), device: device).contains("Last crash"))
    }

    @Test func panicFileReadsAsTwoLines() {
        let text = LastCrash.panicText(PanicRecord(at: 0, thread: "engine", location: "rp-core/src/engine.rs:42", message: "bad = frame"))
        #expect(text == "Engine panicked, unknown time, thread engine at rp-core/src/engine.rs:42\n  bad = frame")
    }

    @Test func framesFollowTheCrashedThread() throws {
        let json = """
            {"callStackTree": {"callStackPerThread": true, "callStacks": [
              {"threadAttributed": false, "callStackRootFrames": [{"binaryName": "Other", "offsetIntoBinaryTextSegment": 1}]},
              {"threadAttributed": true, "callStackRootFrames": [
                {"binaryName": "libsystem_kernel.dylib", "binaryUUID": "AAAA-1", "offsetIntoBinaryTextSegment": 255,
                 "subFrames": [{"binaryName": "Couchjet", "binaryUUID": "BBBB-2", "offsetIntoBinaryTextSegment": 4096,
                   "subFrames": [{"binaryName": "Couchjet", "binaryUUID": "BBBB-2", "offsetIntoBinaryTextSegment": 16}]}]}]}
            ]}}
            """
        #expect(LastCrash.frames(Data(json.utf8)) == [
            "libsystem_kernel.dylib +0xff", "Couchjet +0x1000", "Couchjet +0x10",
            "libsystem_kernel.dylib AAAA-1", "Couchjet BBBB-2",
        ])
        #expect(LastCrash.frames(Data("[]".utf8)) == ["(unreadable)"])
    }

    @Test func reportRedactsTheCrash() {
        let crash = LastCrash.text(panic: PanicRecord(at: 0, thread: "net", location: "a.rs:1", message: "no route to 192.168.1.20 key 00112233445566778899aabbccddeeff"), system: nil)
        let text = DiagnosticsReport.text(DiagnosticsLog(), device: device, crash: crash)
        #expect(text.contains("Last crash\nEngine panicked"))
        #expect(text.contains("no route to <address> key <key>"))
        #expect(!text.contains("192.168"))
    }

    @Test func reportCutsHomeFoldersContainersAndSavedConsoles() {
        let crash = LastCrash.text(
            panic: PanicRecord(at: 0, thread: "net", location: "a.rs:1", message: "open /Users/jane.doe/Library/x and /home/jd/y failed for Den PS5"),
            system: "System crash report\n  Exception: E: /private/var/mobile/Containers/Data/Application/0A1B2C3D-4E5F-6071-8293-A4B5C6D7E8F9/tmp\n    Couchjet 0A1B2C3D-4E5F-6071-8293-A4B5C6D7E8F9")
        let text = DiagnosticsReport.text(DiagnosticsLog(), device: device, crash: crash, known: ["Den PS5"])
        #expect(text.contains("open /Users/<user>/Library/x and /home/<user>/y failed for <console>"))
        #expect(text.contains("Application/<id>/tmp"))
        // A binary's UUID is what symbolicating needs: it stays.
        #expect(text.contains("Couchjet 0A1B2C3D-4E5F-6071-8293-A4B5C6D7E8F9"))
        #expect(!text.contains("jane"))
    }
}
