package dev.couchjet.android

import android.view.InputDevice
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The state mapping and copy that bring the Android app in line with the Mac's. */
class ParityTest {
    @After
    fun tearDown() {
        // Live is process-wide: leave nothing for the next test.
        Live.ended(lastOwner)
    }

    private var lastOwner = 0

    @Test
    fun `home says what an open game is doing, for its console only`() {
        assertNull(liveStatus(null, "a"))
        assertEquals("Connecting…", liveStatus(LiveSession("a", playing = false, owner = 1), "a"))
        assertEquals("Playing now", liveStatus(LiveSession("a", playing = true, owner = 1), "a"))
        assertNull(liveStatus(LiveSession("a", playing = true, owner = 1), "b"))
    }

    @Test
    fun `a stream screen ends only its own session`() {
        val old = Live.newOwner()
        val new = Live.newOwner()
        lastOwner = new
        Live.connecting(new, "a")
        Live.ended(old)
        assertEquals(LiveSession("a", playing = false, owner = new), Live.session.value)
        Live.playing(new, "a")
        assertTrue(Live.session.value!!.playing)
        Live.ended(new)
        assertNull(Live.session.value)
    }

    @Test
    fun `the main button goes back to an open game`() {
        val c = Console("a", "a", "PS5", "10.0.0.2", ConsoleState.Ready, isPaired = true)
        assertEquals("Play", primaryTitle(c, null))
        assertEquals("Return to Game", primaryTitle(c, LiveSession("a", playing = false, owner = 1)))
        assertEquals("Play", primaryTitle(c, LiveSession("b", playing = true, owner = 1)))
        assertEquals("Wake and Play", primaryTitle(c.copy(state = ConsoleState.Resting), null))
    }

    @Test
    fun `a console just put to rest stays asleep while it goes down`() {
        val at = 1_000L
        assertEquals(ConsoleState.Resting, Library.settledState(ConsoleState.Ready, at, at + 5_000))
        assertEquals(ConsoleState.Ready, Library.settledState(ConsoleState.Ready, at, at + Library.REST_GRACE_MS))
        assertEquals(ConsoleState.Ready, Library.settledState(ConsoleState.Ready, null, at))
        // What the console says of itself otherwise stands.
        assertEquals(ConsoleState.Unreachable, Library.settledState(ConsoleState.Unreachable, at, at + 1))
        assertEquals(ConsoleState.Resting, Library.settledState(ConsoleState.Resting, at, at + 1))
    }

    @Test
    fun `a controller needs both sticks`() {
        val pad = InputDevice.SOURCE_GAMEPAD or InputDevice.SOURCE_JOYSTICK
        assertTrue(isController(virtual = false, sources = pad, stickX = true, stickY = true))
        assertTrue(isController(virtual = false, sources = InputDevice.SOURCE_JOYSTICK, stickX = true, stickY = true))
        // A TV remote or voice remote that claims the gamepad source, with no stick.
        assertFalse(isController(virtual = false, sources = InputDevice.SOURCE_GAMEPAD, stickX = false, stickY = false))
        assertFalse(isController(virtual = false, sources = pad, stickX = true, stickY = false))
        assertFalse(isController(virtual = true, sources = pad, stickX = true, stickY = true))
        assertFalse(isController(virtual = false, sources = InputDevice.SOURCE_KEYBOARD, stickX = true, stickY = true))
    }

    @Test
    fun `the sign-in shows one thing at a time, in the Mac's order`() {
        assertEquals(SignInView.Loading, signInView(loaded = false, finishing = false, notKept = false, failed = false))
        assertEquals(SignInView.Page, signInView(loaded = true, finishing = false, notKept = false, failed = false))
        assertEquals(SignInView.Finishing, signInView(loaded = true, finishing = true, notKept = false, failed = false))
        assertEquals(SignInView.NotKept, signInView(loaded = true, finishing = false, notKept = true, failed = false))
        assertEquals(SignInView.Failed, signInView(loaded = false, finishing = false, notKept = false, failed = true))
    }

    @Test
    fun `settings copy follows the account`() {
        assertEquals(
            "Sign in to set up a PlayStation on this TV. Your password goes to Sony, not to Couchjet.",
            accountNote(signedIn = false, device = "this TV"),
        )
        assertTrue(accountNote(signedIn = true, device = "this phone").endsWith("set up a PlayStation on this phone."))
        assertNull(signInAgainNote("Ann", kept = true, device = "this phone"))
        assertEquals("Sign in again once to show your PlayStation Network name here.", signInAgainNote(null, kept = true, device = "this phone"))
        assertTrue(signInAgainNote("Ann", kept = false, device = "this TV")!!.contains("kept on this TV"))
        assertTrue(notKeptMessage("this phone").contains("kept on this phone"))
    }

    @Test
    fun `each picture choice has its note`() {
        assertEquals(Quality.entries.size, Quality.entries.map(::qualityNote).toSet().size)
        assertEquals("Picks what looks best on your screen. Good for most people.", qualityNote(Quality.Auto))
    }

    @Test
    fun `a changed button says what it normally does`() {
        assertNull(buttonNote(PadButton.A, PSButton.Cross))
        assertEquals("Normally Cross.", buttonNote(PadButton.A, PSButton.Circle))
    }

    @Test
    fun `no user-facing copy here uses a semicolon or an em dash`() {
        val copy = listOf(
            accountNote(true, "this phone"), accountNote(false, "this phone"),
            signInAgainNote(null, true, "this phone")!!, signInAgainNote("a", false, "this phone")!!,
            notKeptMessage("this phone"), buttonNote(PadButton.A, PSButton.Off)!!,
        ) + Quality.entries.map(::qualityNote)
        for (text in copy) assertFalse(text, ';' in text || '—' in text)
    }
}
