import Foundation
import GameController
import Testing
@testable import Couchjet

struct ButtonMapTests {
    private func bits(_ map: ButtonMap, _ pressed: PadButton...) -> UInt32 {
        map.buttons(for: pressed.map(InputSource.pad))
    }

    /// The layout before remapping existed, every physical button: a regression here changes
    /// every player's buttons.
    @Test func standardKeepsTheUsualLayout() {
        let usual: [PadButton: UInt32] = [
            .a: Controllers.crossBit, .b: Controllers.circleBit,
            .x: Controllers.squareBit, .y: Controllers.triangleBit,
            .up: Controllers.upBit, .down: Controllers.downBit,
            .left: Controllers.leftBit, .right: Controllers.rightBit,
            .l1: Controllers.l1Bit, .r1: Controllers.r1Bit,
            .l3: Controllers.l3Bit, .r3: Controllers.r3Bit,
            .menu: Controllers.optionsBit, .options: Controllers.createBit,
            .touchpad: Controllers.touchpadBit,
            // Xbox Share and the first Elite paddle stand in for the touchpad; the other paddles are free.
            .share: Controllers.touchpadBit, .paddle1: Controllers.touchpadBit,
            .paddle2: 0, .paddle3: 0, .paddle4: 0,
        ]
        #expect(Set(usual.keys) == Set(PadButton.allCases))
        for (button, bit) in usual {
            #expect(bits(.standard, button) == bit, "\(button)")
        }
        #expect(bits(.standard, .up, .l3) == Controllers.upBit | Controllers.l3Bit)
    }

    /// Couchjet's own menus read the usual layout whatever the map says, so Cross and Circle
    /// always work in Settings. Menu can be left out for the hold-for-PS pads.
    @Test func menusIgnoreTheRemap() {
        var map = ButtonMap.standard
        map[.pad(.a)] = .circle
        map[.pad(.b)] = .off
        let pressed = PadButton.a.bit | PadButton.b.bit
        #expect(Controllers.consoleButtons(pressed, map: map, inGame: false)
                == Controllers.crossBit | Controllers.circleBit)
        #expect(Controllers.consoleButtons(pressed, map: map, inGame: true) == Controllers.circleBit)
        let menu = PadButton.menu.bit | PadButton.x.bit
        #expect(Controllers.consoleButtons(menu, map: map, inGame: true, menuApart: true) == Controllers.squareBit)
    }

    /// Entries from a newer version, or damaged ones, are dropped one by one, not the whole map.
    @Test func unknownSavedEntriesAreSkipped() throws {
        let saved = Data(#"{"pad.paddle3":"r3","pad.a":"bogus","key.f13":"up","mouse.side":"cross","pad.b":3}"#.utf8)
        let map = try JSONDecoder().decode(ButtonMap.self, from: saved)
        var expected = ButtonMap.standard
        expected[.pad(.paddle3)] = .r3
        #expect(map == expected)
    }

    @Test func remapChangesOnlyThatButton() {
        var map = ButtonMap.standard
        map[.pad(.a)] = .circle
        map[.pad(.paddle2)] = .cross
        #expect(bits(map, .a) == Controllers.circleBit)
        #expect(bits(map, .paddle2) == Controllers.crossBit)
        #expect(bits(map, .b) == Controllers.circleBit)
        #expect(bits(map, .x, .y) == Controllers.squareBit | Controllers.triangleBit)
        map[.pad(.l1)] = .off
        #expect(bits(map, .l1) == 0)
    }

    /// Choosing a button's own default again counts as no change, so Reset shows as done.
    @Test func settingTheDefaultBackIsStandard() {
        var map = ButtonMap.standard
        map[.pad(.x)] = .triangle
        #expect(!map.isStandard)
        map[.pad(.x)] = .square
        #expect(map.isStandard)
        #expect(map == .standard)
    }

    @Test func savedPerKindAcrossLaunches() throws {
        let suite = "ButtonMapTests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }

        var xbox = ButtonMap.standard
        xbox[.pad(.paddle3)] = .r3
        xbox.save(for: .xbox, in: defaults)
        #expect(ButtonMap.saved(for: .xbox, in: defaults) == xbox)
        // The saved form other versions read: only the change, by name.
        let raw = try #require(defaults.data(forKey: SettingKey.buttonMap(.xbox)))
        #expect(try JSONDecoder().decode([String: String].self, from: raw) == ["pad.paddle3": "r3"])
        #expect(ButtonMap.saved(for: .dualSense, in: defaults) == .standard)

        ButtonMap.standard.save(for: .xbox, in: defaults)
        #expect(ButtonMap.saved(for: .xbox, in: defaults) == .standard)
    }

    @Test func unreadableSaveFallsBackToStandard() throws {
        let suite = "ButtonMapTests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(Data("not a map".utf8), forKey: SettingKey.buttonMap(.other))
        #expect(ButtonMap.saved(for: .other, in: defaults) == .standard)
    }
}

