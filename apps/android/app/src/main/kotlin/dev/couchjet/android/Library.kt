package dev.couchjet.android

import android.content.Context
import android.content.SharedPreferences
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.wifi.WifiManager
import android.os.Build
import android.os.SystemClock
import android.net.wifi.WifiInfo
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.io.File
import java.net.Inet4Address
import java.net.InetAddress
import java.nio.ByteBuffer
import java.security.MessageDigest
import java.text.Normalizer
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import org.json.JSONArray
import org.json.JSONObject
import uniffi.rp_ffi.FoundConsole
import uniffi.rp_ffi.PsnException
import uniffi.rp_ffi.PsnLinkedConsole
import uniffi.rp_ffi.psnConsoles
import uniffi.rp_ffi.consoleKeys
import uniffi.rp_ffi.discoverConsoles
import uniffi.rp_ffi.probeConsole

enum class ConsoleState { Ready, Resting, Unreachable }

data class Console(
    /** The host id when discovery gave one, else `manual-<address>`. */
    val id: String,
    val hostId: String?,
    val name: String,
    val address: String,
    val state: ConsoleState,
    val runningApp: String? = null,
    val isPaired: Boolean = false,
    val isPs5: Boolean = true,
    /**
     * The signed-in account's entry for this console, when it has one. Set by the library after
     * each search, never saved: its id names the console to PSN, so it stays in memory only.
     */
    val internet: PsnLinkedConsole? = null,
) {
    /** Known only from the account: it has never answered on a network this device was on. */
    val isInternetOnly: Boolean get() = id.startsWith(INTERNET_PREFIX)

    /** It didn't answer on this network and the account can reach it: Play goes through PSN. */
    val playsOverInternet: Boolean get() = internet != null && state == ConsoleState.Unreachable

    /** The account says Remote Play is off on it: nothing plays until it is turned on at the console. */
    val remotePlayIsOff: Boolean get() = playsOverInternet && internet?.remotePlay == false

    /**
     * Setup can go through the PlayStation account instead of a code from the TV: a PS5 not set up
     * here that the account lists with Remote Play on. [internet] is filled only after PSN listed
     * the account's consoles, which needs the sign-in kept on this device. A console set up
     * already is set up again with a code: account setup never replaces keys. As on the Mac.
     */
    val canPairThroughAccount: Boolean get() = !isPaired && isPs5 && internet?.remotePlay == true

    val mood: Mood
        get() = when (state) {
            ConsoleState.Ready -> Mood.Standby
            ConsoleState.Resting -> Mood.Rest
            ConsoleState.Unreachable -> if (playsOverInternet) Mood.Standby else Mood.Offline
        }

    val statusLine: String
        get() = when (state) {
            ConsoleState.Unreachable -> when {
                remotePlayIsOff -> "Remote Play is off"
                playsOverInternet -> "Over the internet"
                else -> "Offline"
            }
            ConsoleState.Resting -> if (isPaired) "Asleep" else "Asleep · Needs setup"
            ConsoleState.Ready -> when {
                !isPaired -> "Needs setup"
                runningApp != null -> "Playing $runningApp"
                else -> "Ready to play"
            }
        }

    companion object {
        const val INTERNET_PREFIX = "psn-"

        /**
         * The id of a console known only from the account. It may be kept (the last selection),
         * so it is a digest of the account's id for the console, not that id itself.
         */
        fun internetOnlyId(internetId: String): String =
            INTERNET_PREFIX + MessageDigest.getInstance("SHA-256").digest(internetId.toByteArray())
                .take(8).joinToString("") { "%02x".format(it) }

        /**
         * Console names compare without case, accents or the curly apostrophe: the PlayStation's
         * "Ann’s PS5" and a typed "Ann's PS5" are one name.
         */
        fun sameName(a: String, b: String): Boolean {
            fun plain(s: String) = Normalizer.normalize(s.replace('\u2019', '\''), Normalizer.Form.NFD)
                .replace(Regex("\\p{Mn}+"), "")
            return plain(a).equals(plain(b), ignoreCase = true)
        }
    }
}

/** What the app knows of the PSN sign-in, from the last time PSN was asked. */
enum class PsnAccount { Unknown, SignedIn, SignedOut }

