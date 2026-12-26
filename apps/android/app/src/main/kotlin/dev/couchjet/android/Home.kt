package dev.couchjet.android

import androidx.compose.foundation.layout.IntrinsicSize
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
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.material3.HorizontalDivider
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import kotlin.math.roundToInt
import android.content.Context
import android.content.Intent
import android.hardware.BatteryState
import android.os.BatteryManager
import android.view.KeyEvent
import android.hardware.input.InputManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.text.format.DateUtils
import android.view.InputDevice
import androidx.compose.animation.AnimatedContent
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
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
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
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
fun Home(library: Library, pad: HomePad, settingsShown: Boolean, onSettings: () -> Unit) {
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
    // "Stop and Turn Off" in a game: the console shows asleep at once.
    LaunchedEffect(library) { library.followRests() }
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
    // Also when Settings closes: the control that had focus in it is gone, and focus with it.
    LaunchedEffect(screen, settingsShown) {
        if (!settingsShown && inputMode.inputMode == InputMode.Keyboard) {
            withFrameNanos { }
            runCatching { primaryFocus.requestFocus() }
            pad.ringShown = true
        }
    }
    CompositionLocalProvider(LocalPrimaryFocus provides primaryFocus) {
    Box(Modifier.fillMaxSize()) {
    when {
        selected != null -> ConsolePage(library, selected, onAdd = { adding = true }, onSetUp = { setUp = it }, onSettings = onSettings, onSignIn = { signingIn = true })
        else -> Finding(library, onAdd = { adding = true }, onSignIn = { signingIn = true })
    }
    GlassCircle(
        onClick = onSettings,
        label = "Settings",
        size = SettingsCircle,
        modifier = Modifier.align(Alignment.TopEnd).windowInsetsPadding(Layout.safe).padding(top = Space.Item, end = Layout.gutter - Space.Item),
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
    val live by Live.session.collectAsState()
    val rise = risePx()
    Backdrop(console.mood, console.id) {
        BoxWithConstraints(Modifier.fillMaxSize().windowInsetsPadding(Layout.safe)) {
        val switcher = library.consoles.size > 1
        // Side by side when they fit, stacked when the screen is narrow.
        val beside = maxWidth >= 600.dp
        // The hero fills the first screen above the two rows, which sit whole on the fold. The
        // figures are a height budget for the rows and the switcher (and a floor), not spacing.
        val hero = (maxHeight - (if (beside) 120.dp else 200.dp) - if (switcher) 52.dp else 0.dp).coerceAtLeast(300.dp)
        Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState())) {
            if (switcher) ConsoleSwitcher(library)
            Box(Modifier.fillMaxWidth().height(hero)) {
                // Another console's page rises a little as it comes in and the old one just fades:
                // the backdrop stays put and only shifts colour, so the screen reads as one surface.
                AnimatedContent(
                    targetState = console.id,
                    transitionSpec = { Motion.riseIn(rise) },
                    modifier = Modifier.align(Alignment.BottomStart),
                    label = "hero",
                ) { id ->
                    // The console from the list, so the page keeps updating while it shows.
                    val c = library.console(id) ?: console
                    Hero(library, c, live, onAdd = onAdd, onSetUp = { onSetUp(c) }, onSettings = onSettings, onSignIn = onSignIn, onPrimary = {
                        if (!startGame(context, c, live)) onSetUp(c)
                    })
                }
            }
            // Nothing to say about the connection or the controller until the console is set up.
            if (console.isPaired || console.playsOverInternet) {
                // The hero's own bottom padding is the gap above these.
                val rows = Modifier.padding(horizontal = Layout.gutter).padding(bottom = Layout.gutter)
                if (beside) {
                    Row(rows, horizontalArrangement = Arrangement.spacedBy(Space.Block)) {
                        Box(Modifier.weight(1f, fill = false)) { ConnectionRow(console) }
                        Box(Modifier.weight(1f, fill = false)) { ControllerRow() }
                    }
                } else {
                    Column(rows, verticalArrangement = Arrangement.spacedBy(Space.Group)) {
                        ConnectionRow(console)
                        ControllerRow()
                    }
                }
            }
        }
        }
    }
}

/** The Settings circle at the top right. */
private val SettingsCircle = 44.dp

/** Every console's name; the one showing is bright, the rest quiet. */
@Composable
private fun ConsoleSwitcher(library: Library) {
    Row(
        // Clear of the Settings circle at the end; each name's own padding is pulled back so the
        // first one lines up with the gutter.
        Modifier.fillMaxWidth().padding(end = SettingsCircle + Space.Inset).horizontalScroll(rememberScrollState())
            .padding(horizontal = Layout.gutter - Space.Related, vertical = Space.Item),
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
                    .squish(source)
                    .focusRing(source, RoundedCornerShape(Corner.field))
                    .clickable(source, indication = null, role = Role.Tab) { library.select(c.id) }
                    .padding(horizontal = Space.Related, vertical = Space.Related),
            )
        }
    }
}

