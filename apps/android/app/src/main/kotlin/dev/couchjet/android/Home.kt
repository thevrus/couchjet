package dev.couchjet.android

import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.focus.FocusDirection
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.foundation.interaction.MutableInteractionSource
import android.content.Context
import android.content.Intent
import android.hardware.BatteryState
import android.view.KeyEvent
import android.hardware.input.InputManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.text.format.DateUtils
import android.view.InputDevice
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * The library, built like the Mac and iPad app: the console's own page over the glossy
 * backdrop, its name and state low on the left, one white Play capsule and a "…" for the
 * rest, and the connection and controller rows under the fold. More than one console gets a
 * row of names along the top. Searches while the app is in front ([Library.keepSearching]).
 * With no console it opens on the first-launch page, then says what to check while it looks.
 */
/**
 * What a controller does on Home before anything has focus, and its Options button. Set by
 * [Home]; MainActivity hands it the keys no control took.
 */
class HomePad {
    /** The ring is up: a controller or keys drove the app since the last touch. */
    internal var ringShown = false
    internal var focusFirst: (() -> Unit)? = null
    internal var settings: (() -> Unit)? = null

    /** True when it used the key. */
    fun key(keyCode: Int): Boolean = when (keyCode) {
        // Options (Menu on Xbox) opens Settings, as on the Mac and iPad.
        KeyEvent.KEYCODE_BUTTON_START -> { settings?.invoke(); true }
        // The first press only shows where the ring is: on Play, or the screen's main button.
        KeyEvent.KEYCODE_DPAD_UP, KeyEvent.KEYCODE_DPAD_DOWN, KeyEvent.KEYCODE_DPAD_LEFT,
        KeyEvent.KEYCODE_DPAD_RIGHT, KeyEvent.KEYCODE_DPAD_CENTER, KeyEvent.KEYCODE_BUTTON_A,
        -> !ringShown && focusFirst?.invoke() != null
        else -> false
    }
}

/** The screen's main button, which the first controller press lands on. */
private val LocalPrimaryFocus = staticCompositionLocalOf<FocusRequester?> { null }

@Composable
private fun Modifier.primaryFocus(): Modifier = LocalPrimaryFocus.current?.let { focusRequester(it) } ?: this

@Composable
fun Home(library: Library, pad: HomePad, onSettings: () -> Unit) {
    val primaryFocus = remember { FocusRequester() }
    val focusManager = LocalFocusManager.current
    DisposableEffect(pad) {
        pad.settings = onSettings
        pad.focusFirst = {
            pad.ringShown = true
            if (runCatching { primaryFocus.requestFocus() }.isFailure) focusManager.moveFocus(FocusDirection.Next)
        }
        onDispose {
            pad.settings = null
            pad.focusFirst = null
            pad.ringShown = false
        }
    }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    // Stops when the app leaves the front and starts over, at the quick pace, when it is back.
    LaunchedEffect(library, library.needsWelcome) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) { library.keepSearching() }
    }
    // A sign-in or sign-out (here, in setup or in Settings): the account's consoles are asked for again.
    val accountVersion = Pairing.accountVersion
    LaunchedEffect(library, accountVersion) { if (accountVersion > 0) library.accountChanged() }
    var adding by remember { mutableStateOf(false) }
    var setUp by remember { mutableStateOf<Console?>(null) }
    var signingIn by remember { mutableStateOf(false) }

    val selected = library.console(library.selected)
    // In key mode Android focuses the first control (the gear) when a screen opens; the main
    // button is where a controller should start, as on the Mac and iPad.
    val inputMode = LocalInputModeManager.current
    val screen = selected?.id ?: when {
        library.needsWelcome -> "welcome"
        library.offNetwork -> "offNetwork"
        library.hasScanned -> "none"
        else -> "searching"
    }
    LaunchedEffect(screen) {
        if (inputMode.inputMode == InputMode.Keyboard) {
            withFrameNanos { }
            runCatching { primaryFocus.requestFocus() }
            pad.ringShown = true
        }
    }
    CompositionLocalProvider(LocalPrimaryFocus provides primaryFocus) {
    Box(Modifier.fillMaxSize()) {
    when {
        selected != null -> ConsolePage(library, selected, onAdd = { adding = true }, onSetUp = { setUp = it }, onSettings = onSettings, onSignIn = { signingIn = true })
        else -> Finding(library, onAdd = { adding = true })
    }
    GlassCircle(
        onClick = onSettings,
        label = "Settings",
        size = 44.dp,
        modifier = Modifier.align(Alignment.TopEnd).windowInsetsPadding(Layout.safe).padding(top = 8.dp, end = Layout.gutter - 8.dp),
    ) { GearGlyph() }
    }
    }

    if (adding) AddConsoleSheet(library) { adding = false }
    setUp?.let { c -> SetUpSheet(c, onPaired = { library.markPaired(c.id) }, close = { setUp = null }) }
    if (signingIn) SignInDialog(onSignedIn = { signingIn = false }, close = { signingIn = false })
}