/**
 * The consoles this phone knows, as on the Mac: kept between launches (only what shows a
 * console and finds it again; keys stay in `files/keys`), refreshed by discovery, and shown
 * as Offline when a known one doesn't answer.
 */
class Library(private val context: Context) {
    private val prefs: SharedPreferences = context.getSharedPreferences("library", Context.MODE_PRIVATE)
    private val keysDir = File(context.filesDir, "keys").absolutePath

    val consoles = mutableStateListOf<Console>().apply { addAll(load()) }
    var selected by mutableStateOf(prefs.getString(SELECTION, null)?.takeIf { id -> consoles.any { it.id == id } } ?: consoles.firstOrNull()?.id)
        private set
    var isScanning by mutableStateOf(false)
        private set
    var hasScanned by mutableStateOf(false)
        private set
    var problem by mutableStateOf<String?>(null)

    /** The signed-in account's consoles, from the last answer PSN gave. In memory only. */
    private var linked: List<PsnLinkedConsole> = emptyList()
    var account by mutableStateOf(PsnAccount.Unknown)
        private set
    /** Account consoles taken off the list, until the next sign-in. */
    private val hiddenInternet = mutableSetOf<String>()
    private var signInOfferDismissed by mutableStateOf(false)
    private var accountAskedAt = 0L

    /**
     * First launch, nothing known yet: Home opens on a page that says what the console needs
     * before the first search. Not for someone with a console or a sign-in from before.
     */
    var needsWelcome by mutableStateOf(
        consoles.isEmpty() && Pairing.accountId(context) == null && !prefs.getBoolean(WELCOMED, false),
    )
        private set

    init {
        // Someone known from before (a console or a sign-in) never sees the welcome, even after
        // signing out with an empty list.
        if (!needsWelcome && !prefs.getBoolean(WELCOMED, false)) prefs.edit().putBoolean(WELCOMED, true).apply()
    }

    /** The welcome page's button: from here on the app searches as it opens. */
    fun finishWelcome() {
        prefs.edit().putBoolean(WELCOMED, true).apply()
        needsWelcome = false
    }

    /**
     * Neither Wi-Fi nor a cable: no console can answer over mobile data. Read before each search.
     *
     * Android asks no permission for the local network while the app targets API 35. From target
     * 37 on (Android 17) it does: declare ACCESS_LOCAL_NETWORK, ask for it from the welcome page,
     * and show this state when it is refused. Android's guide says not to declare or ask before then.
     */
    var offNetwork by mutableStateOf(false)
        private set

    /**
     * Searches for as long as the caller keeps it running (Home, while the app is in front).
     * With no console yet: every 5 s for the first minute, then every 30 s, so a console that is
     * turned on shows up by itself without a broadcast every few seconds for good. With consoles:
     * every 15 s, to keep their state current. Off the network it only waits for one.
     */
    suspend fun keepSearching() {
        if (needsWelcome) return
        var asked = 0
        while (true) {
            offNetwork = localNetworks(context).isEmpty()
            // Known consoles still get probed: one added by address may answer over a VPN, and
            // the rest must turn Unreachable when the Wi-Fi drops.
            if (!offNetwork || consoles.isNotEmpty()) {
                scan()
                asked++
            } else {
                // Away from any network a console could answer on: only the account's consoles
                // can play, and with nothing here to wait for, they are listed at once.
                refreshAccount()
                hasScanned = true
                route()
            }
            delay(
                when {
                    consoles.isNotEmpty() -> 15_000L
                    offNetwork || asked < 12 -> 5_000L
                    else -> 30_000L
                },
            )
        }
    }

    fun select(id: String) {
        selected = id
        prefs.edit().putString(SELECTION, id).apply()
    }

    fun console(id: String?): Console? = consoles.firstOrNull { it.id == id }

    /**
     * A set-up console doesn't answer and no sign-in is kept: signing in would let it play over
     * the internet. Offered once the search is done, until dismissed.
     */
    fun offersSignIn(c: Console): Boolean =
        account == PsnAccount.SignedOut && !signInOfferDismissed && hasScanned && !isScanning &&
            c.isPaired && c.state == ConsoleState.Unreachable

    fun dismissSignInOffer() {
        signInOfferDismissed = true
    }

