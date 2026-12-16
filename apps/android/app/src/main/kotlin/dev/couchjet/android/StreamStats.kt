package dev.couchjet.android

import java.text.NumberFormat
import java.util.Locale
import kotlin.math.roundToInt
import uniffi.rp_ffi.EngineStats

/** Frames that reach the screen per second, as the readout shows it. */
val EngineStats.fps: Int get() = if (fpsPresented.isFinite()) fpsPresented.roundToInt() else 0

/** Frames arriving from the console per second. */
val EngineStats.fpsNetInt: Int get() = if (fpsNet.isFinite()) fpsNet.roundToInt() else 0

/** Of [fps], the frames made between real ones (smoother motion); 0 when it is off. */
val EngineStats.fpsGeneratedInt: Int get() = if (fpsGenerated.isFinite()) fpsGenerated.roundToInt() else 0

/** Collecting a frame's packets, in ms (the engine's `assemblyMs`). */
val EngineStats.receiveMs: Double get() = assemblyMs.toDouble()

/** Decoded to on screen, in ms (the engine's `glassMs`). */
val EngineStats.displayMs: Double get() = glassMs.toDouble()

/** Whether a report has landed: a dash stands in until then, so a zero never passes for a reading. */
val EngineStats.measured: Boolean get() = fps > 0 && rttMs.isFinite()

/** No stream yet: every counter and rate at zero. */
val ZERO_STATS = EngineStats(
    rttMs = 0f, fpsNet = 0f, fpsPresented = 0f, fpsGenerated = 0f, mbps = 0f, lossPct = 0f,
    framesDropped = 0uL, assemblyMs = 0f, decodeMs = 0f, glassMs = 0f, framegenBehind = false,
)

/** One of the three figures worth reading from the couch. */
data class Headline(val label: String, val value: String, val unit: String)

/** One of the three stages of a frame. */
data class Stage(val name: String, val ms: Double, val text: String)

/** The readout as words, in the Mac and iPad app's wording. Pure, so the "measured" rules can be tested. */
class Readout(
    private val s: EngineStats,
    private val locale: Locale = Locale.getDefault(),
    /** The controller's charge as words ("64%, charging"), when a pad is connected and can say. */
    private val controller: String? = null,
    /** The picture summary once the console has said; a dash before. */
    private val picture: String? = null,
    /** [playingFor] of the time since the game first showed; the row is left out before that. */
    private val playingFor: String? = null,
) {
    /** A figure once measured, with [unit] after it; a dash before that, or when it isn't a finite number. */
    private fun figure(v: Double, places: Int, unit: String = "") =
        if (s.measured && v.isFinite()) String.format(locale, "%.${places}f", v) + unit else DASH

    /** A frame count once measured, in the device's digits; a dash before. */
    private fun count(n: ULong) = if (s.measured) NumberFormat.getIntegerInstance(locale).format(n.toLong()) else DASH

    val headlines: List<Headline>
        get() = listOf(
            Headline("Frame rate", if (s.fps > 0) s.fps.toString() else DASH, "fps"),
            Headline("Delay", if (s.rttMs.isFinite() && s.rttMs > 0) String.format(locale, "%.0f", s.rttMs) else DASH, "ms"),
            Headline("Data", figure(s.mbps.toDouble(), 1), "Mbps"),
        )

    /** Receive, Prepare, Display. No total: time spent waiting for the decoder isn't measured, so a sum would read low exactly when things lag. */
    val stages: List<Stage>
        get() = listOf("Receive" to s.receiveMs, "Prepare" to s.decodeMs.toDouble(), "Display" to s.displayMs)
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
            add("Sent by console" to if (s.measured) "${s.fpsNetInt} fps" else DASH)
            if (s.measured && s.fpsGeneratedInt > 0) add("Made smoother" to "${s.fpsGeneratedInt} fps")
            if (s.upscale?.on == true) add("Sharpened" to (s.upscale?.gpuUs?.let { figure(it.toDouble() / 1000.0, 2, " ms GPU") } ?: "On"))
            add("Data lost" to figure(s.lossPct.toDouble(), 1, "%"))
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