@Composable
private fun ConsolePage(library: Library, console: Console, onAdd: () -> Unit, onSetUp: (Console) -> Unit, onSettings: () -> Unit, onSignIn: () -> Unit) {
    val context = LocalContext.current
    Backdrop(console.mood, console.id) {
        BoxWithConstraints(Modifier.fillMaxSize().windowInsetsPadding(Layout.safe)) {
        val switcher = library.consoles.size > 1
        // The hero fills the first screen above the two rows, which sit whole on the fold.
        val hero = (maxHeight - ROWS_HEIGHT - if (switcher) 52.dp else 0.dp).coerceAtLeast(300.dp)
        Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState())) {
            if (switcher) ConsoleSwitcher(library)
            Box(Modifier.fillMaxWidth().height(hero)) {
                AnimatedContent(
                    targetState = console.id,
                    transitionSpec = {
                        (fadeIn(tween(260, delayMillis = 60, easing = Strong)) + slideInVertically(tween(260, easing = Strong)) { it / 24 }) togetherWith
                            fadeOut(tween(120, easing = Strong))
                    },
                    modifier = Modifier.align(Alignment.BottomStart),
                    label = "hero",
                ) { id ->
                    // The console from the list, so the page keeps updating while it shows.
                    val c = library.console(id) ?: console
                    Hero(library, c, onAdd = onAdd, onSettings = onSettings, onSignIn = onSignIn, onPrimary = {
                        when {
                            // Over the internet needs no setup here: the account vouches for this device.
                            c.playsOverInternet -> if (!c.remotePlayIsOff) playOverInternet(context, c)
                            c.isPaired -> play(context, c)
                            else -> onSetUp(c)
                        }
                    })
                }
            }
            Column(
                Modifier.padding(horizontal = Layout.gutter).padding(top = 8.dp, bottom = Layout.gutter),
                verticalArrangement = Arrangement.spacedBy(20.dp),
            ) {
                if (console.isPaired || console.playsOverInternet) ConnectionRow(console)
                ControllerRow()
            }
        }
        }
    }
}

/** Room under the hero for the connection and controller rows. */
private val ROWS_HEIGHT = 200.dp

/** Every console's name; the one showing is bright, the rest quiet. */
@Composable
private fun ConsoleSwitcher(library: Library) {
    Row(
        Modifier.fillMaxWidth().padding(end = 60.dp).horizontalScroll(rememberScrollState()).padding(horizontal = Layout.gutter - 12.dp, vertical = 8.dp),
    ) {
        for (c in library.consoles) {
            val on = c.id == library.selected
            val source = remember { MutableInteractionSource() }
            Text(
                c.name,
                style = Type.headline.copy(fontWeight = if (on) FontWeight.Bold else FontWeight.Medium),
                color = if (on) Tone.primary else Tone.secondary,
                maxLines = 1,
                modifier = Modifier
                    .focusRing(source, RoundedCornerShape(12.dp))
                    .clickable(source, indication = null, role = Role.Tab) { library.select(c.id) }
                    .padding(horizontal = 12.dp, vertical = 10.dp),
            )
        }
    }
}