    /**
     * A sign-in or sign-out just happened: a fresh sign-in offers the account's consoles again,
     * a sign-out ends play over the internet at once.
     */
    suspend fun accountChanged() {
        hiddenInternet.clear()
        signInOfferDismissed = false
        if (Pairing.accountId(context) == null) {
            linked = emptyList()
            account = PsnAccount.SignedOut
            route()
        } else {
            refreshAccount(force = true)
        }
    }

    /**
     * Asks PSN for the account's consoles, beside the search on this network. At most once a
     * minute unless [force]d: the search runs every few seconds, PSN needn't be asked that often.
     */
    suspend fun refreshAccount(force: Boolean = false) {
        val now = SystemClock.elapsedRealtime()
        if (!force && accountAskedAt != 0L && now - accountAskedAt < ACCOUNT_EVERY_MS) return
        accountAskedAt = now
        try {
            // Signed out here: don't ask, or a refresh could bring the old sign-in back.
            if (Pairing.accountId(context) == null) throw PsnException.SignInNeeded()
            linked = withContext(Dispatchers.IO) { psnConsoles() }
            account = PsnAccount.SignedIn
        } catch (e: CancellationException) {
            throw e
        } catch (e: PsnException.SignInNeeded) {
            linked = emptyList()
            account = PsnAccount.SignedOut
        } catch (e: Throwable) {
            // PSN didn't answer (or the library didn't load): keep what the last answer said.
            Log.w("Couchjet", "PSN consoles: ${e.javaClass.simpleName}")
            return
        }
        route()
        save()
    }

    fun statusLine(c: Console): String =
        if (c.state == ConsoleState.Unreachable && !hasScanned) "Checking…" else c.statusLine

    /** Last time a stream to this console got its first picture, epoch ms. */
    fun playedAt(c: Console): Long? = prefs.getLong(PLAYED + c.id, 0L).takeIf { it > 0 }

    suspend fun scan(askAccount: Boolean = false) {
        if (isScanning) return
        isScanning = true
        try {
            coroutineScope {
                // Beside the search on this network: PSN can take longer, and the list updates when it answers.
                launch { refreshAccount(force = askAccount) }
                val started = SystemClock.elapsedRealtime()
                val found = search(context)
                merge(found, SystemClock.elapsedRealtime() - started)
            }
            problem = null
        } catch (e: CancellationException) {
            throw e
        } catch (e: Throwable) {
            // Also catches a library that failed to load (UnsatisfiedLinkError).
            Log.w("Couchjet", "search failed", e)
            problem = "Couldn't look for consoles. Check your network and try again."
        } finally {
            isScanning = false
            hasScanned = true
        }
    }

    /** Asks one address directly, for a console discovery can't reach (another subnet, a VPN). */
    suspend fun add(address: String): Boolean {
        val trimmed = address.trim()
        val reply = withContext(Dispatchers.IO) { runCatching { probeConsole(trimmed, 2000u) }.getOrNull() } ?: return false
        val c = withContext(Dispatchers.IO) { fromReply(reply) }
        setRemoved(c.id, false)
        upsert(c)
        select(c.id)
        save()
        return true
    }

    /**
     * Applies [markResting] from the stream screen while Home is up: the console shows asleep at
     * once, as on the Mac. Runs for as long as the caller keeps it running.
     */
    suspend fun followRests() {
        var seen = emptyMap<String, Long>()
        restedAt.collect { all ->
            val now = SystemClock.elapsedRealtime()
            for ((id, at) in all) {
                if (seen[id] == at) continue
                val i = consoles.indexOfFirst { it.id == id }
                // It was just streaming on this network, so it is asleep now whatever the last search
                // said. An old mark (a Home made after it) is left to the searches.
                if (i >= 0 && now - at in 0 until REST_GRACE_MS) {
                    consoles[i] = consoles[i].copy(state = ConsoleState.Resting, runningApp = null)
                }
            }
            seen = all
        }
    }

    /** Keys were just saved for this console. */
    fun markPaired(id: String) {
        val i = consoles.indexOfFirst { it.id == id }
        if (i >= 0) consoles[i] = consoles[i].copy(isPaired = true)
        save()
    }

