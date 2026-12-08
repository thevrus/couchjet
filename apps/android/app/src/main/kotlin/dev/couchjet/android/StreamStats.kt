package dev.couchjet.android

import java.text.NumberFormat
import java.util.Locale
import kotlin.math.roundToInt
import uniffi.rp_ffi.EngineFix
import uniffi.rp_ffi.EngineGrade
import uniffi.rp_ffi.EngineStats

/** What the engine measured over the last second, as the stream readout shows it. */
data class StreamStats(
    /** The engine reports an unknown round trip as 0. */
    val rttMs: Double = 0.0,
    /** Frames that reach the screen per second. */
    val fps: Int = 0,
    val mbps: Double = 0.0,
    /** Frames arriving from the console per second. */
    val fpsNet: Int = 0,
    /** Of [fps], the frames made between real ones (smoother motion); 0 when it is off. */
    val fpsGenerated: Int = 0,
    val lossPct: Double = 0.0,
    /** Since the stream started: the sum of the three causes below. */
    val framesDropped: Long = 0,
    /** Of [framesDropped]: never fully arrived, or held back because they predict from one that didn't. */
    val framesLostNetwork: Long = 0,
    /** Of [framesDropped]: replaced by a newer frame before the display took them (frames arrived bunched). */
    val framesLate: Long = 0,
    /** Of [framesDropped]: dropped on this device (buffers, decoder, display pacing). */
    val framesDroppedDisplay: Long = 0,
    /** Per-frame averages: collecting a frame's packets, decoding it, decoded to on screen. */
    val receiveMs: Double = 0.0,
    val decodeMs: Double = 0.0,
    val displayMs: Double = 0.0,
    /** Smoother motion is held back: this device makes the extra frames too slowly. */
    val framegenBehind: Boolean = false,
    /** Sharper picture: whether it runs, and its GPU time. */
    val upscale: UpscaleStatus = UpscaleStatus(),
) {
    /** A dash stands in until the first report lands, so a zero never passes for a reading. */
    val measured: Boolean get() = fps > 0 && rttMs.isFinite()

    companion object {
        /** A rate that isn't a finite number reads as 0, which shows as a dash. */
        private fun rate(v: Float) = if (v.isFinite()) v.roundToInt() else 0

        fun of(s: EngineStats) = StreamStats(
            rttMs = s.rttMs.toDouble(),
            fps = rate(s.fpsPresented),
            mbps = s.mbps.toDouble(),
            fpsNet = rate(s.fpsNet),
            fpsGenerated = rate(s.fpsGenerated),
            lossPct = s.lossPct.toDouble(),
            framesDropped = s.framesDropped.toLong(),
            framesLostNetwork = s.framesLostNetwork.toLong(),
            framesLate = s.framesLate.toLong(),
            framesDroppedDisplay = s.framesDroppedDisplay.toLong(),
            receiveMs = s.assemblyMs.toDouble(),
            decodeMs = s.decodeMs.toDouble(),
            displayMs = s.glassMs.toDouble(),
            framegenBehind = s.framegenBehind,
        )
    }
}

/** One of the three figures worth reading from the couch. */
data class Headline(val label: String, val value: String, val unit: String)

/** One of the three stages of a frame. */
data class Stage(val name: String, val ms: Double, val text: String)

/** The readout as words, in the Mac and iPad app's wording. Pure, so the "measured" rules can be tested. */
class Readout(
    private val s: StreamStats,
    private val locale: Locale = Locale.getDefault(),
    /** The controller's charge as words ("64%, charging"), when a pad is connected and can say. */
    private val controller: String? = null,
    /** [pictureSummary] once the console has said; a dash before. */
    private val picture: String? = null,
    /** [playingFor] of the time since the game first showed; the row is left out before that. */
    private val playingFor: String? = null,
) {
    /** A figure once measured, with [unit] after it; a dash before that, or when it isn't a finite number. */
    private fun figure(v: Double, places: Int, unit: String = "") =
        if (s.measured && v.isFinite()) String.format(locale, "%.${places}f", v) + unit else DASH

    /** A frame count once measured, in the device's digits; a dash before. */
    private fun count(n: Long) = if (s.measured) NumberFormat.getIntegerInstance(locale).format(n) else DASH

    val headlines: List<Headline>
        get() = listOf(
            Headline("Frame rate", if (s.fps > 0) s.fps.toString() else DASH, "fps"),
            Headline("Delay", if (s.rttMs.isFinite() && s.rttMs > 0) String.format(locale, "%.0f", s.rttMs) else DASH, "ms"),
            Headline("Data", figure(s.mbps, 1), "Mbps"),
        )

    /** Receive, Prepare, Display. No total: time spent waiting for the decoder isn't measured, so a sum would read low exactly when things lag. */
    val stages: List<Stage>
        get() = listOf("Receive" to s.receiveMs, "Prepare" to s.decodeMs, "Display" to s.displayMs)
            .map { (name, ms) -> Stage(name, ms, figure(ms, 1, " ms")) }

    /** The share of the bar each stage takes; empty until measured, or when a stage isn't a finite number. */
    val shares: List<Float>
        get() {
            val total = stages.sumOf { it.ms }
            val ok = s.measured && total.isFinite() && total > 0 && stages.all { it.ms >= 0 }
            return if (ok) stages.map { (it.ms / total).toFloat() } else emptyList()
        }

    /** The Mac's table, in its order. "Made smoother" only shows when the engine makes extra frames, "Sharpened" while the picture is. */
    val rows: List<Pair<String, String>>
        get() = buildList {
            add("Picture" to (picture ?: DASH))
            add("Sent by console" to if (s.measured) "${s.fpsNet} fps" else DASH)
            if (s.measured && s.fpsGenerated > 0) add("Made smoother" to "${s.fpsGenerated} fps")
            if (s.upscale.on) add("Sharpened" to (s.upscale.gpuUs?.let { figure(it / 1000.0, 2, " ms GPU") } ?: "On"))
            add("Data lost" to figure(s.lossPct, 1, "%"))
            add("Frames not shown" to count(s.framesDropped))
            add("Lost on network" to count(s.framesLostNetwork))
            add("Arrived late" to count(s.framesLate))
            add("Dropped at display" to count(s.framesDroppedDisplay))
            controller?.let { add("Controller" to it) }
            playingFor?.let { add("Playing for" to it) }
        }

    companion object {
        const val DASH = "–"
    }
}

