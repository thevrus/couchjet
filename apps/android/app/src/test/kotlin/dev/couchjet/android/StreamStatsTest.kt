package dev.couchjet.android

import java.util.Locale
import uniffi.rp_ffi.EngineFix
import uniffi.rp_ffi.EngineGrade
import uniffi.rp_ffi.EngineStats
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class StreamStatsTest {
    private val live = StreamStats(
        rttMs = 12.4, fps = 60, mbps = 24.46, fpsNet = 30, fpsGenerated = 0, lossPct = 0.04,
        framesDropped = 1234, framesLostNetwork = 1000, framesLate = 200, framesDroppedDisplay = 34, receiveMs = 2.25, decodeMs = 3.0, displayMs = 1.0,
    )

    private fun readout(s: StreamStats) = Readout(s, Locale.US)

    @Test
    fun `before the first report everything is a dash and the bar is empty`() {
        val r = readout(StreamStats())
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
        val rows = readout(live.copy(fpsGenerated = 30)).rows
        assertEquals("Made smoother" to "30 fps", rows[2])
        assertEquals(8, rows.size)
    }

    @Test
    fun `sharpened appears only while the picture is upscaled, with its GPU time once known`() {
        assertEquals(7, readout(live.copy(upscale = UpscaleStatus(failed = true))).rows.size)
        assertEquals("Sharpened" to "On", readout(live.copy(upscale = UpscaleStatus(on = true))).rows[2])
        assertEquals("Sharpened" to "0.62 ms GPU", readout(live.copy(upscale = UpscaleStatus(on = true, gpuUs = 620))).rows[2])
    }

    @Test
    fun `the packed upscale status unpacks as the engine packs it`() {
        assertEquals(UpscaleStatus(), UpscaleStatus.of(0))
        assertEquals(UpscaleStatus(on = true), UpscaleStatus.of(1L shl 63))
        assertEquals(UpscaleStatus(failed = true, gpuUs = 1200), UpscaleStatus.of(1L shl 62 or 1201))
        assertEquals(UpscaleStatus(on = true, gpuUs = 0), UpscaleStatus.of(1L shl 63 or 1))
        assertEquals(UpscaleStatus(failed = true, unfit = true), UpscaleStatus.of(1L shl 62 or (1L shl 61)))
    }

    @Test
    fun `an unknown round trip is a dash while the rest shows`() {
        val r = readout(live.copy(rttMs = 0.0))
        assertEquals(listOf("60", "–", "24.5"), r.headlines.map { it.value })
    }

    @Test
    fun `an infinite round trip is a dash, not a number`() {
        assertEquals("–", readout(live.copy(rttMs = Double.POSITIVE_INFINITY)).headlines[1].value)
    }

    @Test
    fun `a data rate, loss or stage that is not a finite number is a dash and leaves the bar empty`() {
        val r = readout(live.copy(mbps = Double.NaN, lossPct = Double.POSITIVE_INFINITY, decodeMs = Double.NaN))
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
    fun `each engine field lands in its own stats field`() {
        val s = StreamStats.of(
            EngineStats(
                rttMs = 11f, fpsNet = 22f, fpsPresented = 33f, fpsGenerated = 44f, mbps = 55f, lossPct = 6.5f,
                framesDropped = 77uL, assemblyMs = 8.5f, decodeMs = 9.5f, glassMs = 10.5f, framegenBehind = false,
                framesLostNetwork = 12uL, framesLate = 13uL, framesDroppedDisplay = 52uL,
            ),
        )
        assertEquals(StreamStats(
            rttMs = 11.0, fps = 33, mbps = 55.0, fpsNet = 22, fpsGenerated = 44, lossPct = 6.5,
            framesDropped = 77, framesLostNetwork = 12, framesLate = 13, framesDroppedDisplay = 52, receiveMs = 8.5, decodeMs = 9.5, displayMs = 10.5,
        ), s)
    }

    @Test
    fun `a rate that is not a number reads as zero`() {
        val s = StreamStats.of(
            EngineStats(
                rttMs = 1f, fpsNet = Float.POSITIVE_INFINITY, fpsPresented = Float.NaN, fpsGenerated = Float.NEGATIVE_INFINITY,
                mbps = 1f, lossPct = 0f, framesDropped = 0uL, assemblyMs = 0f, decodeMs = 0f, glassMs = 0f, framegenBehind = false,
            ),
        )
        assertEquals(0, s.fps)
        assertEquals(0, s.fpsNet)
        assertEquals(0, s.fpsGenerated)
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
    fun `the picture is worded as on the Mac`() {
        assertEquals("1920 × 1080 · H.265", pictureSummary(1920, 1080, hevc = true, hdr = false))
        assertEquals("1280 × 720 · H.264 · HDR", pictureSummary(1280, 720, hevc = false, hdr = true))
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

    @Test
    fun `the connection line is the engine's advice when it has something to say`() {
        val great = NetVerdict(EngineGrade.GREAT, EngineFix.NONE, "Great: Wi-Fi, 5 ms")
        assertEquals("Good", connectionStatus(null, 12.0))
        assertEquals("Excellent", connectionStatus(null, 4.0))
        assertEquals("Great: Wi-Fi, 5 ms", connectionStatus(great, 5.0))
        assertEquals("Good", connectionStatus(great, 14.0))
        val vpn = NetVerdict(EngineGrade.GREAT, EngineFix.TURN_OFF_VPN, "Turn off your VPN")
        assertEquals("Turn off your VPN", connectionStatus(vpn, 14.0))
        val ok = NetVerdict(EngineGrade.OK, EngineFix.USE_CABLE, "Good: Wi-Fi, 14 ms")
        assertEquals("Good: Wi-Fi, 14 ms", connectionStatus(ok, 14.0))
    }

    @Test
    fun `only a poor link or a VPN earns a notice, and only lost data or jitter suggests the light picture`() {
        assertEquals(null, netNotice(NetVerdict(EngineGrade.OK, EngineFix.USE_CABLE, "x"), Quality.Auto))
        assertEquals("Busy.", netNotice(NetVerdict(EngineGrade.POOR, EngineFix.SLOW_NETWORK, "Busy."), Quality.Auto))
        assertEquals(
            "Busy. Or set Picture to Smoothest on slow Wi-Fi.",
            netNotice(NetVerdict(EngineGrade.POOR, EngineFix.WIFI_BUSY, "Busy."), Quality.Sharp),
        )
        assertEquals("Busy.", netNotice(NetVerdict(EngineGrade.POOR, EngineFix.UNEVEN, "Busy."), Quality.Light))
        assertEquals("VPN.", netNotice(NetVerdict(EngineGrade.GREAT, EngineFix.TURN_OFF_VPN, "VPN."), Quality.Auto))
    }
}
