package dev.couchjet.android

import java.util.Locale
import uniffi.rp_ffi.EngineStats
import uniffi.rp_ffi.EngineUpscale
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class StreamStatsTest {
    private val live = EngineStats(
        rttMs = 12.4f, fpsNet = 30f, fpsPresented = 60f, fpsGenerated = 0f, mbps = 24.46f, lossPct = 0.04f,
        framesDropped = 1234uL, assemblyMs = 2.25f, decodeMs = 3.0f, glassMs = 1.0f, framegenBehind = false,
        framesLostNetwork = 1000uL, framesLate = 200uL, framesDroppedDisplay = 34uL,
    )

    private fun readout(s: EngineStats) = Readout(s, Locale.US)

    @Test
    fun `before the first report everything is a dash and the bar is empty`() {
        val r = readout(ZERO_STATS)
        assertEquals(listOf("–", "–", "–"), r.headlines.map { it.value })
        assertEquals(listOf("–", "–", "–"), r.stages.map { it.text })
        assertEquals(listOf("–", "–", "–", "–", "–", "–", "–"), r.rows.map { it.second })
        assertTrue(r.shares.isEmpty())
    }

    @Test
    fun `the controller row shows only when a pad can say its charge`() {
        assertEquals(null, Readout(live, Locale.US).rows.firstOrNull { it.first == "Controller" })
        assertEquals("64%", Readout(live, Locale.US, "64%").rows.first { it.first == "Controller" }.second)
    }

    @Test
    fun `a measured stream shows the figures with their units`() {
        val r = readout(live)
        assertEquals(listOf("60", "12", "24.5"), r.headlines.map { it.value })
        assertEquals(listOf("fps", "ms", "Mbps"), r.headlines.map { it.unit })
        assertEquals(listOf("2.3 ms", "3.0 ms", "1.0 ms"), r.stages.map { it.text })
        assertEquals(
            listOf(
                "Picture" to "–", "Sent by console" to "30 fps", "Data lost" to "0.0%", "Frames not shown" to "1,234",
                "Lost on network" to "1,000", "Arrived late" to "200", "Dropped at display" to "34",
            ),
            r.rows,
        )
    }

    @Test
    fun `made smoother appears only when the engine makes frames`() {
        val rows = readout(live.copy(fpsGenerated = 30f)).rows
        assertEquals("Made smoother" to "30 fps", rows[2])
        assertEquals(8, rows.size)
    }

    @Test
    fun `sharpened appears only while the picture is upscaled, with its GPU time once known`() {
        assertEquals(7, readout(live.copy(upscale = EngineUpscale(on = false, failed = true, unfit = false, gpuUs = null))).rows.size)
        assertEquals("Sharpened" to "On", readout(live.copy(upscale = EngineUpscale(on = true, failed = false, unfit = false, gpuUs = null))).rows[2])
        assertEquals("Sharpened" to "0.62 ms GPU", readout(live.copy(upscale = EngineUpscale(on = true, failed = false, unfit = false, gpuUs = 620u))).rows[2])
    }

    @Test
    fun `an unknown round trip is a dash while the rest shows`() {
        val r = readout(live.copy(rttMs = 0f))
        assertEquals(listOf("60", "–", "24.5"), r.headlines.map { it.value })
    }

    @Test
    fun `an infinite round trip is a dash, not a number`() {
        assertEquals("–", readout(live.copy(rttMs = Float.POSITIVE_INFINITY)).headlines[1].value)
    }

    @Test
    fun `a data rate, loss or stage that is not a finite number is a dash and leaves the bar empty`() {
        val r = readout(live.copy(mbps = Float.NaN, lossPct = Float.POSITIVE_INFINITY, decodeMs = Float.NaN))
        assertEquals("–", r.headlines[2].value)
        assertEquals("Data lost" to "–", r.rows[2])
        assertEquals(listOf("2.3 ms", "–", "1.0 ms"), r.stages.map { it.text })
        assertTrue(r.shares.isEmpty())
    }

    @Test
    fun `stage shares add up to the whole bar`() {
        assertEquals(1f, readout(live).shares.sum(), 0.0001f)
    }

    @Test
    fun `numbers follow the device language`() {
        val r = Readout(live, Locale.GERMANY)
        assertEquals("24,5", r.headlines[2].value)
        assertEquals("1.234", r.rows.first { it.first == "Frames not shown" }.second)
        assertEquals("1.000", r.rows.first { it.first == "Lost on network" }.second)
    }

    @Test
    fun `a rate that is not a number reads as zero`() {
        val s = EngineStats(
            rttMs = 1f, fpsNet = Float.POSITIVE_INFINITY, fpsPresented = Float.NaN, fpsGenerated = Float.NEGATIVE_INFINITY,
            mbps = 1f, lossPct = 0f, framesDropped = 0uL, assemblyMs = 0f, decodeMs = 0f, glassMs = 0f, framegenBehind = false,
        )
        assertEquals(0, s.fps)
        assertEquals(0, s.fpsNetInt)
        assertEquals(0, s.fpsGeneratedInt)
        assertFalse(s.measured)
    }

    @Test
    fun `the table follows the Mac's order, with the picture first and the clock last`() {
        val rows = Readout(live, Locale.US, controller = "64%, charging", picture = "1920 × 1080 · H.265", playingFor = "1:30").rows
        assertEquals(
            listOf(
                "Picture", "Sent by console", "Data lost", "Frames not shown", "Lost on network", "Arrived late",
                "Dropped at display", "Controller", "Playing for",
            ),
            rows.map { it.first },
        )
        assertEquals("1920 × 1080 · H.265", rows.first().second)
        assertEquals("1:30", rows.last().second)
    }

    @Test
    fun `the clock reads like the Mac's timer`() {
        assertEquals("0:00", playingFor(0))
        assertEquals("0:05", playingFor(5_999))
        assertEquals("1:30", playingFor(90_000))
        assertEquals("1:02:03", playingFor(3_723_000))
    }

    @Test
    fun `the charge is a percentage, with charging after it`() {
        assertEquals("64%", chargeWords(0.64f, charging = false, Locale.US))
        assertEquals("100%, charging", chargeWords(1f, charging = true, Locale.US))
    }
}