struct KeyboardMouseTests {
    private let zero = EngineController(
        buttons: 0, leftX: 0, leftY: 0, rightX: 0, rightY: 0, l2: 0, r2: 0, gyro: [], accel: [], touches: [])

    private func held(
        _ keys: Set<KeyboardKey> = [], mouse: Set<MouseButton> = [], command: Bool = false,
        map: ButtonMap = .standard
    ) -> PadState {
        Controllers.keyboardMouseState(keys: keys, mouse: mouse, command: command, look: MouseLook(), map: map)
    }

    /// The out-of-the-box layout a player reads in Settings: a change here changes every player's keys.
    @Test func standardLayout() {
        func buttons(_ bit: UInt32) -> PadState { PadState(buttons: bit) }
        let expected: [(Set<KeyboardKey>, Set<MouseButton>, PadState)] = [
            ([.w], [], PadState(left: Stick(x: 0, y: 1))),
            ([.s], [], PadState(left: Stick(x: 0, y: -1))),
            ([.a], [], PadState(left: Stick(x: -1, y: 0))),
            ([.d], [], PadState(left: Stick(x: 1, y: 0))),
            ([.space], [], buttons(Controllers.crossBit)),
            ([.e], [], buttons(Controllers.squareBit)),
            ([.q], [], buttons(Controllers.triangleBit)),
            ([.r], [], buttons(Controllers.circleBit)),
            ([.control], [], buttons(Controllers.circleBit)),
            ([.shift], [], buttons(Controllers.l3Bit)),
            ([.tab], [], buttons(Controllers.touchpadBit)),
            ([.escape], [], buttons(Controllers.optionsBit)),
            ([.up], [], buttons(Controllers.upBit)),
            ([.down], [], buttons(Controllers.downBit)),
            ([.left], [], buttons(Controllers.leftBit)),
            ([.right], [], buttons(Controllers.rightBit)),
            ([.one], [], buttons(Controllers.l1Bit)),
            ([.two], [], buttons(Controllers.r1Bit)),
            ([], [.left], PadState(r2: 1)),
            ([], [.right], PadState(l2: 1)),
            ([], [.middle], buttons(Controllers.r3Bit)),
        ]
        for (keys, mouse, state) in expected {
            #expect(held(keys, mouse: mouse) == state, "\(keys) \(mouse)")
        }
        for key in KeyboardKey.spare {
            #expect(held([key]) == PadState(), "\(key) is free by default")
        }
    }

    /// A diagonal is a full push, not further; opposite keys cancel.
    @Test func directionKeysMakeOneStick() {
        let diagonal = held([.w, .d]).left
        #expect(abs(diagonal.magnitude - 1) < 0.0001)
        #expect(abs(diagonal.x - diagonal.y) < 0.0001)
        #expect(held([.w, .s]).left == Stick())
        #expect(held([.w, .s, .a]).left == Stick(x: -1, y: 0))
    }

    /// ⌘W, ⌘Q and the rest belong to Couchjet: while Command is down no key reaches the game.
    /// The mouse still does, so firing isn't cut off by a stray Command.
    @Test func commandHoldsTheKeysBack() {
        #expect(held([.w, .space], mouse: [.left], command: true) == PadState(r2: 1))
    }

    /// The release pair is Option and Command, neither of them a game key, so holding it sends
    /// nothing to the console on its way to giving the pointer back (Control used to send Circle).
    @Test func releaseKeysSendNothing() {
        #expect(!KeyboardKey.allCases.contains { $0.codes.contains(.leftAlt) || $0.codes.contains(.leftGUI) })
        #expect(held([.w, .space], command: true) == PadState())
    }