    /** Off the list until added again by address; a search that finds it doesn't bring it back. */
    fun remove(id: String) {
        if (id.startsWith(Console.INTERNET_PREFIX)) hiddenInternet.add(id) else setRemoved(id, true)
        consoles.removeAll { it.id == id }
        LastGames.forget(id)
        if (selected == id) consoles.firstOrNull()?.let { select(it.id) } ?: run { selected = null }
        save()
    }

    private suspend fun merge(found: List<FoundConsole>, elapsedMs: Long) {
        val removed = removedIds()
        val heard = withContext(Dispatchers.IO) { found.map(::fromReply) }.filter { it.id !in removed }
        val heardIds = heard.map { it.id }.toSet()
        // Known consoles the broadcast didn't reach (added by address: another subnet, a VPN)
        // are asked directly before they are called offline.
        val unheard = consoles.filter { it.id !in heardIds && !it.isInternetOnly }
        val asked = withContext(Dispatchers.IO) {
            coroutineScope {
                unheard.map { c ->
                    async { runCatching { probeConsole(c.address, 1500u) }.getOrNull()?.let(::fromReply) }
                }.awaitAll().filterNotNull()
            }
        }
        val now = SystemClock.elapsedRealtime()
        val rests = restedAt.value
        val fresh = (heard + asked).map { c ->
            val settled = settledState(c.state, rests[c.id], now)
            if (settled == c.state) c else c.copy(state = settled, runningApp = null)
        }
        val answered = fresh.map { it.id }.toSet()
        for (c in fresh) upsert(c)
        for (i in consoles.indices) {
            val c = consoles[i]
            if (c.id !in answered) consoles[i] = c.copy(state = ConsoleState.Unreachable, runningApp = null)
        }
        hasScanned = true
        route()
        save()
        Log.i("Couchjet", "search: ${found.size} answered in $elapsedMs ms")
    }

    /**
     * Folds the account into the list. A console has one name on its own network and on the
     * account, and nothing else ties the two together, so a console here takes the account's way
     * to it only when that name is one console here and one on the account. Every other account
     * console with Remote Play on is listed on its own, to be played over the internet. Not before
     * the first search is done: a console that is about to answer here would read as away.
     */
    private fun route() {
        if (!hasScanned) return
        val met = consoles.filter { !it.isInternetOnly }
        // Answering on this network again: whatever was taken off the list under its name is
        // offered again the next time it is away.
        for (l in linked) {
            if (met.any { it.state != ConsoleState.Unreachable && Console.sameName(it.name, l.name) }) {
                hiddenInternet.remove(Console.internetOnlyId(l.id))
            }
        }
        val mine = mutableMapOf<String, PsnLinkedConsole>()
        for (l in linked) {
            val here = met.filter { Console.sameName(it.name, l.name) }
            val twins = linked.count { Console.sameName(it.name, l.name) }
            if (here.size == 1 && twins == 1) mine[here[0].id] = l
        }
        // Remote Play off on a console listed on its own: only the console can turn it on, so it
        // shows once it is on.
        val alone = linked.filter { l ->
            l.remotePlay && l !in mine.values && Console.internetOnlyId(l.id) !in hiddenInternet
        }
        val next = met.map { it.copy(internet = mine[it.id]) } + alone.map { l ->
            Console(
                id = Console.internetOnlyId(l.id), hostId = null, name = l.name, address = "",
                state = ConsoleState.Unreachable, internet = l,
            )
        }
        if (next != consoles.toList()) {
            consoles.clear()
            consoles.addAll(next)
        }
        if (selected == null || console(selected) == null) consoles.firstOrNull()?.let { select(it.id) } ?: run { selected = null }
    }

    private fun fromReply(f: FoundConsole): Console {
        val name = f.name ?: "PlayStation"
        val id = f.hostId ?: "manual-${f.address}"
        return Console(
            id = id,
            hostId = f.hostId,
            name = name,
            address = f.address,
            state = if (f.standby) ConsoleState.Resting else ConsoleState.Ready,
            runningApp = f.runningApp?.takeIf { it.isNotBlank() },
            isPaired = runCatching { consoleKeys(keysDir, f.hostId, name) != null }.getOrDefault(false),
            isPs5 = f.isPs5,
        )
    }

