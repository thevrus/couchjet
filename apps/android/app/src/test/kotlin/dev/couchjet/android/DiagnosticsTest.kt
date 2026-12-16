package dev.couchjet.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.rp_ffi.EngineEvent
import uniffi.rp_ffi.EngineStats

class DiagnosticsTest {
    private val device = Diagnostics.Device("0.1 (1) on Android", "Android 15 (API 35)", "Google Pixel 8")
    private val start = 1_000_000L

    private fun began(): Pair<DiagnosticsLog, java.util.UUID> {
        val log = DiagnosticsLog()
        val id = log.begin("1080p, 60 fps, HDR off, more bitrate off", false, listOf("Den PS5", "192.168.1.20", "AABBCCDDEEFF", "ps5-1"), start)
        return log to id
    }

    @Test
    fun `says so when nothing was played`() {
        val text = Diagnostics.text(DiagnosticsLog(), device)
        assertTrue(text.contains("System: Android 15 (API 35), Google Pixel 8"))
        assertTrue(text.endsWith("No game has been played since Couchjet was opened."))
    }

    @Test
    fun `keeps only the last minute`() {
        val (log, id) = began()
        log.note(id, "old", start)
        log.note(id, "new", start + 61_000)
        val text = Diagnostics.text(log, device)
        assertFalse(text.contains(" old"))
        assertTrue(text.contains("   61.0s new"))
    }

    @Test
    fun `a stopped game's late events stay out`() {
        val (log, old) = began()
        log.begin("720p", false, emptyList(), start)
        log.note(old, "late")
        log.event(old, EngineEvent.Reconnecting)
        assertTrue(log.snapshot().second.isEmpty())
    }

    @Test
    fun `engine events become lines`() {
        val (log, id) = began()
        log.event(id, EngineEvent.Streaming(1920u, 1080u, true, false))
        log.event(id, EngineEvent.Stats(EngineStats(4f, 60f, 60f, 0f, 20f, 0f, 7u, 1f, 3f, 5f, false, 1u, 2u, 4u)))
        log.event(id, EngineEvent.Ended(null))
        val text = Diagnostics.text(log, device)
        assertTrue(text.contains("Picture: 1920 × 1080 · H.265"))
        assertTrue(text.contains("stats fps_presented=60.0 fps_net=60.0"))
        assertTrue(text.contains("dropped=7 lost_net=1 late=2 dropped_display=4 glass_ms=5.0"))
        assertTrue(text.contains("Ended: stopped"))
    }

    @Test
    fun `leaves out the console, addresses and keys`() {
        val (log, id) = began()
        log.note(id, "Den PS5 at 192.168.1.20, also 10.0.0.9 mac AA:BB:CC:DD:EE:FF fe80::1 key 00112233445566778899aabbccddeeff", start)
        log.note(id, "stats fps_net=60.0 for Den PS5", start)
        val text = Diagnostics.text(log, device)
        assertTrue(text, text.contains("<console> at <console>, also <address> mac <address> <address> key <key>"))
        assertTrue(text.contains("stats fps_net=60.0 for <console>"))
        assertFalse(text.contains("192.168"))
    }

    @Test
    fun `crash goes in and is redacted`() {
        val crash = LastCrash.text(uniffi.rp_ffi.PanicRecord(at = 0uL, thread = "net", location = "a.rs:1", message = "no route to 10.0.0.2"), null, null)
        assertEquals("Engine panicked, unknown time, thread net at a.rs:1\n  no route to 10.0.0.2", crash)
        val text = Diagnostics.text(DiagnosticsLog(), device, crash)
        assertTrue(text.contains("Last crash\nEngine panicked"))
        assertTrue(text.contains("no route to <address>"))
    }

    @Test
    fun `cuts home folders, container ids and saved consoles`() {
        val crash = LastCrash.text(
            uniffi.rp_ffi.PanicRecord(at = 0uL, thread = "net", location = "a.rs:1", message = "open /Users/jane.doe/Library/x and /home/jd/y failed for Den PS5"),
            "App stopped\n  at /data/0A1B2C3D-4E5F-6071-8293-A4B5C6D7E8F9/tmp",
            null,
        )
        val text = Diagnostics.text(DiagnosticsLog(), device, crash, known = listOf("Den PS5"))
        assertTrue(text, text.contains("open /Users/<user>/Library/x and /home/<user>/y failed for <console>"))
        assertTrue(text.contains("/data/<id>/tmp"))
        assertFalse(text.contains("jane"))
    }

    @Test
    fun `kotlin crash keeps the root cause`() {
        val root = IllegalArgumentException("root")
        fun deep(n: Int): Nothing = if (n == 0) throw IllegalStateException("outer", root) else deep(n - 1)
        val error = runCatching { deep(40) }.exceptionOrNull()!!
        val text = LastCrash.kotlinText("main", error, 0)
        assertTrue(text, text.contains("Caused by: java.lang.IllegalArgumentException: root"))
    }

    @Test
    fun `never shows the PSN console id or account id`() {
        val log = DiagnosticsLog()
        val id = log.begin("1080p", true, listOf("Den PS5", "", "psn-console-77"), start)
        log.note(id, "joined psn-console-77 for account dGVzdGFjY291bnQ", start)
        val crash = "Engine panicked\n  token for psn-console-77 and dGVzdGFjY291bnQ"
        val text = Diagnostics.text(log, device, crash, known = listOf("dGVzdGFjY291bnQ"))
        assertFalse(text, text.contains("psn-console-77"))
        assertFalse(text, text.contains("dGVzdGFjY291bnQ"))
    }

    @Test
    fun `no crash files means no section`() {
        assertNull(LastCrash.text(null, null, null))
        assertNull(LastCrash.text(null, "", null))
    }

    @Test
    fun `kotlin crash keeps the stack`() {
        val text = LastCrash.kotlinText("main", IllegalStateException("boom"), 0)
        assertTrue(text, text.startsWith("App stopped, 1970-01-01T00:00:00Z, thread main\n  java.lang.IllegalStateException: boom\n  at "))
    }
}