    @Test func keysThatGiveThePointerBack() {
        func letsGo(_ key: GCKeyCode, pressed: Bool = true, option: Bool = false, command: Bool = false,
                    shift: Bool = false) -> Bool {
            PointerHold.letsGo(key, pressed: pressed, option: option, command: command, shift: shift)
        }
        #expect(letsGo(.leftGUI, option: true, command: true))
        #expect(letsGo(.leftAlt, pressed: false, option: true, command: true))
        #expect(letsGo(.spacebar, command: true))                 // Spotlight
        #expect(letsGo(.four, command: true, shift: true))        // screenshot
        #expect(!letsGo(.keyW, command: true))                    // ⌘W closes the window itself
        #expect(!letsGo(.four, command: true))
        #expect(!letsGo(.spacebar))
        #expect(!letsGo(.leftControl, option: true))              // the old pair
        #expect(!letsGo(.leftAlt, option: true))
    }

    @Test func keysAndPadButtonsCanBeTriggersStickOrPS() {
        var keys = ButtonMap.standard
        keys[.key(.f)] = .l2
        keys[.mouse(.left)] = .cross
        keys[.key(.w)] = .ps
        #expect(held([.f, .w], mouse: [.left], map: keys)
                == PadState(buttons: Controllers.crossBit | Controllers.psBit, l2: 1))

