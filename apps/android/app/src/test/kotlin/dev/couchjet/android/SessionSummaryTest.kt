package dev.couchjet.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.rp_ffi.EngineEvent
import uniffi.rp_ffi.EngineFix
import uniffi.rp_ffi.EngineGrade
import uniffi.rp_ffi.EngineStats

/** The same cases and words as the Mac and iPad app's SessionSummaryTests. */
class SessionSummaryTest {
    private fun second(rtt: Double = 20.0, loss: Double = 0.0, dropped: Long = 0, lost: Long = 0, fps: Int = 60) =
        StreamStats(rttMs = rtt, fps = fps, lossPct = loss, framesDropped = dropped, framesLostNetwork = lost)

    private fun game(seconds: Int, make: (Int) -> StreamStats) =
        SessionSummary().apply { repeat(seconds) { add(make(it)) } }

    @Test
    fun `a clean game says how long it ran and the delay, with no cause`() {
        val s = game(42 * 60) { second(rtt = 31.0) }
        assertEquals("42 min · 31 ms average delay · no frames dropped", s.line)
        assertNull(s.cause)
    }

    @Test
    fun `seconds without a picture do not count`() {
        val s = game(20) { second(fps = if (it < 5) 0 else 60) }
        assertTrue(s.line.startsWith("15 s ·"))
    }

    @Test
    fun `a short game is not worth summing up`() {
        assertFalse(game(SessionSummary.MINIMUM_SECONDS - 1) { second() }.isWorthShowing)
        assertTrue(game(SessionSummary.MINIMUM_SECONDS) { second() }.isWorthShowing)
    }

    /** The engine's counters run on through a reconnect (one pipeline per session): earlier drops count once. */
    @Test
    fun `a reconnect does not count earlier drops twice`() {
        val s = SessionSummary()
        listOf(0L to 0L, 2L to 1L, 5L to 2L).forEach { (d, l) -> s.add(second(dropped = d, lost = l)) }
        s.on(EngineEvent.Reconnecting, streaming = true, changingPicture = false)
        listOf(5L to 2L, 6L to 3L).forEach { (d, l) -> s.add(second(dropped = d, lost = l)) }
        assertEquals(6L, s.framesDropped)
        assertEquals(3L, s.framesLostNetwork)
        assertTrue(s.line.endsWith("6 frames dropped · 1 reconnect"))
    }

    @Test
    fun `a count that goes down keeps the earlier drops`() {
        val s = SessionSummary()
        listOf(0L to 0L, 2L to 1L, 5L to 2L).forEach { (d, l) -> s.add(second(dropped = d, lost = l)) }
        listOf(0L to 0L, 1L to 0L, 3L to 1L).forEach { (d, l) -> s.add(second(dropped = d, lost = l)) }
        assertEquals(8L, s.framesDropped)
        assertEquals(3L, s.framesLostNetwork)
    }

    @Test
    fun `a picture change is no reconnect`() {
        val s = game(60) { second() }
        s.on(EngineEvent.Reconnecting, streaming = true, changingPicture = true)
        assertEquals(0, s.reconnects)
        assertNull(s.cause)
    }

    @Test
    fun `a dropped link without loss still blames the network`() {
        val s = game(60) { second() }
        s.restarted(linkDropped = true)
        assertEquals("The connection dropped, so the network is the likely cause.", s.cause)
    }

    @Test
    fun `a measured network problem is the cause`() {
        val s = game(120) { second(loss = if (it % 10 == 0) 5.0 else 0.0, dropped = it.toLong()) }
        s.measured(NetVerdict(EngineGrade.GREAT, EngineFix.NONE, "Great: wired, 2 ms"))
        s.measured(NetVerdict(EngineGrade.POOR, EngineFix.WIFI_BUSY, "Wi-Fi is busy."))
        s.measured(NetVerdict(EngineGrade.OK, EngineFix.UNEVEN, "Uneven."))
        assertEquals(EngineFix.WIFI_BUSY, s.netCheck?.fix)
        assertEquals("Wi-Fi is busy.", s.cause)
    }

    @Test
    fun `loss without a verdict blames the network`() {
        val s = game(120) { second(loss = if (it % 10 == 0) 5.0 else 0.0) }
        assertEquals("Data was lost on the way, so the network is the likely cause.", s.cause)
    }

    @Test
    fun `drops on a good network blame this device`() {
        val s = game(120) { second(dropped = (it / 10).toLong()) }
        s.measured(NetVerdict(EngineGrade.GREAT, EngineFix.NONE, "Great: wired, 2 ms"))
        assertEquals("The network kept up, so the frames were dropped on this device.", s.cause)
    }

    /** Frames lost on the network with loss under [SessionSummary.LOSSY_PCT] are still the network's, not this device's. */
    @Test
    fun `frames lost on the network under low loss blame the network`() {
        val s = game(120) { second(loss = 0.5, dropped = (it / 10).toLong(), lost = (it / 20).toLong()) }
        s.measured(NetVerdict(EngineGrade.GREAT, EngineFix.NONE, "Great: wired, 2 ms"))
        assertEquals(0, s.lossySeconds)
        assertEquals(5L, s.framesLostNetwork)
        assertEquals("Frames were lost on the way, so the network is the likely cause.", s.cause)
    }

    @Test
    fun `a few drops in a long game are not a cause`() {
        val s = game(600) { second(dropped = if (it >= 300) 3 else 0) }
        assertEquals(3L, s.framesDropped)
        assertNull(s.cause)
    }

    @Test
    fun `stats and reconnects before the picture is up do not count`() {
        val s = SessionSummary()
        val stats = EngineStats(
            rttMs = 20f, fpsNet = 60f, fpsPresented = 60f, fpsGenerated = 0f, mbps = 10f, lossPct = 0f,
            framesDropped = 0uL, assemblyMs = 1f, decodeMs = 1f, glassMs = 1f, framegenBehind = false,
        )
        repeat(SessionSummary.MINIMUM_SECONDS) { s.on(EngineEvent.Stats(stats), streaming = false, changingPicture = false) }
        s.on(EngineEvent.Reconnecting, streaming = false, changingPicture = false)
        assertEquals(0, s.seconds)
        assertEquals(0, s.reconnects)
        s.on(EngineEvent.Stats(stats), streaming = true, changingPicture = false)
        assertEquals(1, s.seconds)
    }
}
