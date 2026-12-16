package dev.couchjet.android

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import java.io.File
import java.time.Instant
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.rp_ffi.EngineEvent
import uniffi.rp_ffi.PanicRecord
import uniffi.rp_ffi.keepPanics
import uniffi.rp_ffi.lastPanic

/**
 * What Settings › Help › Copy report puts on the clipboard: the app and system versions, the
 * picture asked for, the last stream's connection check and final minute of log lines, and the
 * last crash. Kept on this phone only: the log in memory (a new stream replaces the last one),
 * crashes in files under the app's own storage. The console's name, id and address and anything
 * that looks like an address or a key are left out when the report is written. Mirrors the Mac
 * and iPad's DiagnosticsReport.swift and LastCrash.swift.
 */
class DiagnosticsLog {
    data class Session(
        val id: UUID,
        val startedMs: Long,
        val overInternet: Boolean,
        val asked: String,
        /** The console's name, id and address: never written, and cut from every line. */
        val secrets: List<String>,
        var picture: String? = null,
        var netCheck: String? = null,
        /** `null` while the stream runs. */
        var ending: String? = null,
    )

    data class Entry(val atMs: Long, val line: String)

    var session: Session? = null
        private set
    val entries = ArrayDeque<Entry>()

    /** Starts a new report and returns its id, which every later call passes back. */
    @Synchronized
    fun begin(asked: String, overInternet: Boolean, secrets: List<String>, nowMs: Long = System.currentTimeMillis()): UUID {
        val id = UUID.randomUUID()
        session = Session(id, nowMs, overInternet, asked, secrets)
        entries.clear()
        return id
    }

    @Synchronized
    fun note(id: UUID, line: String, nowMs: Long = System.currentTimeMillis()) {
        if (session?.id != id) return
        entries.addLast(Entry(nowMs, line))
        while (entries.first().atMs < nowMs - WINDOW_MS || entries.size > LIMIT) entries.removeFirst()
    }

    /** The engine event as the report keeps it; a stopped game's late events don't count. */
    @Synchronized
    fun event(id: UUID, event: EngineEvent) {
        val s = session?.takeIf { it.id == id } ?: return
        when (event) {
            EngineEvent.Waking -> note(id, "waking the console")
            EngineEvent.AskingPsn -> note(id, "asking PlayStation Network")
            EngineEvent.FindingPath -> note(id, "finding a path")
            is EngineEvent.PathFound -> note(id, if (event.sameNetwork) "path found on the home network" else "path found over the internet")
            EngineEvent.Connecting -> note(id, "connecting")
            is EngineEvent.Streaming -> {
                val picture = "${event.width} × ${event.height} · ${if (event.hevc) "H.265" else "H.264"}${if (event.hdr) " · HDR" else ""}"
                s.picture = picture
                note(id, "streaming $picture")
            }
            EngineEvent.Reconnecting -> note(id, "reconnecting")
            is EngineEvent.PasscodeNeeded -> note(id, "passcode needed wrong=${event.wrong}")
            is EngineEvent.Stats -> with(event.stats) {
                note(
                    id,
                    "stats fps_presented=$fpsPresented fps_net=$fpsNet fps_generated=$fpsGenerated " +
                        "dropped=$framesDropped lost_net=$framesLostNetwork late=$framesLate dropped_display=$framesDroppedDisplay " +
                        "glass_ms=$glassMs decode_ms=$decodeMs assembly_ms=$assemblyMs " +
                        "rtt_ms=$rttMs mbps=$mbps loss_pct=$lossPct framegen_behind=$framegenBehind",
                )
            }
            is EngineEvent.NetCheck -> with(event.check) {
                val measured = "rtt_ms=${rttMs ?: "none"} mtu=$mtu loss_pct=$lossPct jitter_ms=$jitterMs"
                s.netCheck = "$advice ($measured)"
                note(id, "net check: $advice $measured")
            }
            is EngineEvent.Diagnostics -> event.lines.forEach { note(id, it) }
            is EngineEvent.Rumble, is EngineEvent.Triggers -> {}
            is EngineEvent.Ended -> end(id, event.failure?.toString() ?: "stopped")
        }
    }

    @Synchronized
    fun end(id: UUID, how: String) {
        val s = session?.takeIf { it.id == id } ?: return
        s.ending = how
        note(id, "ended: $how")
    }