        var pad = ButtonMap.standard
        pad[.pad(.paddle2)] = .r2
        pad[.pad(.paddle3)] = .stickLeft
        let state = Controllers.consoleState(
            PadButton.paddle2.bit | PadButton.paddle3.bit | PadButton.a.bit, map: pad, inGame: true)
        #expect(state == PadState(buttons: Controllers.crossBit, r2: 1, left: Stick(x: -1, y: 0)))
        // Menus keep the usual layout: a paddle remapped to a trigger pulls nothing there.
        #expect(Controllers.consoleState(PadButton.paddle2.bit, map: pad, inGame: false) == PadState())
    }

    @Test func keyboardMapIsSavedByKeyName() throws {
        let suite = "KeyboardMouseTests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        var map = ButtonMap.standard
        map[.key(.space)] = .r2
        map[.mouse(.right)] = .stickUp
        map.save(for: .keyboardMouse, in: defaults)
        let raw = try #require(defaults.data(forKey: SettingKey.buttonMap(.keyboardMouse)))
        #expect(try JSONDecoder().decode([String: String].self, from: raw)
                == ["key.space": "r2", "mouse.right": "stickUp"])
        #expect(ButtonMap.saved(for: .keyboardMouse, in: defaults) == map)
        #expect(ButtonMap.saved(for: .dualSense, in: defaults) == .standard)
    }

    /// A map saved while the DualShock 4 counted as "other" carries over.
    @Test func dualShockFallsBackToTheOldOtherMap() throws {
        let defaults = try #require(UserDefaults(suiteName: "dualShockOld-\(UUID().uuidString)"))
        var map = ButtonMap.standard
        map[.pad(.a)] = .circle
        map.save(for: .other, in: defaults)
        #expect(ButtonMap.saved(for: .dualShock, in: defaults) == map)
        #expect(ButtonMap.saved(for: .dualSense, in: defaults) == .standard)
    }

    // MARK: When the pointer is held

    private typealias Situation = PointerHold.Situation
    private let game = Situation(enabled: true, playing: true, small: false, menuOpen: false, focused: true)

    private func after(_ events: PointerHold.Event...) -> Bool {
        var hold = PointerHold()
        for event in events { hold.handle(event) }
        return hold.held
    }

    private func with(_ change: (inout Situation) -> Void) -> PointerHold.Event {
        var s = game
        change(&s)
        return .changed(s)
    }

    @Test func gameComingUpTakesThePointerAndReleaseKeysGiveItBack() {
        #expect(after(.changed(game)))
        #expect(!after(.changed(game), .letGo))
        #expect(after(.changed(game), .letGo, .click))
    }

    /// Another app or window in front, Picture in Picture, the quick menu, the game ending or
    /// the setting off: each lets go, and a click can't take it while that lasts.
    @Test func anythingOverTheGameLetsGo() {
        let blockers: [PointerHold.Event] = [
            with { $0.focused = false }, with { $0.small = true }, with { $0.menuOpen = true },
            with { $0.playing = false }, with { $0.enabled = false },
        ]
        for blocker in blockers {
            #expect(!after(.changed(game), blocker), "\(blocker)")
            #expect(!after(.changed(game), blocker, .click), "\(blocker)")
        }
    }

    /// Coming back from another app needs a click (the player may be reaching for the bar);
    /// coming back from the quick menu or Picture in Picture into the focused game doesn't.
    @Test func whatTakesThePointerAgain() {
        let unfocused = with { $0.focused = false }
        #expect(!after(.changed(game), unfocused, .changed(game)))
        #expect(after(.changed(game), unfocused, .changed(game), .click))
        #expect(after(.changed(game), with { $0.menuOpen = true }, .changed(game)))
        #expect(after(.changed(game), with { $0.small = true }, .changed(game)))
        // A game that comes up behind another window waits for a click too.
        #expect(!after(unfocused, .changed(game)))
    }

    /// With a pad connected, a pad player's mouse and bar work as before: only a click on the
    /// game takes the pointer.
    @Test func padPlayersClickToUseTheKeyboard() {
        let padConnected = with { $0.takesUnasked = false }
        #expect(!after(padConnected))
        #expect(after(padConnected, .click))
        #expect(!after(padConnected, with { $0.takesUnasked = false; $0.menuOpen = true }, padConnected))
    }

    @Test func clickBeforeTheGameIsUpDoesNothing() {
        #expect(!after(.click))
        #expect(!after(with { $0.playing = false }, .click))
    }

    // MARK: Two sources at once

    /// Buttons from both, each trigger at the further pull.
    @Test func mergeKeepsBothSourcesButtonsAndTriggers() {
        var pad = zero
        pad.buttons = Controllers.crossBit
        pad.l2 = 200
        pad.r2 = 10
        let merged = PadState(buttons: Controllers.squareBit, l2: 0.5, r2: 1).merged(into: pad)
        #expect(merged.buttons == Controllers.crossBit | Controllers.squareBit)
        #expect(merged.l2 == 200)
        #expect(merged.r2 == 255)
    }

    /// Each stick goes to the source pushing it further, so a source at rest never takes it away.
    @Test func mergeGivesEachStickToTheFurtherPush() {
        var pad = zero
        pad.leftX = 8000   // a pad stick barely pushed
        pad.rightY = -32767
        let keys = PadState(left: Stick(x: 0, y: 1), right: Stick(x: 0.3, y: 0))
        let merged = keys.merged(into: pad)
        #expect(merged.leftX == 0 && merged.leftY == 32767)
        #expect(merged.rightX == 0 && merged.rightY == -32767)
        // Keyboard and mouse at rest leave the pad alone.
        #expect(PadState().merged(into: pad) == pad)
    }

    // MARK: Mouse as the right stick

    /// Runs `look` at 125 Hz for `ms`, the mouse moving `perTick` counts each tick.
    private func run(_ look: inout MouseLook, ms: Int, perTick: (Float, Float), speed: Float = 1) {
        for _ in 0..<(ms / 8) { look.step(dx: perTick.0, dy: perTick.1, dt: 0.008, speed: speed) }
    }

    @Test func stoppedMouseCentresTheStick() {
        var look = MouseLook()
        run(&look, ms: 200, perTick: (40, 0))   // 5,000 counts a second, hard right
        #expect(look.stick.x > 0.9)
        run(&look, ms: 160, perTick: (0, 0))
        #expect(look.stick == Stick())
    }

    /// Faster moves push further, never past the edge; a slow move still clears a game's dead
    /// zone; the direction is the mouse's.
    @Test func stickFollowsMouseSpeed() {
        var reached: [Float] = []
        for perTick: Float in [0.2, 1, 4, 16, 64, 400] {
            var look = MouseLook()
            run(&look, ms: 200, perTick: (0, -perTick))
            #expect(look.stick.x == 0 && look.stick.y < 0)
            reached.append(look.stick.magnitude)
        }
        #expect(reached == reached.sorted())
        #expect(reached[0] >= MouseLook.start)
        #expect(reached[reached.count - 1] <= 1)
    }

    @Test func speedSettingScalesTheStick() {
        var slow = MouseLook(), fast = MouseLook()
        run(&slow, ms: 200, perTick: (3, 3), speed: 0.5)
        run(&fast, ms: 200, perTick: (3, 3), speed: 2)
        #expect(fast.stick.magnitude > slow.stick.magnitude)
    }

    /// A 125 Hz mouse read at the same rate leaves empty ticks; the stick must not flicker back
    /// to centre on each one.
    @Test func gapsBetweenMouseReportsDontCentreTheStick() {
        var look = MouseLook()
        for i in 0..<25 { look.step(dx: i.isMultiple(of: 2) ? 20 : 0, dy: 0, dt: 0.008, speed: 1) }
        let after = look.stick.magnitude
        look.step(dx: 0, dy: 0, dt: 0.008, speed: 1)
        #expect(look.stick.magnitude > after * 0.5)
    }
}