@Composable
private fun Hero(library: Library, console: Console, onAdd: () -> Unit, onSettings: () -> Unit, onSignIn: () -> Unit, onPrimary: () -> Unit) {
    val scope = rememberCoroutineScope()
    var menu by remember { mutableStateOf(false) }
    // "Played 2 hours ago" goes stale on a screen left open, so it is read again each minute.
    val minute by produceState(0) { while (true) { delay(60_000); value++ } }
    Column(Modifier.fillMaxWidth().padding(horizontal = Layout.gutter).padding(bottom = 28.dp)) {
        BasicText(
            console.name,
            style = Type.hero.copy(color = Tone.primary),
            maxLines = 1,
            autoSize = TextAutoSize.StepBased(minFontSize = 26.sp, maxFontSize = 44.sp),
        )
        Text(
            remember(console, library.hasScanned, minute) { statusLine(library, console) },
            style = Type.status, color = Tone.secondary, maxLines = 1, overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(top = 2.dp),
        )
        Row(
            Modifier.padding(top = 22.dp),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (console.remotePlayIsOff) {
                // Nothing to press until it is turned on at the console.
                Text(
                    "Turn on Remote Play on the ${if (console.isPs5) "PS5" else "PS4"}",
                    style = Type.headline, color = Tone.primary, maxLines = 1, overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
            } else {
                PrimaryButton(
                    primaryTitle(console),
                    onClick = onPrimary,
                    modifier = Modifier.primaryFocus(),
                    icon = { if (console.isPaired || console.playsOverInternet) PlayGlyph() else ArrowGlyph() },
                )
            }
            Box {
                GlassCircle(onClick = { menu = true }, label = "More actions") { MoreGlyph() }
                DropdownMenu(
                    expanded = menu,
                    onDismissRequest = { menu = false },
                    containerColor = Tone.raised,
                    shape = RoundedCornerShape(16.dp),
                ) {
                    DropdownMenuItem(text = { Text("Settings") }, onClick = {
                        menu = false
                        onSettings()
                    })
                    DropdownMenuItem(text = { Text("Search Again") }, onClick = {
                        menu = false
                        scope.launch { library.scan(askAccount = true) }
                    })
                    DropdownMenuItem(text = { Text("Add Console…") }, onClick = {
                        menu = false
                        onAdd()
                    })
                    DropdownMenuItem(
                        text = { Text("Remove from List", color = Tone.danger) },
                        onClick = {
                            menu = false
                            library.remove(console.id)
                        },
                    )
                }
            }
        }
        val hint = when {
            console.remotePlayIsOff -> remotePlayOffSteps(console) + " Then search again."
            // Over the internet needs no setup, and the status and the connection row already say so.
            console.playsOverInternet || console.isPaired -> null
            else -> setUpHint(LocalContext.current)
        }
        hint?.let {
            Text(
                it,
                style = Type.body, color = Tone.secondary,
                modifier = Modifier.padding(top = 12.dp).widthIn(max = 420.dp),
            )
        }
        if (library.offersSignIn(console)) SignInOffer(onSignIn = onSignIn, onDismiss = { library.dismissSignInOffer() })
    }
}

/**
 * Under a set-up console that doesn't answer, when no PSN sign-in is kept: the one thing that
 * would let it play from here. Said once, and "Not Now" keeps it away.
 */
@Composable
private fun SignInOffer(onSignIn: () -> Unit, onDismiss: () -> Unit) {
    Column(Modifier.padding(top = 12.dp).widthIn(max = 420.dp)) {
        Text(SIGN_IN_OFFER, style = Type.body, color = Tone.secondary)
        // The quiet buttons carry their own padding; pulled left so the first word lines up with the text.
        Row(Modifier.offset(x = (-12).dp)) {
            QuietButton("Sign In…", onSignIn)
            QuietButton("Not Now", onDismiss)
        }
    }
}

private const val SIGN_IN_OFFER = "Away from home? Sign in to PlayStation Network to play over the internet."

/** What to do at the console when the account says Remote Play is off on it. */
private fun remotePlayOffSteps(c: Console): String =
    if (c.isPs5) "Remote Play is turned off on ${c.name}. On your PS5, go to Settings ›\u00A0System ›\u00A0Remote Play and turn on Enable Remote Play."
    else "Remote Play is turned off on ${c.name}. On your PS4, go to Settings ›\u00A0Remote Play Connection Settings and turn on Enable Remote Play."

/** What setup takes, before it starts: the code is on the console's screen, so it has to be on. */
private fun setUpHint(context: Context): String {
    val code = if (context.isTv) "a code from your PlayStation’s screen" else "a code from your TV"
    val after = if (context.isTv) "After that, it’s one press." else "After that, it’s one tap."
    return if (Pairing.accountId(context) == null) "One-time setup: sign in to PlayStation Network, then type $code. $after"
    else "A one-time step: you’ll type $code. $after"
}

private fun statusLine(library: Library, c: Console): String {
    val status = library.statusLine(c)
    val played = library.playedAt(c) ?: return status
    val now = System.currentTimeMillis()
    val ago = if (now - played < 60_000) "just now"
    else DateUtils.getRelativeTimeSpanString(played, now, DateUtils.MINUTE_IN_MILLIS).toString().lowercase()
    return "$status · Played $ago"
}

private fun primaryTitle(c: Console): String = when {
    c.playsOverInternet -> "Play"
    !c.isPaired -> "Set Up"
    c.state == ConsoleState.Resting -> "Wake and Play"
    c.state == ConsoleState.Unreachable -> "Try to Connect"
    else -> "Play"
}

private fun play(context: Context, c: Console) {
    context.startActivity(
        Intent(context, StreamActivity::class.java)
            .putExtra(StreamActivity.EXTRA_ID, c.id)
            .putExtra(StreamActivity.EXTRA_ADDRESS, c.address)
            .putExtra(StreamActivity.EXTRA_HOST_ID, c.hostId)
            .putExtra(StreamActivity.EXTRA_NAME, c.name)
            .putExtra(StreamActivity.EXTRA_RESTING, c.state == ConsoleState.Resting),
    )
}

/**
 * Over the internet. The console's PSN id goes in an extra of this in-app intent only: it is
 * never saved or logged, and StreamActivity isn't exported.
 */
private fun playOverInternet(context: Context, c: Console) {
    val internet = c.internet ?: return
    context.startActivity(
        Intent(context, StreamActivity::class.java)
            .putExtra(StreamActivity.EXTRA_ID, c.id)
            .putExtra(StreamActivity.EXTRA_INTERNET_ID, internet.id)
            .putExtra(StreamActivity.EXTRA_NAME, c.name),
    )
}

/** Icon on the headline's line, headline over one quiet line: the Mac's two rows. */
@Composable
private fun InfoRow(icon: @Composable () -> Unit, headline: String, detail: String?, dim: Boolean, detailColor: Color = Tone.secondary) {
    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Box(Modifier.width(28.dp).padding(top = 0.dp), contentAlignment = Alignment.Center) { icon() }
        Column {
            Text(headline, style = Type.headline, color = if (dim) Tone.secondary else Tone.primary)
            detail?.let { Text(it, style = Type.body, color = detailColor) }
        }
    }
}

