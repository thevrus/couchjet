package dev.couchjet.android

import android.view.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ButtonMapTest {
    private val prefs = MemoryPrefs()
    private val pad = PadState {}
    private val gamepads = Gamepads(pad) { true }

    private fun press(keyCode: Int, down: Boolean, now: Long = 0) = gamepads.key(1, keyCode, down, now)
    private val sent get() = pad.toController()

    @Test
    fun `the standard map sends every button as it is`() {
        val all = PadButton.mask or Btn.PS
        assertEquals(Mapped(all), ButtonMap.Standard.apply(all))
        for (b in PadButton.entries) assertEquals(b.bit, ButtonMap.Standard[b].bit)
        // Picking a button's usual target is no change at all.
        assertTrue(ButtonMap.Standard.with(PadButton.A, PSButton.Cross).isStandard)
    }

    @Test
    fun `nothing saved loads as the standard map, and the standard map saves as nothing`() {
        assertEquals(ButtonMap.Standard, ButtonMap.load(prefs))
        prefs.map["picture.quality"] = "Sharp"
        ButtonMap.Standard.save(prefs)
        assertEquals(mapOf<String, Any?>("picture.quality" to "Sharp"), prefs.map)
    }

    @Test
    fun `a map survives a save and load, as one string per changed button`() {
        val map = ButtonMap.Standard.with(PadButton.A, PSButton.Circle).with(PadButton.R1, PSButton.R2)
            .with(PadButton.Touchpad, PSButton.Off)
        AppSettings(prefs).buttonMap = map
        assertEquals("circle", prefs.map["controls.buttons.pad.a"])
        assertEquals("r2", prefs.map["controls.buttons.pad.r1"])
        assertEquals(map, AppSettings(prefs).buttonMap)
        // Saving again replaces the old entries rather than adding to them.
        AppSettings(prefs).buttonMap = ButtonMap.Standard.with(PadButton.B, PSButton.Cross)
        assertEquals(mapOf<String, Any?>("controls.buttons.pad.b" to "cross"), prefs.map)
    }

    @Test
    fun `entries this version can't read are skipped and the rest still loads`() {
        prefs.map["controls.buttons.pad.a"] = "circle"
        prefs.map["controls.buttons.pad.paddle9"] = "cross"
        prefs.map["controls.buttons.pad.b"] = "jump"
        prefs.map["controls.buttons.pad.x"] = 3
        prefs.map["controls.buttons.pad.y"] = null
        prefs.map["controls.buttons.key.w"] = "stickUp"
        prefs.map["controls.buttons.junk"] = "cross"
        assertEquals(ButtonMap.Standard.with(PadButton.A, PSButton.Circle), ButtonMap.load(prefs))
    }

    @Test
    fun `saving keeps the entries this version can't read`() {
        prefs.map["controls.buttons.pad.paddle9"] = "cross"
        prefs.map["controls.buttons.key.w"] = "stickUp"
        prefs.map["controls.buttons.pad.a"] = "circle"
        ButtonMap.Standard.with(PadButton.B, PSButton.Cross).save(prefs)
        assertEquals(
            mapOf<String, Any?>(
                "controls.buttons.pad.paddle9" to "cross",
                "controls.buttons.key.w" to "stickUp",
                "controls.buttons.pad.b" to "cross",
            ),
            prefs.map,
        )
    }

    @Test
    fun `a remapped button sends its new button, trigger, PS or nothing`() {
        val map = ButtonMap.Standard.with(PadButton.A, PSButton.Circle).with(PadButton.B, PSButton.Cross)
            .with(PadButton.L1, PSButton.L2).with(PadButton.Touchpad, PSButton.PS).with(PadButton.Y, PSButton.Off)
        assertEquals(Mapped(Btn.CIRCLE or Btn.CROSS), map.apply(Btn.CROSS or Btn.CIRCLE))
        assertEquals(Mapped(0u, l2 = true), map.apply(Btn.L1))
        assertEquals(Mapped(Btn.PS), map.apply(Btn.TOUCHPAD))
        assertEquals(Mapped(0u), map.apply(Btn.TRIANGLE))
        // The physical PS button isn't remappable and passes through.
        assertEquals(Mapped(Btn.PS or Btn.SQUARE), map.apply(Btn.PS or Btn.SQUARE))
    }

    @Test
    fun `the controller sends through the map, triggers pulled all the way`() {
        gamepads.setMap(ButtonMap.Standard.with(PadButton.A, PSButton.Circle).with(PadButton.R1, PSButton.R2))
        press(KeyEvent.KEYCODE_BUTTON_A, true)
        assertEquals(Btn.CIRCLE, sent.buttons)
        press(KeyEvent.KEYCODE_BUTTON_R1, true)
        assertEquals(255, sent.r2.toInt())
        assertEquals(Btn.CIRCLE, sent.buttons)
        press(KeyEvent.KEYCODE_BUTTON_A, false)
        press(KeyEvent.KEYCODE_BUTTON_R1, false)
        assertFalse(pad.active)
        // The hat's D-pad goes through the map too.
        gamepads.setMap(ButtonMap.Standard.with(PadButton.Up, PSButton.Triangle))
        gamepads.motion(1, GamepadAxes(hatY = -1f))
        assertEquals(Btn.TRIANGLE, sent.buttons)
    }

    @Test
    fun `a button held through a map change is let go until it is released`() {
        press(KeyEvent.KEYCODE_BUTTON_A, true)
        press(KeyEvent.KEYCODE_BUTTON_X, true)
        assertEquals(Btn.CROSS or Btn.SQUARE, sent.buttons)
        gamepads.setMap(ButtonMap.Standard.with(PadButton.A, PSButton.Circle))
        // Neither the old Cross nor the new Circle: nothing sticks, nothing fires under the new meaning.
        assertFalse(pad.active)
        press(KeyEvent.KEYCODE_BUTTON_B, true)
        assertEquals(Btn.CIRCLE, sent.buttons)
        press(KeyEvent.KEYCODE_BUTTON_A, false)
        press(KeyEvent.KEYCODE_BUTTON_A, true)
        assertEquals(Btn.CIRCLE, sent.buttons)
        press(KeyEvent.KEYCODE_BUTTON_B, false)
        press(KeyEvent.KEYCODE_BUTTON_A, false)
        press(KeyEvent.KEYCODE_BUTTON_X, false)
        press(KeyEvent.KEYCODE_BUTTON_X, true)
        assertEquals(Btn.SQUARE, sent.buttons)
    }

    @Test
    fun `setting the same map again changes nothing that is held`() {
        val map = ButtonMap.Standard.with(PadButton.A, PSButton.Circle)
        gamepads.setMap(map)
        press(KeyEvent.KEYCODE_BUTTON_A, true)
        gamepads.setMap(ButtonMap.Standard.with(PadButton.A, PSButton.Circle))
        assertEquals(Btn.CIRCLE, sent.buttons)
    }

    @Test
    fun `Create and Options held still open the stats whatever they are remapped to, and send nothing`() {
        gamepads.setMap(ButtonMap.Standard.with(PadButton.View, PSButton.Cross).with(PadButton.Menu, PSButton.R2))
        press(KeyEvent.KEYCODE_BUTTON_SELECT, true, now = 0)
        press(KeyEvent.KEYCODE_BUTTON_START, true, now = 20)
        var opened = false
        var t = 20L
        while (t <= 20 + MenuButtons.HOLD_MS) {
            if (gamepads.tick(t)) opened = true
            assertFalse(pad.active)
            t += 50
        }
        assertTrue(opened)
    }

    @Test
    fun `a remapped Create still waits, then sends its new button`() {
        gamepads.setMap(ButtonMap.Standard.with(PadButton.View, PSButton.Cross))
        press(KeyEvent.KEYCODE_BUTTON_SELECT, true, now = 0)
        gamepads.tick(MenuButtons.WAIT_MS - 1)
        assertFalse(pad.active)
        gamepads.tick(MenuButtons.WAIT_MS)
        assertEquals(Btn.CROSS, sent.buttons)
    }

    @Test
    fun `another button remapped to Create skips the wait`() {
        gamepads.setMap(ButtonMap.Standard.with(PadButton.L3, PSButton.Create))
        press(KeyEvent.KEYCODE_BUTTON_THUMBL, true)
        assertEquals(Btn.CREATE, sent.buttons)
    }

    @Test
    fun `two buttons on one target hold it until both are let go`() {
        gamepads.setMap(ButtonMap.Standard.with(PadButton.A, PSButton.Circle))
        press(KeyEvent.KEYCODE_BUTTON_A, true)
        press(KeyEvent.KEYCODE_BUTTON_B, true)
        press(KeyEvent.KEYCODE_BUTTON_A, false)
        assertEquals(Btn.CIRCLE, sent.buttons)
        press(KeyEvent.KEYCODE_BUTTON_B, false)
        assertFalse(pad.active)
    }

    @Test
    fun `a button on R2 pulls it all the way over a partly pulled trigger`() {
        gamepads.setMap(ButtonMap.Standard.with(PadButton.R1, PSButton.R2))
        gamepads.motion(1, GamepadAxes(r2 = 0.3f))
        assertEquals(76, sent.r2.toInt())
        press(KeyEvent.KEYCODE_BUTTON_R1, true)
        assertEquals(255, sent.r2.toInt())
        press(KeyEvent.KEYCODE_BUTTON_R1, false)
        assertEquals(76, sent.r2.toInt())
    }

    @Test
    fun `a hat direction held through a map change is let go until it is released`() {
        gamepads.motion(1, GamepadAxes(hatY = -1f))
        assertEquals(Btn.UP, sent.buttons)
        gamepads.setMap(ButtonMap.Standard.with(PadButton.Up, PSButton.Triangle))
        assertFalse(pad.active)
        // Still held (a stick moving alongside doesn't bring it back).
        gamepads.motion(1, GamepadAxes(hatY = -1f, leftX = 0.5f))
        assertEquals(0u, sent.buttons)
        gamepads.motion(1, GamepadAxes())
        gamepads.motion(1, GamepadAxes(hatY = -1f))
        assertEquals(Btn.TRIANGLE, sent.buttons)
    }

    @Test
    fun `a Create still in its wait when the map changes never goes out`() {
        press(KeyEvent.KEYCODE_BUTTON_SELECT, true, now = 0)
        gamepads.tick(50)
        gamepads.setMap(ButtonMap.Standard.with(PadButton.View, PSButton.Cross))
        gamepads.tick(MenuButtons.WAIT_MS + 50)
        assertFalse(pad.active)
        // Let go: no late tap under either meaning.
        press(KeyEvent.KEYCODE_BUTTON_SELECT, false, now = 300)
        for (t in 300L..600L step 50) {
            gamepads.tick(t)
            assertFalse(pad.active)
        }
        // The next press counts, under the new meaning.
        press(KeyEvent.KEYCODE_BUTTON_SELECT, true, now = 700)
        gamepads.tick(700 + MenuButtons.WAIT_MS)
        assertEquals(Btn.CROSS, sent.buttons)
    }

    @Test
    fun `a Create already sent when the map changes is let go until pressed again`() {
        press(KeyEvent.KEYCODE_BUTTON_SELECT, true, now = 0)
        gamepads.tick(MenuButtons.WAIT_MS)
        assertEquals(Btn.CREATE, sent.buttons)
        gamepads.setMap(ButtonMap.Standard.with(PadButton.View, PSButton.Cross))
        gamepads.tick(MenuButtons.WAIT_MS + 50)
        assertFalse(pad.active)
    }

    @Test
    fun `the Nintendo swap turns on and off and reads back`() {
        assertFalse(ButtonMap.Standard.isNintendoSwapped)
        val on = ButtonMap.Standard.nintendoSwapped(true)
        assertTrue(on.isNintendoSwapped)
        assertEquals(PSButton.Circle, on[PadButton.A])
        assertEquals(PSButton.Cross, on[PadButton.B])
        assertEquals(PSButton.Triangle, on[PadButton.X])
        assertEquals(PSButton.Square, on[PadButton.Y])
        assertEquals(ButtonMap.Standard, on.nintendoSwapped(false))
        on.save(prefs)
        assertTrue(ButtonMap.load(prefs).isNintendoSwapped)
    }

    @Test
    fun `a partial swap reads Off and turning it on completes it`() {
        val partial = ButtonMap.Standard.with(PadButton.A, PSButton.Circle).with(PadButton.B, PSButton.Cross)
        assertFalse(partial.isNintendoSwapped)
        assertTrue(partial.nintendoSwapped(true).isNintendoSwapped)
    }

    @Test
    fun `the Nintendo swap leaves other remaps alone`() {
        val base = ButtonMap.Standard.with(PadButton.L1, PSButton.L2).with(PadButton.Menu, PSButton.Create)
        val on = base.nintendoSwapped(true)
        assertEquals(PSButton.L2, on[PadButton.L1])
        assertEquals(PSButton.Create, on[PadButton.Menu])
        assertEquals(base, on.nintendoSwapped(false))
    }
}
