package dev.couchjet.android

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

/**
 * The game open in [StreamActivity], as the Mac's `Library.liveStream`: which console, and
 * whether its picture is up yet. [owner] tells one stream screen's session from another's.
 */
data class LiveSession(val consoleId: String, val playing: Boolean, val owner: Int)

/**
 * The one session open in this process. The stream screen is an activity of its own, so it
 * reports here and Home reads it: the console's status says "Connecting…" or "Playing now"
 * while a game is open, as on the Mac. Main thread only.
 */
object Live {
    private val state = MutableStateFlow<LiveSession?>(null)
    val session: StateFlow<LiveSession?> = state.asStateFlow()

    private var owners = 0

    /** A token for one stream screen, to pass to the calls below. */
    fun newOwner(): Int = ++owners

    fun connecting(owner: Int, consoleId: String) {
        state.value = LiveSession(consoleId, playing = false, owner = owner)
    }

    fun playing(owner: Int, consoleId: String) {
        state.value = LiveSession(consoleId, playing = true, owner = owner)
    }

    /** The stream stopped. Only its own: a newer screen's session stays. */
    fun ended(owner: Int) {
        state.update { if (it?.owner == owner) null else it }
    }
}

/** What Home's status says for [consoleId] while a game is open for it; null when none is. The Mac's words. */
fun liveStatus(live: LiveSession?, consoleId: String): String? =
    live?.takeIf { it.consoleId == consoleId }?.let { if (it.playing) "Playing now" else "Connecting…" }