    /** A copy to write the report from, off the engine's thread. */
    @Synchronized
    fun snapshot(): Pair<Session?, List<Entry>> = session?.copy() to entries.toList()

    companion object {
        /** How much of the stream's end is kept, before its newest line. */
        const val WINDOW_MS = 60_000L
        /** Three engine lines and one stats line a second fit four times over. */
        const val LIMIT = 1000
    }
}

object Diagnostics {
    val log = DiagnosticsLog()

    /** This phone's side of the report, read when the report is made. */
    data class Device(val app: String, val system: String, val hardware: String)

    /**
     * [crash]: the last crash on record ([LastCrash.section]), if any. [known]: the saved
     * consoles' names, ids and addresses, cut from every line like the last game's.
     */
    fun text(log: DiagnosticsLog, device: Device, crash: String? = null, known: List<String> = emptyList()): String {
        val (session, entries) = log.snapshot()
        val redact = Redactor(session?.secrets.orEmpty() + known)
        val out = mutableListOf(
            "Couchjet report",
            "App: ${device.app}",
            "System: ${device.system}, ${device.hardware}",
            "",
        )
        if (session != null) {
            out += listOf(
                "Last game",
                "Route: ${if (session.overInternet) "over the internet" else "home network"}",
                "Asked for: ${session.asked}",
                "Picture: ${session.picture ?: "never started"}",
                "Connection check: ${session.netCheck?.let(redact) ?: "not measured"}",
                "Ended: ${session.ending?.let(redact) ?: "still playing"}",
                "",
                "Log, last ${DiagnosticsLog.WINDOW_MS / 1000} seconds (time since the game started)",
            )
            out += entries.map { "%7.1fs ".format(java.util.Locale.US, (it.atMs - session.startedMs) / 1000.0) + redact(it.line) }
            if (entries.isEmpty()) out += "(empty)"
        } else {
            out += "No game has been played since Couchjet was opened."
        }
        if (crash != null) out += listOf("", "Last crash") + crash.split("\n").map(redact)
        if (session != null || crash != null) out += listOf("", "Left out: the console's name and id, network addresses and keys.")
        return out.joinToString("\n")
    }

    /**
     * Cuts the given words, network addresses (IPv4, IPv6, MAC) and long hex runs (keys, ids)
     * from a line. Engine lines shouldn't carry any; this is the second lock on the door.
     */
    fun redact(line: String, secrets: List<String>): String = Redactor(secrets)(line)

    /** [redact] for a whole report: its patterns are compiled once, not once per line. */
    class Redactor(secrets: List<String>) : (String) -> String {
        private val rules: List<Pair<Regex, String>> = run {
            // Longest first, so a name that contains the address is cut whole. Whole words only: a
            // console named "Net" must not eat `fps_net`.
            val words = secrets.filter { it.length >= 3 }.distinct().sortedByDescending { it.length }
            val console = if (words.isEmpty()) null else Regex(
                "(?<![A-Za-z0-9_])(?:" + words.joinToString("|") { Regex.escape(it) } + ")(?![A-Za-z0-9_])",
                RegexOption.IGNORE_CASE,
            ) to "<console>"
            listOfNotNull(console) + FIXED
        }

        override fun invoke(line: String): String = rules.fold(line) { text, (regex, with) -> regex.replace(text, with) }

        private companion object {
            const val HEX = "[0-9A-Fa-f]{1,4}"
            val FIXED = listOf(
                // A home folder names its owner.
                Regex("""(/Users|/home)/[^/\s]+""") to "$1/<user>",
                // An app container's id is this device's own.
                Regex("/[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}") to "/<id>",
                Regex("""\b\d{1,3}(?:\.\d{1,3}){3}\b""") to "<address>",
                // IPv6 and MAC: four or more groups, or any form with "::".
                Regex("(?<![0-9A-Za-z:])(?:(?:$HEX:){3,7}$HEX|(?:$HEX:)*(?:$HEX)?::(?:$HEX:)*(?:$HEX)?)(?![0-9A-Za-z:])") to "<address>",
                Regex("(?<![0-9A-Fa-f])[0-9A-Fa-f]{16,}(?![0-9A-Fa-f])") to "<key>",
            )
        }
    }

