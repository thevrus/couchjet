package dev.couchjet.android

import android.view.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class GamepadTest {
    private val pad = PadState {}
    private var analog = true
    private val gamepads = Gamepads(pad) { analog }

    @Test
    fun `face and system buttons land on the PlayStation bits`() {
        assertEquals(Btn.CROSS, gamepadButton(KeyEvent.KEYCODE_BUTTON_A))
        assertEquals(Btn.CIRCLE, gamepadButton(KeyEvent.KEYCODE_BUTTON_B))
        assertEquals(Btn.SQUARE, gamepadButton(KeyEvent.KEYCODE_BUTTON_X))
        assertEquals(Btn.TRIANGLE, gamepadButton(KeyEvent.KEYCODE_BUTTON_Y))
        assertEquals(Btn.L1, gamepadButton(KeyEvent.KEYCODE_BUTTON_L1))
        assertEquals(Btn.R1, gamepadButton(KeyEvent.KEYCODE_BUTTON_R1))
        assertEquals(Btn.L3, gamepadButton(KeyEvent.KEYCODE_BUTTON_THUMBL))
        assertEquals(Btn.R3, gamepadButton(KeyEvent.KEYCODE_BUTTON_THUMBR))
        assertEquals(Btn.OPTIONS, gamepadButton(KeyEvent.KEYCODE_BUTTON_START))
        assertEquals(Btn.CREATE, gamepadButton(KeyEvent.KEYCODE_BUTTON_SELECT))
        assertEquals(Btn.PS, gamepadButton(KeyEvent.KEYCODE_BUTTON_MODE))
        assertEquals(Btn.TOUCHPAD, gamepadButton(KeyEvent.KEYCODE_BUTTON_1))
        assertEquals(Btn.LEFT or Btn.UP, gamepadButton(KeyEvent.KEYCODE_DPAD_LEFT) or gamepadButton(KeyEvent.KEYCODE_DPAD_UP))
        assertEquals(0u, gamepadButton(KeyEvent.KEYCODE_BACK))
    }

    @Test
    fun `Back is left to the system and B is not`() {
        assertFalse(gamepads.key(1, KeyEvent.KEYCODE_BACK, down = true))
        assertFalse(pad.active)
        assertTrue(gamepads.key(1, KeyEvent.KEYCODE_BUTTON_B, down = true))
        assertEquals(Btn.CIRCLE, pad.toController().buttons)
        assertTrue(gamepads.key(1, KeyEvent.KEYCODE_BUTTON_B, down = false))
        assertFalse(pad.active)
    }

    @Test
    fun `the hat presses the D-pad`() {
        assertEquals(0u, hatButtons(0f, 0f))
        assertEquals(Btn.UP, hatButtons(0f, -1f))
        assertEquals(Btn.DOWN or Btn.RIGHT, hatButtons(1f, 1f))
        assertEquals(Btn.LEFT, hatButtons(-1f, 0f))
    }

    @Test
    fun `the flat range reads as centred and the value starts from zero at its edge`() {
        assertEquals(0f, deadZone(0.05f, flat = 0.1f), 0f)
        assertEquals(0f, deadZone(-0.1f, flat = 0.1f), 0f)
        assertEquals(0.5f, deadZone(0.55f, flat = 0.1f), 1e-5f)
        assertEquals(-1f, deadZone(-1f, flat = 0.1f), 1e-6f)
        assertEquals(0.3f, deadZone(0.3f, flat = 0f), 0f)
        assertEquals(1f, deadZone(1.5f, flat = 0f), 0f)
    }

    @Test
    fun `sticks keep the engine's sign and triggers are analog`() {
        // Android: +y is down. Left stick pushed up, right stick pushed left and down.
        gamepads.motion(1, GamepadAxes(leftY = -1f, rightX = -1f, rightY = 1f, l2 = 0.5f, r2 = 1f))
        val c = pad.toController()
        assertEquals(0, c.leftX.toInt())
        assertEquals(32767, c.leftY.toInt())
        assertEquals(-32767, c.rightX.toInt())
        assertEquals(-32767, c.rightY.toInt())
        assertEquals(127, c.l2.toInt())
        assertEquals(255, c.r2.toInt())
    }

    @Test
    fun `an L2 key doesn't override the analog trigger, but counts on a pad without one`() {
        gamepads.motion(1, GamepadAxes(l2 = 0.2f))
        gamepads.key(1, KeyEvent.KEYCODE_BUTTON_L2, down = true)
        assertEquals(51, pad.toController().l2.toInt())

        analog = false
        gamepads.key(2, KeyEvent.KEYCODE_BUTTON_R2, down = true)
        assertEquals(255, pad.toController().r2.toInt())
        gamepads.key(2, KeyEvent.KEYCODE_BUTTON_R2, down = false)
        assertEquals(0, pad.toController().r2.toInt())
    }

    @Test
    fun `stick noise inside the floor is rest and is not activity`() {
        // hid-playstation reports flat 0; a resting 8-bit stick reads about 0.004.
        val noise = deadZone(0.004f, maxOf(0f, STICK_DEAD_ZONE))
        assertEquals(0f, noise, 0f)
        assertFalse("rest after rest is no change", gamepads.motion(1, GamepadAxes(leftX = noise)))
        assertFalse(pad.active)
        assertTrue(gamepads.motion(1, GamepadAxes(leftX = 0.5f)))
        assertTrue(pad.active)
        assertTrue(gamepads.motion(1, GamepadAxes.Rest))
        assertFalse(pad.active)
    }

    @Test
    fun `a resting controller stick leaves a touch stick alone`() {
        pad.hold(5, left = StickValue(1f, 0f))
        gamepads.key(1, KeyEvent.KEYCODE_BUTTON_A, down = true)
        gamepads.motion(1, GamepadAxes.Rest)
        assertEquals(32767, pad.toController().leftX.toInt())
        assertEquals(Btn.CROSS, pad.toController().buttons)
    }

    @Test
    fun `the D-pad keys and the hat add up and come up apart`() {
        gamepads.key(1, KeyEvent.KEYCODE_DPAD_UP, down = true)
        gamepads.motion(1, GamepadAxes(hatX = 1f))
        assertEquals(Btn.UP or Btn.RIGHT, pad.toController().buttons)
        gamepads.motion(1, GamepadAxes.Rest)
        assertEquals(Btn.UP, pad.toController().buttons)
        gamepads.key(1, KeyEvent.KEYCODE_DPAD_UP, down = false)
        assertFalse(pad.active)
    }

    @Test
    fun `after a reset a key whose release went elsewhere stays up`() {
        gamepads.key(1, KeyEvent.KEYCODE_BUTTON_A, down = true)
        gamepads.key(1, KeyEvent.KEYCODE_BUTTON_R1, down = true)
        // The window lost focus: the pad lets go, and A's key-up never reaches us.
        pad.reset()
        gamepads.key(1, KeyEvent.KEYCODE_BUTTON_R1, down = false)
        assertFalse(pad.active)
        gamepads.key(1, KeyEvent.KEYCODE_BUTTON_Y, down = true)
        assertEquals(Btn.TRIANGLE, pad.toController().buttons)
    }

    @Test
    fun `two controllers are two holders`() {
        gamepads.key(1, KeyEvent.KEYCODE_BUTTON_A, down = true)
        gamepads.key(2, KeyEvent.KEYCODE_BUTTON_A, down = true)
        gamepads.key(1, KeyEvent.KEYCODE_BUTTON_A, down = false)
        assertEquals(Btn.CROSS, pad.toController().buttons)
        gamepads.remove(2)
        assertFalse(pad.active)
    }

    // Create and Options timing is MenuButtonsTest's; these check that Gamepads wires it to the pad.
    private val create = KeyEvent.KEYCODE_BUTTON_SELECT
    private val options = KeyEvent.KEYCODE_BUTTON_START

    @Test
    fun `a held stick keeps going while a menu button waits`() {
        gamepads.motion(1, GamepadAxes(leftX = 1f))
        gamepads.key(1, create, true, now = 0)
        assertEquals(32767, pad.toController().leftX.toInt())
        assertEquals(0u, pad.toController().buttons)
        gamepads.tick(150)
        assertEquals(Btn.CREATE, pad.toController().buttons)
        assertEquals(32767, pad.toController().leftX.toInt())
    }

    @Test
    fun `a chord opens the stats while other buttons and sticks keep playing`() {
        gamepads.motion(1, GamepadAxes(rightY = 1f))
        gamepads.key(1, KeyEvent.KEYCODE_BUTTON_A, true, now = 0)
        gamepads.key(1, create, true, now = 0)
        gamepads.key(1, options, true, now = 50)
        assertFalse(gamepads.tick(1049))
        assertTrue(gamepads.tick(1050))
        assertEquals(Btn.CROSS, pad.toController().buttons)
        assertEquals(-32767, pad.toController().rightY.toInt())
    }

    @Test
    fun `a key repeat is taken but changes nothing`() {
        gamepads.key(1, create, true, now = 0)
        gamepads.key(1, options, true, now = 100, repeat = true)
        gamepads.tick(300)
        assertEquals("a repeated Options is no chord", Btn.CREATE, pad.toController().buttons)
        assertTrue(gamepads.key(1, KeyEvent.KEYCODE_BUTTON_B, true, repeat = true))
        assertEquals(Btn.CREATE, pad.toController().buttons)
    }

    @Test
    fun `a Create waiting when the pad is reset is never sent`() {
        gamepads.key(1, create, true, now = 0)
        pad.reset()
        gamepads.tick(200)
        assertFalse(pad.active)
        gamepads.key(1, create, false, now = 300)
        gamepads.tick(400)
        assertFalse("its release after the reset sends no tap", pad.active)
    }

    @Test
    fun `a Create sent before the pad is reset stays up through its repeats and release`() {
        gamepads.key(1, create, true, now = 0)
        gamepads.tick(150)
        assertEquals(Btn.CREATE, pad.toController().buttons)
        pad.reset()
        assertFalse(pad.active)
        gamepads.key(1, create, true, now = 200, repeat = true)
        assertFalse(pad.active)
        gamepads.tick(400)
        assertFalse(pad.active)
        gamepads.key(1, create, false, now = 500)
        assertFalse(pad.active)
        gamepads.tick(700)
        assertFalse("no tap from its release", pad.active)
    }

    @Test
    fun `rumble plays on the pad, else on a handheld's body, else nowhere`() {
        assertEquals(RumbleOut.Pad, rumbleOut(padMotors = 2, external = true))
        assertEquals(RumbleOut.Pad, rumbleOut(padMotors = 1, external = false))
        assertEquals(RumbleOut.Body, rumbleOut(padMotors = 0, external = false))
        assertEquals(RumbleOut.Nowhere, rumbleOut(padMotors = 0, external = true))
    }

    @Test
    fun `Home names a connected pad before the built-in controls`() {
        assertEquals("dualsense", shownPad(listOf("built-in", "dualsense")) { it != "built-in" })
        assertEquals("built-in", shownPad(listOf("built-in")) { it != "built-in" })
        assertEquals(null, shownPad(emptyList<String>()) { true })
    }
}