    private fun upsert(c: Console) {
        // A console added by address takes its own id once it answers with one.
        val i = consoles.indexOfFirst { it.id == c.id || (it.id.startsWith("manual-") && it.address == c.address) }
        if (i >= 0) {
            if (selected == consoles[i].id && selected != c.id) select(c.id)
            consoles[i] = c
        } else {
            consoles.add(c)
        }
    }

    private fun removedIds(): Set<String> = prefs.getStringSet(REMOVED, emptySet()).orEmpty()

    private fun setRemoved(id: String, removed: Boolean) {
        val ids = removedIds().toMutableSet()
        if (if (removed) ids.add(id) else ids.remove(id)) prefs.edit().putStringSet(REMOVED, ids).apply()
    }

    private fun load(): List<Console> = parse(prefs)

    /** What was last written; every search ends in a save, and most change nothing. */
    private var saved: String? = null

    private fun save() {
        val arr = JSONArray()
        // Account consoles are listed fresh from PSN on every launch.
        for (c in consoles.filter { !it.isInternetOnly }) {
            arr.put(JSONObject().put("id", c.id).put("hostId", c.hostId ?: "").put("name", c.name)
                .put("address", c.address).put("paired", c.isPaired).put("ps5", c.isPs5))
        }
        val json = arr.toString()
        if (json == saved) return
        saved = json
        prefs.edit().putString(CONSOLES, json).apply()
        // Someone with a console has been here: no welcome if the list empties later.
        if (consoles.isNotEmpty() && !prefs.getBoolean(WELCOMED, false)) prefs.edit().putBoolean(WELCOMED, true).apply()
    }

    companion object {
        /**
         * Every saved console's name, id and address: the diagnostics report leaves them out of
         * the crash section too, where no game names the console.
         */
        fun savedSecrets(context: Context): List<String> =
            parse(prefs(context)).flatMap { listOfNotNull(it.id, it.hostId, it.name, it.address) }.filter { it.isNotEmpty() }

        private fun prefs(context: Context) = context.getSharedPreferences("library", Context.MODE_PRIVATE)

        /** The saved consoles, offline until they answer. Unreadable data gives an empty list. */
        private fun parse(prefs: SharedPreferences): List<Console> = runCatching {
            val arr = JSONArray(prefs.getString(CONSOLES, "[]"))
            List(arr.length()) { i ->
                val o = arr.getJSONObject(i)
                Console(
                    id = o.getString("id"),
                    hostId = o.optString("hostId").takeIf { it.isNotEmpty() },
                    name = o.getString("name"),
                    address = o.getString("address"),
                    state = ConsoleState.Unreachable,
                    isPaired = o.optBoolean("paired"),
                    isPs5 = o.optBoolean("ps5", true),
                )
            }
        }.getOrDefault(emptyList())

        private const val CONSOLES = "consoles"
        private const val SELECTION = "selection"
        private const val REMOVED = "removed"
        private const val PLAYED = "played."
        private const val WELCOMED = "welcomed"
        private const val ACCOUNT_EVERY_MS = 60_000L

        /** Consoles put to rest from the stream screen, by id, with when (elapsed realtime). */
        private val restedAt = MutableStateFlow<Map<String, Long>>(emptyMap())

        /**
         * Called by the stream screen once "Stop and Turn Off" worked: Home shows the console
         * asleep, as the Mac does. Process-wide, as the stream is an activity of its own.
         */
        fun markResting(id: String) {
            restedAt.update { it + (id to SystemClock.elapsedRealtime()) }
        }

        /**
         * How long after it was put to rest a console that still answers as on is taken to be on
         * its way down: a PS5 takes several seconds to go to rest, and the search after a game
         * would otherwise show it awake again for a turn.
         */
        const val REST_GRACE_MS = 20_000L

        /** The state to show for a console that answered [heard], given when this app put it to rest. */
        fun settledState(heard: ConsoleState, restedAt: Long?, now: Long): ConsoleState =
            if (heard == ConsoleState.Ready && restedAt != null && now - restedAt in 0 until REST_GRACE_MS) ConsoleState.Resting
            else heard

        /** Called by the stream screen when the first picture arrives. */
        fun markPlayed(context: Context, id: String) {
            // Playing again: it is awake, whatever was said of it a moment ago.
            restedAt.update { it - id }
            context.getSharedPreferences("library", Context.MODE_PRIVATE).edit()
                .putLong(PLAYED + id, System.currentTimeMillis()).apply()
        }
    }
}