@Composable
private fun ConnectionRow(console: Console) {
    val context = LocalContext.current
    if (console.playsOverInternet) {
        InfoRow(
            icon = { GlobeGlyph(Tone.primary) },
            headline = if (console.remotePlayIsOff) "Remote Play is off" else "Over the internet",
            detail = if (console.remotePlayIsOff) null else "Through PlayStation Network. Expect a little more delay than at home.",
            dim = false,
        )
        return
    }
    val unreachable = console.state == ConsoleState.Unreachable
    // Signal changes as the phone moves around the room; read again every few seconds.
    val link by produceState(phoneLink(context), context) {
        while (true) {
            delay(5_000)
            value = phoneLink(context)
        }
    }
    val l = link
    InfoRow(
        icon = { WifiGlyph(if (unreachable) 0 else l?.bars ?: 0, if (unreachable) Tone.secondary else Tone.primary, offline = unreachable || l == null) },
        headline = when {
            unreachable -> "Can’t reach it right now"
            l == null -> "Not on Wi-Fi"
            else -> l.headline
        },
        detail = when {
            unreachable -> null
            l == null -> "Join the same Wi-Fi as your PlayStation."
            else -> l.detail
        },
        dim = unreachable,
    )
}

private data class Pad(val name: String, val charging: Boolean, val battery: Float?)

/** The first game controller, with its battery, kept current as pads come and go. */
@Composable
private fun rememberPad(): Pad? {
    val context = LocalContext.current
    var version by remember { mutableIntStateOf(0) }
    DisposableEffect(context) {
        val im = context.getSystemService(InputManager::class.java)
        val listener = object : InputManager.InputDeviceListener {
            override fun onInputDeviceAdded(id: Int) { version++ }
            override fun onInputDeviceRemoved(id: Int) { version++ }
            override fun onInputDeviceChanged(id: Int) { version++ }
        }
        im.registerInputDeviceListener(listener, Handler(Looper.getMainLooper()))
        onDispose { im.unregisterInputDeviceListener(listener) }
    }
    // Battery changes don't always come as a device change; look again now and then.
    LaunchedEffect(Unit) { while (true) { delay(30_000); version++ } }
    return remember(version) {
        InputDevice.getDeviceIds().asSequence().mapNotNull(InputDevice::getDevice).firstOrNull { d ->
            !d.isVirtual && (d.sources and InputDevice.SOURCE_GAMEPAD == InputDevice.SOURCE_GAMEPAD ||
                d.sources and InputDevice.SOURCE_JOYSTICK == InputDevice.SOURCE_JOYSTICK)
        }?.let { d ->
            var charging = false
            var level: Float? = null
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val b = d.batteryState
                if (b.isPresent) {
                    charging = b.status == BatteryState.STATUS_CHARGING
                    level = b.capacity.takeIf { !it.isNaN() && it >= 0f }
                }
            }
            Pad(d.name.removeSuffix(" Wireless Controller"), charging, level)
        }
    }
}

