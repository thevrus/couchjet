package dev.couchjet.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.UUID

class CountTest {
    private val today = "2026-11-29"

    @Test
    fun `first launch owes install then active`() {
        assertEquals(listOf("install", "active"), InstallCount.events(InstallCount.State(false, null), today))
    }

    @Test
    fun `one active per UTC day`() {
        assertTrue(InstallCount.events(InstallCount.State(true, today), today).isEmpty())
        assertEquals(listOf("active"), InstallCount.events(InstallCount.State(true, "2026-11-28"), today))
    }

    @Test
    fun `an install the server refused is owed again`() {
        assertEquals(listOf("install"), InstallCount.events(InstallCount.State(false, today), today))
    }

    @Test
    fun `the day is UTC`() {
        assertEquals("1970-01-01", InstallCount.day(86_399_000))
        assertEquals("1970-01-02", InstallCount.day(86_400_000))
    }

    @Test
    fun `only PostHog project keys count`() {
        assertNull(InstallCount.projectKey(""))
        assertNull(InstallCount.projectKey("  "))
        assertNull(InstallCount.projectKey("phc_"))
        assertNull(InstallCount.projectKey("sk_abc"))
        assertNull(InstallCount.projectKey("phc_a\"b"))
        assertEquals("phc_Ab12", InstallCount.projectKey(" phc_Ab12 "))
    }

    @Test
    fun `the body carries only event, platform and version`() {
        val id = UUID.fromString("00000000-0000-0000-0000-000000000001")
        assertEquals(
            """{"api_key":"phc_k","event":"app_active","distinct_id":"00000000-0000-0000-0000-000000000001",""" +
                """"properties":{"platform":"androidtv","version":"0.1","${'$'}process_person_profile":false,"${'$'}geoip_disable":true}}""",
            InstallCount.body("active", "phc_k", "androidtv", "0.1", id),
        )
        assertNull(InstallCount.body("active", "phc_k", "android", "0 1\""))
        assertTrue(InstallCount.body("active", "phc_k", "android", "0.1") != InstallCount.body("active", "phc_k", "android", "0.1"))
    }

    @Test
    fun `run marks only what the server accepted`() {
        val prefs = MemoryPrefs()
        val sent = mutableListOf<String>()
        // The server refuses the install and accepts the active.
        InstallCount.run(prefs, "phc_k", "android", "0.1", 0) { _, body ->
            sent += body
            "app_install" !in body
        }
        assertEquals(2, sent.size)
        assertEquals(false, prefs.getBoolean("count.installSent", false))
        assertEquals("1970-01-01", prefs.getString("count.lastActiveDay", null))
        // Same day, next launch: only the install is retried.
        sent.clear()
        InstallCount.run(prefs, "phc_k", "android", "0.1", 1000) { _, body -> sent += body; true }
        assertEquals(1, sent.size)
        assertTrue("\"event\":\"app_install\"" in sent[0])
        assertEquals(true, prefs.getBoolean("count.installSent", false))
    }

    @Test
    fun `run sends nothing without a key`() {
        var calls = 0
        InstallCount.run(MemoryPrefs(), "", "android", "0.1", 0) { _, _ -> calls++; true }
        InstallCount.run(MemoryPrefs(), "sk_abc", "android", "0.1", 0) { _, _ -> calls++; true }
        assertEquals(0, calls)
    }

    @Test
    fun `an old stored switch-off is ignored`() {
        val prefs = MemoryPrefs()
        prefs.edit().putBoolean("privacy.countInstall", false).apply()
        var calls = 0
        InstallCount.run(prefs, "phc_k", "android", "0.1", 0) { _, _ -> calls++; true }
        assertEquals(2, calls)
    }
}