/**
 * The phone's own link to the network, in plain words: what the Mac's quick check says, from
 * what Android reports (cable, or Wi-Fi signal and band). The console's side isn't measured
 * until a stream runs.
 */
data class PhoneLink(val bars: Int, val headline: String, val detail: String)

@Suppress("DEPRECATION") // connectionInfo: the only Wi-Fi details on API 30 without a callback.
fun phoneLink(context: Context): PhoneLink? {
    val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
    val caps = cm.getNetworkCapabilities(cm.activeNetwork) ?: return null
    if (caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)) {
        return PhoneLink(3, "Excellent connection", "Connected by cable, sharp picture.")
    }
    if (!caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) return null
    val wifi = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
    val info = (if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) caps.transportInfo as? WifiInfo else null)
        ?: wifi.connectionInfo ?: return null
    val level = wifi.calculateSignalLevel(info.rssi)
    val top = wifi.maxSignalLevel.coerceAtLeast(1)
    val fast = info.frequency >= 4900 // 5 or 6 GHz
    val bars = when {
        level * 3 >= top * 3 - 1 && fast -> 3
        level * 2 >= top && fast -> 2
        else -> 1
    }
    return when (bars) {
        3 -> PhoneLink(3, "Excellent connection", "Connected over Wi-Fi, sharp picture.")
        2 -> PhoneLink(2, "Good connection", "Connected over Wi-Fi, sharp picture.")
        // The Mac's words for the same grade.
        else -> PhoneLink(1, "Fair connection", "Connected over Wi-Fi. Games may feel a little delayed.")
    }
}

/**
 * One search: the multicast lock is held for as long as the consoles can answer.
 *
 * The search goes to 255.255.255.255 and, at the same time, to the broadcast address of each
 * Wi-Fi subnet the phone is on. Some phones never send the first one onto the Wi-Fi (seen on a
 * MediaTek phone on Android 16); the subnet's own broadcast address gets through.
 */
private suspend fun search(context: Context): List<FoundConsole> = withContext(Dispatchers.IO) {
    // A TV on Ethernet only has no Wi-Fi service at all.
    val wifi = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
    val lock = wifi?.createMulticastLock("couchjet-discovery")?.apply { setReferenceCounted(false) }
    lock?.acquire()
    try {
        val targets = listOf<String?>(null) + subnetBroadcasts(context)
        coroutineScope {
            targets.map { t -> async { runCatching { discoverConsoles(t, 2000u) } } }.awaitAll()
        }.let { results ->
            val found = results.flatMap { it.getOrDefault(emptyList()) }.distinctBy { it.address }
            // Report a failure only when every search failed and nothing answered.
            if (found.isEmpty()) results.firstNotNullOfOrNull { it.exceptionOrNull() }?.let { throw it }
            found
        }
    } finally {
        lock?.release()
    }
}

/** The Wi-Fi and Ethernet networks the device is on: where a console could be. */
@Suppress("DEPRECATION") // allNetworks: still the only list of every network on API 30+.
private fun localNetworks(context: Context): List<android.net.Network> {
    val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
    return cm.allNetworks.filter { n ->
        val caps = cm.getNetworkCapabilities(n) ?: return@filter false
        caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
    }
}

/**
 * Broadcast address of every IPv4 subnet on the phone's Wi-Fi or Ethernet, e.g. 192.168.88.255.
 * Not just the default network: with a VPN on, or Wi-Fi without internet, that is the tunnel or
 * mobile data.
 */
private fun subnetBroadcasts(context: Context): List<String> {
    val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
    return localNetworks(context).flatMap { cm.getLinkProperties(it)?.linkAddresses.orEmpty() }.mapNotNull { la ->
        val v4 = la.address as? Inet4Address ?: return@mapNotNull null
        val prefix = la.prefixLength
        if (prefix !in 1..30) return@mapNotNull null
        val ip = ByteBuffer.wrap(v4.address).int
        val host = -1 ushr prefix
        val b = ByteBuffer.allocate(4).putInt(ip or host).array()
        InetAddress.getByAddress(b).hostAddress
    }.distinct()
}