@Composable
private fun ControllerRow() {
    val pad = rememberPad()
    val (detail, color) = when {
        pad == null -> "Or use the controls on screen." to Tone.secondary
        pad.charging -> "Charging" to Tone.secondary
        pad.battery == null -> "Ready" to Tone.secondary
        pad.battery < 0.2f -> "Battery low" to Tone.amber
        else -> "Battery ${(pad.battery * 100).toInt()}%" to Tone.secondary
    }
    InfoRow(
        icon = { PadGlyph(if (pad == null) Tone.secondary else Tone.primary, filled = pad != null) },
        headline = pad?.name ?: "No controller",
        detail = detail, dim = pad == null, detailColor = color,
    )
}

/**
 * Home with no console in it, as `FindingView` on Apple: the first-launch page, the first
 * search, and what to check while the search goes on. One screen throughout, so the backdrop
 * stays put while the words change.
 */
@Composable
private fun Finding(library: Library, onAdd: () -> Unit) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    val tv = context.isTv
    val steps = remember(context) {
        listOf(
            ScreenStep("Turn your PlayStation on, or leave it in rest mode.") { PowerGlyph(Tone.secondary) },
            ScreenStep("On your PS5, turn on Enable Remote Play in Settings ›\u00A0System ›\u00A0Remote Play.") { GearGlyph(Tone.secondary) },
            ScreenStep("Keep it on the same network as ${context.thisDevice}.") { WifiGlyph(3, Tone.secondary) },
            ScreenStep(SIGN_IN_OFFER) { GlobeGlyph(Tone.secondary) },
        )
    }
    val searchAgain = "Search Again" to { scope.launch { library.scan() }; Unit }
    when {
        library.needsWelcome -> MessageScreen(
            mood = Mood.Standby, key = "finding",
            title = "Find your PlayStation",
            steps = steps,
            primary = "Search This Network" to { library.finishWelcome() },
        )
        // The one thing Android can tell: on mobile data, or on nothing, no console can answer.
        library.offNetwork -> MessageScreen(
            mood = Mood.Offline, key = "finding",
            title = "Couchjet can’t see your network",
            message = if (tv) "This TV isn’t on a network, so it can’t reach your PlayStation. Connect it to the same network as your PlayStation."
            else "This phone isn’t on Wi-Fi, so it can’t reach your PlayStation. Join the same Wi-Fi as your PlayStation.",
            primary = (if (tv) "Open Network Settings" else "Open Wi-Fi Settings") to { openNetworkSettings(context) },
            // A console on a VPN or another subnet can still be reached by its address.
            secondary = "Add by IP Address…" to onAdd,
        )
        !library.hasScanned -> MessageScreen(
            mood = Mood.Standby, key = "finding",
            title = "Looking for your PlayStation",
            progress = "Searching this network…",
        )
        else -> MessageScreen(
            mood = Mood.Standby, key = "finding",
            title = "No PlayStation found yet",
            progress = "Still looking…",
            message = library.problem,
            steps = steps,
            primary = searchAgain,
            secondary = "Add by IP Address…" to onAdd,
        )
    }
}

/** Wi-Fi settings; a TV without that page gets its main settings. */
private fun openNetworkSettings(context: Context) {
    val flags = Intent.FLAG_ACTIVITY_NEW_TASK
    runCatching { context.startActivity(Intent(android.provider.Settings.ACTION_WIFI_SETTINGS).addFlags(flags)) }
        .recoverCatching { context.startActivity(Intent(android.provider.Settings.ACTION_SETTINGS).addFlags(flags)) }
}