/** "1920 × 1080 · H.265 · HDR", as the Mac says what the console sends. */
fun pictureSummary(width: Int, height: Int, hevc: Boolean, hdr: Boolean): String =
    "$width × $height · ${if (hevc) "H.265" else "H.264"}" + if (hdr) " · HDR" else ""

/** A running clock like the Mac's timer text: "0:05", "12:30", "1:02:03". */
fun playingFor(elapsedMs: Long): String {
    val total = (elapsedMs.coerceAtLeast(0) / 1000)
    val h = total / 3600
    val m = (total / 60) % 60
    val s = total % 60
    return if (h > 0) String.format(Locale.ROOT, "%d:%02d:%02d", h, m, s) else String.format(Locale.ROOT, "%d:%02d", m, s)
}

/** The controller's charge as the Mac's readout words it: "64%", or "64%, charging". */
fun chargeWords(level: Float, charging: Boolean, locale: Locale = Locale.getDefault()): String =
    NumberFormat.getPercentInstance(locale).format(level.coerceIn(0f, 1f).toDouble()) + if (charging) ", charging" else ""

/** How a game reaches the console, as the Mac's game bar says it. */
enum class PlayRoute(val title: String) {
    HomeNetwork("Home network"),
    HomeNetworkThroughPsn("Home network, through PSN"),
    Internet("Internet, through PSN"),
}

/** The engine's verdict, the part the screen needs. Kept apart from the generated type so it can be tested. */
data class NetVerdict(val grade: EngineGrade, val fix: EngineFix, val advice: String)

/** The round trip in plain words, as the Mac's link quality says it. */
fun linkLabel(rttMs: Double): String = when {
    rttMs < 10 -> "Excellent"
    rttMs < 25 -> "Good"
    else -> "Fair"
}

/** The connection in one line, as the Mac's quick menu says it: the engine's advice once it has something to say. */
fun connectionStatus(check: NetVerdict?, rttMs: Double): String {
    val excellent = rttMs < 10
    if (check != null && (check.grade != EngineGrade.GREAT || check.fix == EngineFix.TURN_OFF_VPN || excellent)) return check.advice
    return linkLabel(rttMs)
}

/**
 * The notice a verdict earns over the game, or null: poor connections and a VPN in the way.
 * Fewer pixels help with lost data and jitter, not with a slow answer, so only those suggest the light picture.
 */
fun netNotice(check: NetVerdict, running: Quality): String? {
    if (check.fix != EngineFix.TURN_OFF_VPN && check.grade != EngineGrade.POOR) return null
    val suggestLight = check.fix in setOf(EngineFix.WIFI_BUSY, EngineFix.DROPPING_DATA, EngineFix.UNEVEN) && running != Quality.Light
    return check.advice + if (suggestLight) " Or set Picture to ${Quality.Light.title}." else ""
}

/** How Sharper picture is doing on the playing stream, from [NativeWindow.upscaleStatus]. */
data class UpscaleStatus(
    val on: Boolean = false,
    /** It stopped, or could not start, for the rest of this stream. */
    val failed: Boolean = false,
    /** Of those, because this device can't run it, or not fast enough: remembered until an update. */
    val unfit: Boolean = false,
    /** GPU time per picture at the 95th percentile over the last few seconds, in µs; null until known. */
    val gpuUs: Int? = null,
) {
    companion object {
        /** Bit 63: on. Bit 62: stopped. Bit 61: unfit. Low 32 bits: the GPU time in µs plus 1, or 0 while unknown. */
        fun of(packed: Long) = UpscaleStatus(
            on = packed ushr 63 != 0L,
            failed = (packed ushr 62) and 1L != 0L,
            unfit = (packed ushr 61) and 1L != 0L,
            gpuUs = (packed and 0xFFFF_FFFFL).toInt().takeIf { it != 0 }?.minus(1),
        )
    }
}