@Composable
private fun Hero(library: Library, console: Console, live: LiveSession?, onAdd: () -> Unit, onSetUp: () -> Unit, onSettings: () -> Unit, onSignIn: () -> Unit, onPrimary: () -> Unit) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    var menu by remember { mutableStateOf(false) }
    // "Played 2 hours ago" goes stale on a screen left open, so it is read again each minute.
    val minute by produceState(0) { while (true) { delay(60_000); value++ } }
    Column(Modifier.fillMaxWidth().padding(horizontal = Layout.gutter).padding(bottom = Space.Region)) {
        BasicText(
            console.name,
            style = Type.hero.copy(color = Tone.primary),
            maxLines = 1,
            autoSize = TextAutoSize.StepBased(minFontSize = 26.sp, maxFontSize = 44.sp),
        )
        Text(
            remember(console, library.hasScanned, minute, live) { statusLine(library, console, live) },
            style = Type.status, color = Tone.secondary, maxLines = 1, overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(top = Space.Bond),
        )
        Row(
            Modifier.padding(top = Space.Group),
            horizontalArrangement = Arrangement.spacedBy(Space.Item),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (console.remotePlayIsOff) {
                // Nothing to press until it is turned on at the console.
                Text(
                    "Turn on Remote Play on the ${if (console.isPs5) "PS5" else "PS4"}",
                    style = Type.title3, color = Tone.primary, maxLines = 2, overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
            } else {
                PrimaryButton(
                    primaryTitle(console, live),
                    onClick = onPrimary,
                    // Gives way (and its label shortens) before it would push "…" off a narrow
                    // screen at a large font size.
                    modifier = Modifier.weight(1f, fill = false).primaryFocus(),
                    icon = { if (console.isPaired || console.playsOverInternet) PlayGlyph() else ArrowGlyph() },
                )
            }
            Box {
                GlassCircle(onClick = { menu = true }, label = "More actions") { MoreGlyph() }
                DropdownMenu(
                    expanded = menu,
                    onDismissRequest = { menu = false },
                    containerColor = Tone.raised,
                    shape = RoundedCornerShape(Corner.menu),
                ) {
                    // The Mac's order: what is done to this console, taking it off the list set
                    // apart, then the list's own action. Search and Settings have no menu bar here.
                    val rule = @Composable { HorizontalDivider(Modifier.padding(vertical = Space.Bond), color = Tone.line) }
                    // Setup happens on the console's own network; one known only from the account isn't on it.
                    if (console.isPaired && !console.isInternetOnly) {
                        DropdownMenuItem(text = { Text("Set Up Again…") }, onClick = {
                            menu = false
                            onSetUp()
                        })
                    }
                    // A console on this network the account can also reach: the internet path, tried from home.
                    if (canPlayOverInternet(console)) {
                        DropdownMenuItem(text = { Text("Play Over the Internet") }, onClick = {
                            menu = false
                            playOverInternet(context, console)
                        })
                    }
                    if ((console.isPaired && !console.isInternetOnly) || canPlayOverInternet(console)) rule()
                    DropdownMenuItem(
                        text = { Text("Remove from List", color = Tone.danger) },
                        onClick = {
                            menu = false
                            library.remove(console.id)
                        },
                    )
                    rule()
                    DropdownMenuItem(text = { Text("Add PlayStation…") }, onClick = {
                        menu = false
                        onAdd()
                    })
                    DropdownMenuItem(text = { Text("Search Again") }, onClick = {
                        menu = false
                        scope.launch { library.scan(askAccount = true) }
                    })
                    DropdownMenuItem(text = { Text("Settings") }, onClick = {
                        menu = false
                        onSettings()
                    })
                }
            }
        }
        val hint = when {
            // A game is open for it: the status line says so, and the main button goes back to it.
            liveStatus(live, console.id) != null -> null
            console.remotePlayIsOff -> remotePlayOffSteps(console) + " Then search again."
            // Over the internet needs no setup, and the status and the connection row already say so.
            console.playsOverInternet || console.isPaired -> null
            else -> setUpHint(LocalContext.current)
        }
        if (library.offersSignIn(console)) {
            SignInOffer(onSignIn = onSignIn, onDismiss = { library.dismissSignInOffer() })
        } else hint?.let {
            Text(
                it,
                style = Type.callout, color = Tone.secondary,
                modifier = Modifier.padding(top = Space.Related).widthIn(max = 420.dp),
            )
            // The hint says to search again, and the menu is a long way to go for it.
            if (console.remotePlayIsOff) {
                QuietButton(
                    "Search Again", { if (!library.isScanning) scope.launch { library.scan(askAccount = true) } },
                    // Stays enabled so the remote keeps its focus here while a search runs.
                    modifier = Modifier.offset(x = -QuietPad), prominent = true,
                )
            }
        }
    }
}