/** One thing to do or check on a [MessageScreen], with the glyph that names it. */
class ScreenStep(val text: String, val glyph: @Composable () -> Unit)

/**
 * A title, plain words, and one clear action over the backdrop. The other actions sit under it
 * as glass buttons of the same size: one column, the primary on top, as on Apple. Home's empty
 * states also say that a search is running ([progress]) and list what to do at the console
 * ([steps]). A screen too short for all of it (a TV, a phone on its side) scrolls, and a
 * remote's focus scrolls with it.
 */
@Composable
fun MessageScreen(
    mood: Mood,
    title: String,
    message: String? = null,
    primary: Pair<String, () -> Unit>? = null,
    secondary: Pair<String, () -> Unit>? = null,
    key: String = "message",
    progress: String? = null,
    steps: List<ScreenStep> = emptyList(),
) {
    Backdrop(mood, key, quiet = true) {
        Column(
            Modifier.fillMaxSize().verticalScroll(rememberScrollState()).windowInsetsPadding(Layout.safe).padding(Layout.gutter),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            Text(title, style = Type.screen, color = Tone.primary, textAlign = TextAlign.Center)
            progress?.let {
                Row(
                    Modifier.padding(top = 8.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    CircularProgressIndicator(Modifier.size(16.dp), color = Tone.secondary, strokeWidth = 2.dp)
                    Text(it, style = Type.body, color = Tone.secondary)
                }
            }
            message?.let {
                Text(
                    it, style = Type.body, color = Tone.secondary, textAlign = TextAlign.Center,
                    modifier = Modifier.padding(top = 8.dp).widthIn(max = 380.dp),
                )
            }
            if (steps.isNotEmpty()) {
                Column(
                    Modifier.padding(top = 24.dp).widthIn(max = 380.dp),
                    verticalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    for (step in steps) {
                        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                            // As tall as the text's first line, so the glyph sits on it beside one line or two.
                            Box(Modifier.size(24.dp, 22.dp), contentAlignment = Alignment.Center) { step.glyph() }
                            Text(step.text, style = Type.body, color = Tone.primary)
                        }
                    }
                }
            }
            primary?.let { (title, run) ->
                Column(
                    Modifier.padding(top = 32.dp).width(280.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    PrimaryButton(title, run, modifier = Modifier.fillMaxWidth().primaryFocus())
                    secondary?.let { (t, run) -> GlassButton(t, run, modifier = Modifier.fillMaxWidth().height(56.dp)) }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun AddConsoleSheet(library: Library, close: () -> Unit) {
    val scope = rememberCoroutineScope()
    var address by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    val valid = Regex("""^\d{1,3}(\.\d{1,3}){3}$""").matches(address.trim())
    val submit = {
        busy = true
        failed = false
        scope.launch {
            val ok = library.add(address)
            busy = false
            if (ok) close() else failed = true
        }
        Unit
    }
    Sheet(onDismissRequest = close) {
        Column(Modifier.padding(horizontal = Layout.gutter).padding(bottom = 28.dp).imePadding()) {
            Text("Add Console", style = Type.screen.copy(fontSize = 26.sp))
            Text(
                "Type the address shown on your PlayStation under Settings ›\u00A0Network ›\u00A0Connection Status.",
                style = Type.body, color = Tone.secondary, modifier = Modifier.padding(top = 6.dp),
            )
            OutlinedTextField(
                value = address,
                onValueChange = { v -> address = v.filter { it.isDigit() || it == '.' }.take(15); failed = false },
                placeholder = { Text("192.168.1.20") },
                singleLine = true,
                isError = failed,
                supportingText = if (failed) ({ Text("No PlayStation answered at that address.") }) else null,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal, imeAction = ImeAction.Done),
                shape = RoundedCornerShape(14.dp),
                colors = OutlinedTextFieldDefaults.colors(
                    focusedBorderColor = Tone.primary.copy(alpha = 0.6f),
                    unfocusedBorderColor = Tone.primary.copy(alpha = 0.18f),
                    cursorColor = Tone.primary,
                ),
                modifier = Modifier.fillMaxWidth().padding(top = 18.dp),
            )
            Row(
                Modifier.fillMaxWidth().padding(top = 18.dp),
                horizontalArrangement = Arrangement.End,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                QuietButton("Cancel", close)
                Spacer(Modifier.width(8.dp))
                PrimaryButton(if (busy) "Looking…" else "Add", submit, enabled = valid && !busy)
            }
        }
    }
}