struct DualShockTests {
    /// A DualShock 4 has its own kind, with the PlayStation names and Share where the
    /// DualSense has Create.
    @Test func dualShockHasPlayStationNames() {
        let kind = ControllerKind.dualShock
        #expect(kind.title == "DualShock 4")
        #expect(kind.buttons == ControllerKind.dualSense.buttons)
        #expect(kind.buttons.contains(.touchpad))
        let names: [PadButton: String] = [
            .a: "Cross", .b: "Circle", .x: "Square", .y: "Triangle",
            .menu: "Options", .options: "Share", .l1: "L1", .r1: "R1",
            .l3: "L3 (press left stick)", .r3: "R3 (press right stick)", .touchpad: "Touchpad press",
        ]
        for (button, name) in names {
            #expect(kind.name(of: button) == name, "\(button)")
        }
        #expect(ControllerKind.dualSense.name(of: .options) == "Create")
        #expect(ControllerKind.onThisDevice.contains(.dualShock))
    }

    /// The DualShock 4's remaps are stored apart from the DualSense's.
    @Test func dualShockKeepsItsOwnMap() throws {
        let defaults = try #require(UserDefaults(suiteName: "dualShockMap-\(UUID().uuidString)"))
        var map = ButtonMap.standard
        map[.pad(.a)] = .circle
        map.save(for: .dualShock, in: defaults)
        #expect(ButtonMap.saved(for: .dualShock, in: defaults) == map)
        #expect(ButtonMap.saved(for: .dualSense, in: defaults) == .standard)
    }

    /// GameController's -1...1 (+y up, 0,0 for no finger) becomes 0...1 from the top-left,
    /// the same for every PlayStation pad.
    @Test func touchpadFingersScaleToTheUnitSquare() throws {
        #expect(Controllers.touch(slot: 0, x: 0, y: 0) == nil)
        let topLeft = try #require(Controllers.touch(slot: 0, x: -1, y: 1))
        #expect((topLeft.x, topLeft.y) == (0, 0))
        let bottomRight = try #require(Controllers.touch(slot: 1, x: 1, y: -1))
        #expect((bottomRight.slot, bottomRight.x, bottomRight.y) == (1, 1, 1))
        let edge = try #require(Controllers.touch(slot: 0, x: 0.5, y: 0))
        #expect((edge.x, edge.y) == (0.75, 0.5))
    }
}

struct NintendoLayoutTests {
    @Test func swapOnReadsOnAndSendsTheSwappedButtons() {
        let map = ButtonMap.standard.nintendoSwapped(true)
        #expect(map.isNintendoSwapped)
        #expect(map[.pad(.a)] == .circle)
        #expect(map[.pad(.b)] == .cross)
        #expect(map[.pad(.x)] == .triangle)
        #expect(map[.pad(.y)] == .square)
    }

    @Test func swapOffRestoresStandard() {
        let map = ButtonMap.standard.nintendoSwapped(true).nintendoSwapped(false)
        #expect(!map.isNintendoSwapped)
        #expect(map.isStandard)
    }

    @Test func partialRemapReadsOff() {
        var map = ButtonMap.standard.nintendoSwapped(true)
        map[.pad(.y)] = .off
        #expect(!map.isNintendoSwapped)
    }

    @Test func swapKeepsOtherRemaps() {
        var map = ButtonMap.standard
        map[.pad(.l1)] = .r1
        let on = map.nintendoSwapped(true)
        #expect(on[.pad(.l1)] == .r1)
        let off = on.nintendoSwapped(false)
        #expect(off[.pad(.l1)] == .r1)
        #expect(off == map)
    }

    @Test func strengthScalesAndDefaultsToStrong() {
        #expect(VibrationStrength.light.scale == 0.4)
        #expect(VibrationStrength.medium.scale == 0.7)
        #expect(VibrationStrength.strong.scale == 1)
    }
}