/**
 * Under a set-up console that doesn't answer, when no PSN sign-in is kept: the one thing that
 * would let it play from here. Said once, and "Not Now" keeps it away.
 */
@Composable
private fun SignInOffer(onSignIn: () -> Unit, onDismiss: () -> Unit) {
    Column(Modifier.padding(top = Space.Related).widthIn(max = 420.dp)) {
        Text(SIGN_IN_OFFER, style = Type.callout, color = Tone.secondary)
        // The quiet buttons carry their own padding (which is also the gap above them); pulled
        // left so the first word lines up with the text.
        Row(Modifier.offset(x = -QuietPad)) {
            QuietButton("Sign In…", onSignIn, prominent = true)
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

/** The status, plus when you last played when no game is open for it, as on the Mac. */
private fun statusLine(library: Library, c: Console, live: LiveSession?): String {
    liveStatus(live, c.id)?.let { return it }
    val status = library.statusLine(c)
    val played = library.playedAt(c) ?: return status
    val now = System.currentTimeMillis()
    val ago = if (now - played < 60_000) "just now"
    else DateUtils.getRelativeTimeSpanString(played, now, DateUtils.MINUTE_IN_MILLIS).toString().lowercase()
    return "$status · Played $ago"
}

/**
 * A console on this network that the account can also reach: a way to try the internet path
 * from home, as on the Mac.
 */
private fun canPlayOverInternet(c: Console): Boolean =
    c.internet != null && !c.playsOverInternet && c.internet.remotePlay

/** The Mac's words for the main button. A game already open for it is gone back to, not started again. */
internal fun primaryTitle(c: Console, live: LiveSession?): String = when {
    liveStatus(live, c.id) != null -> "Return to Game"
    c.playsOverInternet -> "Play"
    !c.isPaired -> "Set Up"
    c.state == ConsoleState.Resting -> "Wake and Play"
    c.state == ConsoleState.Unreachable -> "Try to Connect"
    else -> "Play"
}

/** Play, or back to the game already open for [c]. False when it needs setup first, which the caller offers. */
internal fun startGame(context: Context, c: Console, live: LiveSession?): Boolean {
    when {
        liveStatus(live, c.id) != null -> context.startActivity(
            // The open stream screen, brought forward as it is; a second one would ask the console twice.
            Intent(context, StreamActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_REORDER_TO_FRONT),
        )
        // Over the internet needs no setup here: the account vouches for this device.
        c.playsOverInternet -> if (!c.remotePlayIsOff) playOverInternet(context, c)
        c.isPaired -> play(context, c)
        else -> return false
    }
    return true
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
private fun InfoRow(icon: @Composable () -> Unit, headline: String, dim: Boolean, detail: @Composable () -> Unit) {
    // One element for a screen reader, as on Apple: the headline, then what it means.
    Row(Modifier.semantics(mergeDescendants = true) {}, horizontalArrangement = Arrangement.spacedBy(Space.Item)) {
        // As tall as the headline's line (at the system's font size), so the icon sits on it
        // with one line under it or two.
        Box(Modifier.size(28.dp, lineHeight(Type.headline)), contentAlignment = Alignment.Center) { icon() }
        Column(verticalArrangement = Arrangement.spacedBy(Space.Bond)) {
            Text(headline, style = Type.headline, color = if (dim) Tone.secondary else Tone.primary)
            detail()
        }
    }
}

/** One line of [style] in dp, which grows with the system's font size. */
@Composable
private fun lineHeight(style: TextStyle) = with(LocalDensity.current) { style.lineHeight.toDp() }

@Composable
private fun InfoRow(icon: @Composable () -> Unit, headline: String, detail: String?, dim: Boolean) =
    InfoRow(icon, headline, dim) { detail?.let { Text(it, style = Type.body, color = Tone.secondary) } }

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

/** The game controller Home names ([shownPad]), with its battery, kept current as pads come and go. */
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
        val pads = InputDevice.getDeviceIds().asSequence().mapNotNull(InputDevice::getDevice).filter { isController(it) }.toList()
        shownPad(pads) { it.isExternal }?.let { d ->
            var charging = false
            var level: Float? = null
            if (!d.isExternal) {
                // A handheld's built-in controls run on the device's own battery.
                val bm = context.getSystemService(BatteryManager::class.java)
                charging = bm.isCharging
                level = bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY).takeIf { it in 0..100 }?.let { it / 100f }
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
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
    val tv = LocalContext.current.isTv
    InfoRow(
        icon = { PadGlyph(if (pad == null) Tone.secondary else Tone.primary, filled = pad != null) },
        headline = pad?.name ?: "No controller",
        dim = pad == null,
    ) {
        val level = pad?.battery
        when {
            // A phone has the controls on screen to fall back on; a TV has nothing else.
            pad == null -> Text(if (tv) "Turn it on before you play." else "Or use the controls on screen.", style = Type.body, color = Tone.secondary)
            level != null -> Battery(level, pad.charging)
            else -> Text(if (pad.charging) "Charging" else "Ready", style = Type.body, color = Tone.secondary)
        }
    }
}

/**
 * The system's own way of saying it: the battery glyph beside the figure, and only the glyph
 * turns red when the pad needs charging or new batteries.
 */
@Composable
private fun Battery(level: Float, charging: Boolean) {
    val percent = (level * 100).roundToInt()
    // Judged on the whole percent shown, so "20%" is never low.
    val low = !charging && percent < 20
    val state = if (charging) "Charging" else if (low) "Low battery" else null
    Row(
        Modifier.clearAndSetSemantics { contentDescription = state?.let { "$it, $percent%" } ?: "Battery $percent%" },
        horizontalArrangement = Arrangement.spacedBy(Space.Bond),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        BatteryGlyph(level, charging, if (low) Tone.danger else Tone.secondary)
        Text(
            state?.let { "$it · $percent%" } ?: "$percent%",
            style = Type.body.copy(fontFeatureSettings = "tnum"), color = Tone.secondary,
        )
    }
}

/**
 * A battery on its side, filled in quarters as SF Symbols' `battery.25percent` and its kin, on
 * the other glyphs' stroke. Charging shows it full with a bolt cut through it.
 */
@Composable
private fun BatteryGlyph(level: Float, charging: Boolean, color: Color) {
    Canvas(Modifier.size(26.dp, 13.dp)) {
        val line = size.height * 0.10f
        val nub = size.width * 0.07f
        val body = Size(size.width - nub - line, size.height - line)
        val corner = CornerRadius(size.height * 0.26f)
        drawRoundRect(color.copy(alpha = color.alpha * 0.55f), Offset(line / 2, line / 2), body, corner, style = Stroke(line))
        drawRoundRect(
            color.copy(alpha = color.alpha * 0.55f),
            Offset(size.width - nub, size.height * 0.33f), Size(nub * 0.7f, size.height * 0.34f), CornerRadius(nub * 0.35f),
        )
        val quarters = when {
            charging -> 4
            level < 0.13f -> 0
            level < 0.38f -> 1
            level < 0.63f -> 2
            level < 0.88f -> 3
            else -> 4
        }
        val inset = line * 2
        val full = body.width - inset * 2 + line
        if (quarters > 0) {
            drawRoundRect(
                color, Offset(inset, inset), Size(full * quarters / 4f, size.height - inset * 2),
                CornerRadius(size.height * 0.12f),
            )
        }
        if (charging) {
            // Cut out of the fill in the page's own dark, so it reads over any backdrop tone.
            val cx = (body.width + line) / 2
            val h = size.height
            drawPath(Path().apply {
                moveTo(cx + h * 0.10f, h * 0.14f)
                lineTo(cx - h * 0.26f, h * 0.56f)
                lineTo(cx - h * 0.02f, h * 0.56f)
                lineTo(cx - h * 0.10f, h * 0.86f)
                lineTo(cx + h * 0.26f, h * 0.44f)
                lineTo(cx + h * 0.02f, h * 0.44f)
                close()
            }, Tone.ink)
        }
    }
}

/**
 * Home with no console in it, as `FindingView` on Apple: the first-launch page, the first
 * search, and what to check while the search goes on. One screen throughout, so the backdrop
 * stays put while the words change.
 */
@Composable
private fun Finding(library: Library, onAdd: () -> Unit, onSignIn: () -> Unit) {
    // Without a sign-in there is one more thing to try: the account can reach a console that
    // isn't on this network.
    val signedOut = library.account == PsnAccount.SignedOut
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    val tv = context.isTv
    val steps = remember(context) {
        listOf(
            ScreenStep("Turn your PlayStation on, or leave it asleep (rest mode).") { PowerGlyph(Tone.secondary) },
            ScreenStep("On your PS5, turn on Enable Remote Play in Settings ›\u00A0System ›\u00A0Remote Play.") { GearGlyph(Tone.secondary) },
            ScreenStep("Keep it on the same network as ${context.thisDevice}.") { WifiGlyph(3, Tone.secondary) },
        )
    }
    val searchAgain = "Search Again" to { scope.launch { library.scan() }; Unit }
    when {
        library.needsWelcome -> MessageScreen(
            mood = Mood.Standby, key = "finding",
            title = "Find your PlayStation",
            steps = if (signedOut) steps + ScreenStep(SIGN_IN_OFFER) { GlobeGlyph(Tone.secondary) } else steps,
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
            secondary = "Add PlayStation…" to onAdd,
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
            steps = if (signedOut) steps + ScreenStep(SIGN_IN_OFFER) { GlobeGlyph(Tone.secondary) } else steps,
            primary = searchAgain,
            secondary = "Add PlayStation…" to onAdd,
            tertiary = if (signedOut) "Sign In…" to onSignIn else null,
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
    /** One more quiet way out, for the rare screen with three. */
    tertiary: Pair<String, () -> Unit>? = null,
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
                    Modifier.padding(top = Space.Item),
                    horizontalArrangement = Arrangement.spacedBy(Space.Bond),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Spinner()
                    Text(it, style = Type.body, color = Tone.secondary)
                }
            }
            message?.let {
                Text(
                    it, style = Type.body, color = Tone.secondary, textAlign = TextAlign.Center,
                    modifier = Modifier.padding(top = Space.Item).widthIn(max = 380.dp),
                )
            }
            if (steps.isNotEmpty()) {
                Column(
                    Modifier.padding(top = Space.Group).widthIn(max = 380.dp),
                    verticalArrangement = Arrangement.spacedBy(Space.Related),
                ) {
                    for (step in steps) {
                        Row(horizontalArrangement = Arrangement.spacedBy(Space.Item)) {
                            // As tall as the text's first line, so the glyph sits on it beside one line or two.
                            Box(Modifier.size(24.dp, lineHeight(Type.body)), contentAlignment = Alignment.Center) { step.glyph() }
                            Text(step.text, style = Type.body, color = Tone.primary)
                        }
                    }
                }
            }
            primary?.let { (title, run) ->
                Column(
                    // Apple's 280, wider only when a label at a large font size needs it.
                    Modifier.padding(top = Space.Block).widthIn(min = 280.dp).width(IntrinsicSize.Max),
                    verticalArrangement = Arrangement.spacedBy(Space.Related),
                ) {
                    // Equal width and height: the primary on top in white, the others the same
                    // shape in plain glass, so they read as one set with an order.
                    PrimaryButton(title, run, modifier = Modifier.fillMaxWidth().primaryFocus(), size = ControlSize.Large)
                    secondary?.let { (t, run) -> GlassButton(t, run, modifier = Modifier.fillMaxWidth()) }
                    tertiary?.let { (t, run) -> GlassButton(t, run, modifier = Modifier.fillMaxWidth()) }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun AddConsoleSheet(library: Library, close: () -> Unit) {
    val scope = rememberCoroutineScope()
    val typed = rememberTextFieldState()
    val address = typed.text.toString()
    var busy by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    // Typing again takes the last answer away.
    LaunchedEffect(address) { failed = false }
    val parts = address.trim().split('.')
    val valid = parts.size == 4 && parts.all { p -> p.toIntOrNull()?.let { it in 0..255 } == true }
    // Still on its way to an address: no part over 255, no more than four parts.
    val canBecomeValid = parts.size <= 4 && parts.all { p -> p.isEmpty() || p.toIntOrNull()?.let { it in 0..255 } == true }
    val submit = {
        if (valid && !busy) {
            busy = true
            failed = false
            scope.launch {
                val ok = library.add(parts.joinToString(".") { it.toInt().toString() })
                busy = false
                if (ok) close() else failed = true
            }
        }
        Unit
    }
    // The Mac's form sheet: title, instructions, one field, a status line, Cancel beside the action.
    // An address is longer than a code, so it is set a size down and unspaced.
    val field = Type.code.copy(fontSize = 24.sp, lineHeight = 34.sp, letterSpacing = 0.sp, textAlign = TextAlign.Center, color = Tone.primary)
    // As on the Mac, it can't be closed while it looks: the search would carry on unseen.
    Sheet(onDismissRequest = close, dismissible = !busy) {
        Column(Modifier.padding(horizontal = Layout.sheet).padding(bottom = Layout.sheet).imePadding()) {
            Text("Add PlayStation", style = Type.title2)
            Text(
                "Type its IP address. On the PlayStation, it’s under Settings ›\u00A0Network ›\u00A0Connection Status.",
                style = Type.body, color = Tone.secondary, modifier = Modifier.padding(top = Space.Item),
            )
            BasicTextField(
                state = typed,
                // Digits and dots only; some decimal pads type a comma for the dot.
                inputTransformation = {
                    val kept = asCharSequence().toString().replace(',', '.').filter { it.isDigit() || it == '.' }.take(15)
                    if (kept != asCharSequence().toString()) replace(0, length, kept)
                },
                // Read-only rather than disabled while it looks, so the keyboard and the ring stay.
                readOnly = busy,
                lineLimits = TextFieldLineLimits.SingleLine,
                textStyle = field,
                cursorBrush = SolidColor(Tone.primary),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal, imeAction = ImeAction.Done),
                onKeyboardAction = { submit() },
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = Space.Group)
                    .field()
                    .padding(vertical = Space.Related)
                    .semantics { contentDescription = "IP address" },
                decorator = { inner ->
                    Box(contentAlignment = Alignment.Center) {
                        if (address.isEmpty()) Text("192.168.1.30", style = field, color = Tone.faint)
                        inner()
                    }
                },
            )
            FormStatus(
                when {
                    failed -> "No PlayStation answered at that address."
                    busy -> "Looking for it…"
                    !canBecomeValid -> "Each number goes up to 255, as in 192.168.1.30."
                    else -> null
                },
                error = failed,
            )
            FormActions(onCancel = { if (!busy) close() }) {
                PrimaryButton("Add", submit, enabled = valid, size = ControlSize.Large, busy = busy)
            }
        }
    }
}
