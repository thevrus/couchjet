package dev.couchjet.android

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import uniffi.rp_ffi.EngineEvent
import uniffi.rp_ffi.EngineFix
import uniffi.rp_ffi.EngineGrade

/**
 * One game, added up from the engine's 1 Hz stats: how long it ran, the average delay, the
 * frames dropped and the likely cause. The Mac and iPad app's `SessionSummary`, same words.
 */
class SessionSummary {
    /** Seconds of picture: stats reports with frames on screen. */
    var seconds = 0
        private set
    var framesDropped = 0L
        private set
    /** Of [framesDropped], the frames lost on the network. The rest were dropped on this device. */
    var framesLostNetwork = 0L
        private set
    /** Seconds where the network lost enough data to show (at or above [LOSSY_PCT]). */
    var lossySeconds = 0
        private set
    var reconnects = 0
        private set
    /** The engine's verdict on the link, the worst one when a reconnect measured again. */
    var netCheck: NetVerdict? = null
        private set
    private var delaySumMs = 0.0
    private var delaySamples = 0
    /** [StreamStats.framesDropped] counts from each stream's start; a reconnect starts it again from zero. */
    private var droppedBefore = 0L
    private var droppedNow = 0L
    private var lostBefore = 0L
    private var lostNow = 0L

    /**
     * Feeds one engine event. [streaming] is whether the picture was up when it came, and
     * [changingPicture] whether a Picture change is restarting the stream on purpose.
     */
    fun on(event: EngineEvent, streaming: Boolean, changingPicture: Boolean) {
        when (event) {
            is EngineEvent.Stats -> if (streaming) add(StreamStats.of(event.stats))
            is EngineEvent.NetCheck -> measured(NetVerdict(event.check.grade, event.check.fix, event.check.advice))
            EngineEvent.Reconnecting -> restarted(linkDropped = streaming && !changingPicture)
            else -> {}
        }
    }

    /** A new stream inside the same game: its drop counter starts again from zero. A Picture change is no reconnect. */
    fun restarted(linkDropped: Boolean) {
        droppedBefore += droppedNow
        droppedNow = 0
        lostBefore += lostNow
        lostNow = 0
        if (linkDropped) reconnects++
    }

    fun add(s: StreamStats) {
        if (s.fps <= 0) return
        seconds++
        if (s.rttMs.isFinite() && s.rttMs > 0) {
            delaySumMs += s.rttMs
            delaySamples++
        }
        if (s.lossPct >= LOSSY_PCT) lossySeconds++
        if (s.framesDropped < droppedNow) droppedBefore += droppedNow
        droppedNow = s.framesDropped
        framesDropped = droppedBefore + droppedNow
        if (s.framesLostNetwork < lostNow) lostBefore += lostNow
        lostNow = s.framesLostNetwork
        framesLostNetwork = lostBefore + lostNow
    }

    fun measured(check: NetVerdict) {
        val now = netCheck
        if (now == null || rank(check.grade) > rank(now.grade)) netCheck = check
    }

    val isWorthShowing: Boolean get() = seconds >= MINIMUM_SECONDS

    val averageDelayMs: Double? get() = if (delaySamples > 0) delaySumMs / delaySamples else null

    /** "42 min · 31 ms average delay · 12 frames dropped" */
    val line: String
        get() = buildList {
            add(duration(seconds))
            averageDelayMs?.let { add("${Math.round(it)} ms average delay") }
            add(
                when (framesDropped) {
                    0L -> "no frames dropped"
                    1L -> "1 frame dropped"
                    else -> "%,d frames dropped".format(framesDropped)
                },
            )
            if (reconnects > 0) add(if (reconnects == 1) "1 reconnect" else "$reconnects reconnects")
        }.joinToString(" · ")

    /** The likely cause of a rough game in one sentence, null when it went well. */
    val cause: String?
        get() {
            val lossy = lossySeconds >= maxOf(3, seconds / 20)
            // At most one dropped frame a minute goes unnoticed.
            val dropping = framesDropped > seconds / 60
            if (!dropping && !lossy && reconnects == 0) return null
            netCheck?.let { if (it.fix != EngineFix.NONE && it.fix != EngineFix.USE_CABLE) return it.advice }
            if (lossy) return "Data was lost on the way, so the network is the likely cause."
            if (reconnects > 0) return "The connection dropped, so the network is the likely cause."
            // Low loss can still cost whole frames: FEC could not rebuild them, or they never came.
            if (framesLostNetwork > 0) return "Frames were lost on the way, so the network is the likely cause."
            return "The network kept up, so the frames were dropped on this device."
        }

    companion object {
        /** Loss below this is noise that FEC covers. */
        const val LOSSY_PCT = 2.0
        /** Shorter games say too little to sum up. */
        const val MINIMUM_SECONDS = 10

        private fun rank(grade: EngineGrade) = when (grade) {
            EngineGrade.GREAT -> 0
            EngineGrade.OK -> 1
            EngineGrade.POOR -> 2
        }

        private fun duration(seconds: Int): String {
            if (seconds < 60) return "$seconds s"
            val minutes = seconds / 60
            if (minutes < 60) return "$minutes min"
            return if (minutes % 60 == 0) "${minutes / 60} h" else "${minutes / 60} h ${minutes % 60} min"
        }
    }
}

/**
 * Each console's last game in this run of the app, for its page on Home. Not kept between
 * launches, as on the Mac. Main thread only.
 */
object LastGames {
    private val state = MutableStateFlow<Map<String, SessionSummary>>(emptyMap())
    val games: StateFlow<Map<String, SessionSummary>> = state.asStateFlow()

    fun remember(consoleId: String, game: SessionSummary) {
        if (game.isWorthShowing) state.update { it + (consoleId to game) }
    }

    fun forget(consoleId: String) {
        state.update { it - consoleId }
    }
}
