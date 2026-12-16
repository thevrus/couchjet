package dev.couchjet.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.rp_ffi.PsnLinkedConsole
import uniffi.rp_ffi.PsnPairingException

class AccountPairingTest {
    private val linked = PsnLinkedConsole("duid", "Den", true, true)

    private fun console(isPs5: Boolean = true, isPaired: Boolean = false, internet: PsnLinkedConsole? = null) =
        Console("a", "a", "Den", "10.0.0.2", ConsoleState.Ready, isPaired = isPaired, isPs5 = isPs5, internet = internet)

    /** Only a PS5 the account lists with Remote Play on, not set up here: account setup never replaces keys. */
    @Test fun offeredOnlyForALinkedPs5ThatIsNotSetUp() {
        assertTrue(console(internet = linked).canPairThroughAccount)
        assertFalse(console().canPairThroughAccount)
        assertFalse(console(isPaired = true, internet = linked).canPairThroughAccount)
        assertFalse(console(isPs5 = false, internet = linked).canPairThroughAccount)
        assertFalse(console(internet = PsnLinkedConsole("duid", "Den", false, true)).canPairThroughAccount)
    }

    /** Plain words for every failure: no semicolon, no em dash, no PSN detail. */
    @Test fun everyFailureReadsPlainly() {
        val all = listOf(
            PsnPairingException.AlreadyPaired(), PsnPairingException.AlreadyRunning(), PsnPairingException.NotLinked(), PsnPairingException.RemotePlayOff(),
            PsnPairingException.SignInNeeded(), PsnPairingException.PsnUnavailable("session: HTTP 503"),
            PsnPairingException.Unreachable(), PsnPairingException.NoPath(), PsnPairingException.NotSaved(),
            PsnPairingException.Other("udp clone: refused"),
        )
        for (e in all) {
            val text = accountProblemText(e, "this phone")
            assertTrue(text.isNotEmpty())
            assertFalse(text, text.contains(";") || text.contains("—") || text.contains("HTTP") || text.contains("udp"))
        }
        assertEquals(accountProblemText(PsnPairingException.Unreachable(), "x"), accountProblemText(PsnPairingException.NoPath(), "x"))
        assertTrue(accountProblemText(PsnPairingException.AlreadyPaired(), "this phone").contains("Nothing was changed"))
    }
}