    /** Builds the report (file reads, the system's exit records) off the main thread. */
    suspend fun copy(context: Context) {
        val device = Device(
            app = "${BuildConfig.VERSION_NAME} (${BuildConfig.VERSION_CODE}) on Android",
            system = "Android ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})",
            hardware = "${Build.MANUFACTURER} ${Build.MODEL}",
        )
        val report = withContext(Dispatchers.IO) {
            text(log, device, LastCrash.section(context),
                Library.savedSecrets(context) + listOfNotNull(Pairing.accountId(context), Pairing.onlineId(context)))
        }
        context.getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newPlainText("Couchjet report", report))
    }
}

/**
 * The last crash, kept on this phone for the report: the engine's panic message (rp-ffi
 * `keepPanics`), the Kotlin stack of an uncaught exception, and the system's record of how the
 * app last died (ApplicationExitInfo). Nothing is sent anywhere.
 */
object LastCrash {
    /** The oldest crash still worth a report. */
    const val KEEP_MS = 30L * 86_400_000

    private fun folder(context: Context) = File(context.filesDir, "crash").apply { mkdirs() }

    /** From `Application.onCreate`, once per process. */
    fun start(context: Context) {
        val folder = folder(context)
        runCatching { keepPanics(File(folder, "panic.txt").path) }
        val previous = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { thread, error ->
            runCatching { File(folder, "kotlin.txt").writeText(kotlinText(thread.name, error, System.currentTimeMillis())) }
            previous?.uncaughtException(thread, error)
        }
    }

    fun section(context: Context, nowMs: Long = System.currentTimeMillis()): String? {
        val folder = folder(context)
        fun recent(name: String) = File(folder, name).takeIf { it.exists() && nowMs - it.lastModified() < KEEP_MS }?.readText()
        fun recentFile(name: String) = File(folder, name).exists() && nowMs - File(folder, name).lastModified() < KEEP_MS
        val exit = context.getSystemService(ActivityManager::class.java)
            .getHistoricalProcessExitReasons(context.packageName, 0, 5)
            .firstOrNull { it.reason in crashReasons && nowMs - it.timestamp < KEEP_MS }
            ?.let { exitText(it.reason, it.timestamp, it.description) }
        // The engine panic is read back through rp-ffi; the file's age still decides "recent".
        return text(if (recentFile("panic.txt")) lastPanic() else null, recent("kotlin.txt"), exit)
    }

    fun text(panic: PanicRecord?, kotlin: String?, exit: String?): String? =
        listOfNotNull(panic?.let(::panicText), kotlin, exit)
            .map { it.trim() }.filter { it.isNotEmpty() }.takeIf { it.isNotEmpty() }?.joinToString("\n\n")

    /** The engine's last panic as two lines. `at` 0 means the file carried no time. */
    fun panicText(panic: PanicRecord): String {
        val time = if (panic.at > 0uL) Instant.ofEpochSecond(panic.at.toLong()).toString() else "unknown time"
        val thread = panic.thread.takeIf { it.isNotEmpty() } ?: "unknown"
        val location = panic.location.takeIf { it.isNotEmpty() } ?: "unknown"
        val message = panic.message.takeIf { it.isNotEmpty() } ?: "(no message)"
        return "Engine panicked, $time, thread $thread at $location\n  $message"
    }

    /** The first frames, then each "Caused by" with a few of its own: the root cause is often last. */
    fun kotlinText(thread: String, error: Throwable, atMs: Long): String {
        val lines = error.stackTraceToString().lines().map { it.trim() }.filter { it.isNotEmpty() }
        val keep = lines.indices.filter { i ->
            i < 20 || lines.subList(maxOf(0, i - 4), i + 1).any { it.startsWith("Caused by:") }
        }.take(80)
        return "App stopped, ${Instant.ofEpochMilli(atMs)}, thread $thread\n" + keep.joinToString("\n") { "  " + lines[it] }
    }

    private val crashReasons = setOf(
        ApplicationExitInfo.REASON_CRASH, ApplicationExitInfo.REASON_CRASH_NATIVE, ApplicationExitInfo.REASON_ANR,
    )

    fun exitText(reason: Int, atMs: Long, description: String?): String {
        val what = when (reason) {
            ApplicationExitInfo.REASON_CRASH_NATIVE -> "native crash"
            ApplicationExitInfo.REASON_ANR -> "stopped responding"
            else -> "crash"
        }
        return "System record, ${Instant.ofEpochMilli(atMs)}: $what" + (description?.let { "\n  $it" } ?: "")
    }
}
