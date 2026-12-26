package dev.couchjet.android

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.MutableTransitionState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.spring
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.focusGroup
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.DrawerState
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalDrawerSheet
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderState
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusProperties
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.disabled
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Apple's grouped form: rows gathered on one surface a step lighter than the sheet, with a
 * line between rows that starts where the text does. The surface has no outline of its own.
 */
private val GroupShape = RoundedCornerShape(Corner.group)
/** How far a group sits in from the drawer's edges, and a row's words from the group's. */
internal val GroupInset = Space.Inset
internal val RowPad = Space.Inset

/**
 * Settings as Material's modal navigation drawer over Home, where Apple has a sheet. Inside, it
 * is the narrow iPad sheet: the list of pages first, and a page in its place when one is picked.
 * Opened by the gear or Options; closed by Back (with the predictive peek), a tap on the scrim,
 * a swipe, or Options again.
 * [byController] is true when Options opened it, so the ring starts inside.
 * No edge swipe opens it: the system Back gesture and the console row own that edge.
 */
@Composable
fun SettingsDrawer(state: DrawerState, byController: Boolean, content: @Composable () -> Unit) {
    val open = state.targetValue == DrawerValue.Open || !state.isClosed
    val colors = settingsColors()
    ModalNavigationDrawer(
        drawerContent = {
            MaterialTheme(colorScheme = colors) {
                ModalDrawerSheet(
                    state,
                    drawerContainerColor = Tone.raised,
                    // The system bars' insets, plus a TV's overscan margin.
                    windowInsets = Layout.safe.only(WindowInsetsSides.Vertical + WindowInsetsSides.Start),
                ) {
                    // Built fresh each time it opens, so it reads the saved settings and sign-in then.
                    if (open) SettingsContent(byController)
                }
            }
        },
        drawerState = state,
        gesturesEnabled = open,
    ) {
        // A controller can't wander behind the scrim into Home.
        Box(Modifier.fillMaxSize().focusProperties { onEnter = { if (open) cancelFocusChange() } }.focusGroup()) {
            content()
        }
    }
}

/**
 * Settings over the whole screen, a phone's take on the drawer: it rises over Home while
 * [visible] says so, and Back, the gesture or the chevron on the list close it ([onClose]).
 * [visible]'s current state stays true until it has finished leaving.
 */
@Composable
fun SettingsScreen(visible: MutableTransitionState<Boolean>, byController: Boolean, onClose: () -> Unit) {
    val rise = risePx()
    AnimatedVisibility(
        visibleState = visible,
        enter = fadeIn(Motion.swap(), initialAlpha = 0.2f) + slideInVertically(Motion.swap()) { rise },
        exit = fadeOut(Motion.leave()),
    ) {
        MaterialTheme(colorScheme = settingsColors()) {
            Box(
                Modifier.fillMaxSize().background(Tone.raised)
                    .windowInsetsPadding(Layout.safe)
                    // Touches stay on Settings, not on Home under it.
                    .pointerInput(Unit) { awaitPointerEventScope { while (true) awaitPointerEvent() } }
                    .focusGroup(),
            ) {
                SettingsContent(byController, onClose)
            }
        }
    }
}

/** PlayStation blue for the switches and the slider; everything else is the app theme. */
@Composable
private fun settingsColors(): ColorScheme {
    val base = MaterialTheme.colorScheme
    return remember(base) {
        base.copy(
            primary = Tone.blue,
            onPrimary = Color.White,
            secondaryContainer = Tone.blue.copy(alpha = 0.32f),
            onSecondaryContainer = Tone.primary,
            outline = Color.White.copy(alpha = 0.24f),
            outlineVariant = Color.White.copy(alpha = 0.08f),
        )
    }
}

/** The pages of Settings, in the Apple app's order and under its names. */
private enum class Page(val title: String) {
    Account("PlayStation Network"),
    Picture("Picture"),
    Controller("Controller"),
    Buttons("Buttons"),
    Sound("Sound"),
    Updates("Software Update"),
    Help("Help"),
    Licenses("Licenses"),
}

/** The Picture setting's use, upside and cost, under the choices. The Mac's words. */
internal fun qualityNote(q: Quality): String = when (q) {
    Quality.Auto -> "Picks what looks best on your screen. Good for most people."
    Quality.Sharp -> "The clearest picture. Needs strong Wi-Fi, or it may freeze or stutter."
    Quality.Balanced -> "Almost as clear, and more steady on ordinary Wi-Fi."
    Quality.Light -> "Blurrier, but keeps playing when Wi-Fi is weak or busy."
}

/** Under the account's name: what the sign-in is for. The Mac's words, with [device] as "this phone" or "this TV". */
internal fun accountNote(signedIn: Boolean, device: String): String =
    if (signedIn) "Signed in to PlayStation Network. Couchjet uses your account to set up a PlayStation on $device."
    else "Sign in to set up a PlayStation on $device. Your password goes to Sony, not to Couchjet."

/**
 * Why to sign in again while signed in, or null when there is no need: the name from an older
 * sign-in wasn't kept (the Mac's case), or the sign-in itself is gone from the keystore, which
 * play over the internet needs.
 */
internal fun signInAgainNote(onlineId: String?, kept: Boolean, device: String): String? = when {
    onlineId == null -> "Sign in again once to show your PlayStation Network name here."
    !kept -> "Playing over the internet needs the sign-in kept on $device. Signing in again may fix it."
    else -> null
}

/** The list of pages, or the page picked from it. Each change is saved at once. */
@Composable
private fun SettingsContent(byController: Boolean, onClose: (() -> Unit)? = null) {
    var page by remember { mutableStateOf<Page?>(null) }
    // Full screen, Back on the list closes Settings (a page's own Back returns to the list).
    if (onClose != null) BackHandler(enabled = page == null, onBack = onClose)
    // The page last open: the ring goes back to its row.
    var recent by remember { mutableStateOf<Page?>(null) }
    val back = { page = null }
    val rise = risePx()
    AnimatedContent(
        targetState = page,
        transitionSpec = { Motion.riseIn(rise) },
        label = "settings page",
    ) { shown ->
        when (shown) {
            null -> PageList(byController, recent, onClose) {
                recent = it
                page = it
            }
            Page.Account -> AccountPage(back)
            Page.Picture -> PicturePage(back)
            Page.Controller -> ControllerPage(back)
            Page.Buttons -> ButtonsContent(back)
            Page.Sound -> SoundPage(back)
            Page.Updates -> UpdatesPage(back)
            Page.Help -> HelpPage(back)
            Page.Licenses -> LicensesContent(back)
        }
    }
}

/** The account on top, the categories, then the pages about the app itself: Apple's sidebar. */
@Composable
private fun PageList(byController: Boolean, recent: Page?, onClose: (() -> Unit)?, open: (Page) -> Unit) {
    val context = LocalContext.current
    val accountVersion = Pairing.accountVersion
    val signedIn = remember(accountVersion) { !Pairing.accountId(context).isNullOrBlank() }
    val onlineId = remember(accountVersion) { Pairing.onlineId(context) }
    // With a controller the ring starts inside the drawer: on the row last opened, or the account.
    // Options is taken before Compose sees it, so [byController] says a controller opened it.
    val start = remember { FocusRequester() }
    val inputMode = LocalInputModeManager.current
    LaunchedEffect(Unit) { if (byController || inputMode.inputMode == InputMode.Keyboard) runCatching { start.requestFocus() } }
    fun at(item: Page) = if (item == (recent ?: Page.Account)) Modifier.focusRequester(start) else Modifier

    Column(Modifier.verticalScroll(rememberScrollState()).padding(bottom = Space.Group)) {
        if (onClose != null) {
            SubpageHeader("Settings", remember { FocusRequester() }, onClose, backLabel = "Close Settings")
        } else {
            Text(
                "Settings",
                style = Type.screen,
                modifier = Modifier.padding(start = GroupInset, end = GroupInset, top = Space.Group).semantics { heading() },
            )
        }
        FormSection {
            FormRow(
                if (signedIn) onlineId ?: "PlayStation Network" else "Sign In",
                at(Page.Account).clickable(role = Role.Button) { open(Page.Account) },
                note = if (signedIn) (if (onlineId == null) "Signed in" else "PlayStation Network") else "with PlayStation Network",
                titleStyle = Type.headline,
                trailing = { ChevronForward() },
            )
        }
        FormSection {
            for (item in listOf(Page.Picture, Page.Controller, Page.Buttons, Page.Sound)) PageRow(item, at(item), open)
        }
        FormSection {
            for (item in listOf(Page.Updates, Page.Help, Page.Licenses)) PageRow(item, at(item), open)
        }
    }
}

@Composable
private fun PageRow(item: Page, modifier: Modifier, open: (Page) -> Unit) {
    FormRow(item.title, modifier.clickable(role = Role.Button) { open(item) }, trailing = { ChevronForward() })
}

/** The PlayStation Network sign-in. */
@Composable
private fun AccountPage(onBack: () -> Unit) {
    val context = LocalContext.current
    // Read again after a sign-in or sign-out, here or anywhere else, kept or not.
    val accountVersion = Pairing.accountVersion
    val signedIn = remember(accountVersion) { !Pairing.accountId(context).isNullOrBlank() }
    val onlineId = remember(accountVersion) { Pairing.onlineId(context) }
    var signingIn by remember { mutableStateOf(false) }
    // Signed in, but the sign-in itself is gone (key lost, ran out, an older build): pairing
    // still knows the account, play over the internet needs a new sign-in.
    val kept = remember(accountVersion, signingIn) { KeystoreTokenStore(context).isKept() }
    val again = if (signedIn) signInAgainNote(onlineId, kept, context.thisDevice) else null
    // The focused button goes away on a sign-in or a sign-out; the ring finds the new one.
    SettingsPage(Page.Account.title, onBack, refocus = signedIn) { first ->
        FormSection {
            Column(
                Modifier.fillMaxWidth().padding(horizontal = RowPad, vertical = Space.Group),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Text(
                    if (signedIn) onlineId ?: "PlayStation Network" else "PlayStation Network",
                    style = Type.title2, maxLines = 1, overflow = TextOverflow.Ellipsis,
                )
                Text(
                    accountNote(signedIn, context.thisDevice),
                    style = Type.body, color = Tone.secondary, textAlign = TextAlign.Center,
                    modifier = Modifier.padding(top = Space.Item),
                )
                if (!signedIn) {
                    PrimaryButton(
                        "Sign In…", { signingIn = true },
                        Modifier.padding(top = Space.Related).focusRequester(first), size = ControlSize.Large,
                    )
                } else {
                    if (again != null) {
                        Text(
                            again,
                            style = Type.callout, color = Tone.secondary, textAlign = TextAlign.Center,
                            // Further from the note above than from the button it explains.
                            modifier = Modifier.padding(top = Space.Related),
                        )
                        GlassButton("Sign In Again…", { signingIn = true }, Modifier.padding(top = Space.Item).focusRequester(first))
                    }
                    // Consoles already set up keep working; only play over the internet stops.
                    GlassButton(
                        "Sign Out",
                        onClick = {
                            Pairing.signOut(context)
                        },
                        modifier = Modifier.padding(top = Space.Related).then(if (again == null) Modifier.focusRequester(first) else Modifier),
                        color = Tone.danger,
                    )
                }
            }
        }
        NetworkCheckSection()
    }
    if (signingIn) {
        // Pairing.accountVersion brings the page up to date, kept or not.
        SignInDialog(onSignedIn = { signingIn = false }, close = { signingIn = false })
    }
}

/** What the network check found, in one sentence. The Mac's words. */
internal fun networkNote(check: uniffi.rp_ffi.NetworkCheck): String = when {
    check.mapping == uniffi.rp_ffi.NetworkMapping.BLOCKED ->
        "No answer came back. This network may block internet play, or it is offline."
    check.carrierNat ->
        "Internet play may not connect here. This network shares one internet address with other customers, as mobile data often does."
    check.mapping == uniffi.rp_ffi.NetworkMapping.ENDPOINT_DEPENDENT ->
        "Internet play may not connect here. This network uses a different port for each connection, so the PS5 may not find this device."
    check.mapping == uniffi.rp_ffi.NetworkMapping.UNKNOWN -> "The check could not finish. Try again in a moment."
    else -> "This check found no problem on this network. Internet play also depends on your PS5's network, and some mobile networks still block it."
}

/** Asks two STUN servers how this network maps a connection. Touches no console and no PSN. */
@Composable
private fun NetworkCheckSection() {
    var checking by remember { mutableStateOf(false) }
    var note by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    FormSection {
        ActionRow(
            "Check network for internet play", if (checking) "Checking…" else "Check",
            noteBelow = true, note = note, usable = !checking,
        ) {
            checking = true
            scope.launch {
                val found = kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) { uniffi.rp_ffi.checkNetwork() }
                note = networkNote(found)
                checking = false
            }
        }
    }
}

@Composable
private fun PicturePage(onBack: () -> Unit) {
    val context = LocalContext.current
    val settings = remember { AppSettings.of(context) }
    // Only a visual context has a display (this one always is): otherwise there is no HDR to offer.
    val screenHdr = remember { runCatching { context.display?.isHdr == true }.getOrDefault(false) }
    var quality by remember { mutableStateOf(settings.quality) }
    var frameRate by remember { mutableIntStateOf(settings.frameRate) }
    var hdr by remember { mutableStateOf(settings.hdr) }
    var smoother by remember { mutableStateOf(settings.smootherMotion) }
    var sharper by remember { mutableStateOf(settings.sharperPicture) }
    SettingsPage(Page.Picture.title, onBack) { first ->
        FormSection {
            PickerRow(
                "Picture", Quality.entries, quality, { it.title }, Modifier.focusRequester(first),
                // The chosen setting's use, upside and cost.
                note = qualityNote(quality),
            ) {
                quality = it
                settings.quality = it
            }
            PickerRow(
                "Frame rate", listOf(60, 30), frameRate, { "$it fps" },
                note = "60 looks smoother. Changes apply the next time you play.",
            ) {
                frameRate = it
                settings.frameRate = it
            }
        }
        FormSection {
            if (screenHdr) {
                ToggleRow("Brighter colors (HDR)", hdr, note = "Brighter highlights and richer color on an HDR screen.") {
                    hdr = it
                    settings.hdr = it
                }
            }
            ToggleRow(
                "Smoother motion", smoother,
                note = "Turns 30 fps games into 60. Adds a short delay to what you press. Changes apply the next time you play.",
            ) {
                smoother = it
                settings.smootherMotion = it
            }
            ToggleRow(
                "Sharper picture (beta)", sharper,
                note = if (settings.sharperPictureTooSlow) {
                    "Off on this device. It didn't run well here. It tries again after the next app or system update."
                } else {
                    "Sharpens the picture when the screen is larger than the stream. Uses a little more battery. Changes apply the next time you play."
                },
            ) {
                sharper = it
                settings.sharperPicture = it
            }
        }
    }
}

@Composable
private fun ControllerPage(onBack: () -> Unit) {
    val context = LocalContext.current
    val settings = remember { AppSettings.of(context) }
    var haptics by remember { mutableStateOf(settings.haptics) }
    var strength by remember { mutableStateOf(settings.vibrationStrength) }
    var touch by remember { mutableStateOf(settings.touchControls) }
    var glyphs by remember { mutableStateOf(settings.glyphs) }
    SettingsPage(Page.Controller.title, onBack) { first ->
        FormSection {
            ToggleRow("Vibration", haptics, Modifier.focusRequester(first), note = "Feel hits, engines and footsteps in your hands.") {
                haptics = it
                settings.haptics = it
            }
            if (haptics) {
                PickerRow("Strength", VibrationStrength.entries, strength, { it.title }, note = "How hard the controller shakes.") {
                    strength = it
                    settings.vibrationStrength = it
                }
            }
        }
        // A TV has no touchscreen to put controls on.
        if (!context.isTv) {
            FormSection {
                ToggleRow("On-screen controls", touch, note = "Play by touch when no controller is connected.") {
                    touch = it
                    settings.touchControls = it
                }
                if (touch) {
                    PickerRow("Button symbols", Glyphs.entries, glyphs, { it.name }) {
                        glyphs = it
                        settings.glyphs = it
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SoundPage(onBack: () -> Unit) {
    val context = LocalContext.current
    val settings = remember { AppSettings.of(context) }
    var muted by remember { mutableStateOf(settings.muted) }
    val volume = remember { SliderState(settings.volume) }
    SettingsPage(Page.Sound.title, onBack) { first ->
        FormSection {
            FormRow("Game volume", dim = muted, below = {
                Slider(
                    volume,
                    { volume.value = it },
                    onValueChangeFinished = { settings.volume = volume.value },
                    enabled = !muted,
                    // Muted, the slider can't take the ring: it starts on Mute instead.
                    modifier = Modifier.fillMaxWidth().then(if (muted) Modifier else Modifier.focusRequester(first))
                        // The stock step is 1% a press; a controller user wants 5%.
                        .onPreviewKeyEvent { e ->
                            val step = when (e.key) {
                                Key.DirectionLeft -> -0.05f
                                Key.DirectionRight -> 0.05f
                                else -> return@onPreviewKeyEvent false
                            }
                            if (e.type == KeyEventType.KeyDown) {
                                volume.value = (volume.value + step).coerceIn(0f, 1f)
                                settings.volume = volume.value
                            }
                            true
                        }
                        .semantics { contentDescription = "Game volume" },
                )
            })
            ToggleRow(
                "Mute game sound", muted, if (muted) Modifier.focusRequester(first) else Modifier,
                note = "Silences the game on ${context.thisDevice} only.",
            ) {
                muted = it
                settings.muted = it
            }
        }
    }
}

/** Settings › Software Update: the version, then how updates arrive and whether one is waiting. */
@Composable
private fun UpdatesPage(onBack: () -> Unit) {
    val context = LocalContext.current
    val settings = remember { AppSettings.of(context) }
    var updateMode by remember { mutableStateOf(settings.updateMode) }
    SettingsPage(Page.Updates.title, onBack) { first ->
        FormSection {
            FormRow("Couchjet", ring = false, trailing = { Text(BuildConfig.VERSION_NAME, style = Type.body, color = Tone.secondary) })
        }
        if (Updates.enabled) {
            FormSection {
                val update by Updates.state.collectAsState()
                PickerRow(
                    "Install updates", UpdateMode.entries, updateMode, { it.title }, Modifier.focusRequester(first),
                    note = "Automatically installs when you leave Couchjet, never during a game.",
                ) {
                    updateMode = it
                    settings.updateMode = it
                }
                val ready = update.canAccept
                // Under way: nothing to press until it is done, but the ring stays on the row.
                ActionRow(update.summary(), if (ready) "Update" else "Check Now", usable = !update.busy) {
                    if (ready) Updates.accept(context) else Updates.checkNow(context)
                }
            }
        } else {
            FormSection {
                FormRow("This copy of Couchjet was built from source, so it doesn’t check for updates.", ring = false, dim = true)
            }
        }
    }
}

@Composable
private fun HelpPage(onBack: () -> Unit) {
    val context = LocalContext.current
    var copied by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    LaunchedEffect(copied) {
        if (copied) {
            delay(4000)
            copied = false
        }
    }
    SettingsPage(Page.Help.title, onBack) { first ->
        FormSection {
            ActionRow(
                "Report a problem", "Copy Report", Modifier.focusRequester(first),
                noteBelow = true,
                note = if (copied) "Copied. Paste it into your report." else
                    "Copies the app and Android versions, ${context.thisDevice}’s model, the picture you asked for, the last minute of your last game’s log, and the last crash if Couchjet crashed in the past 30 days. Your console’s name, network addresses and keys are left out.",
            ) {
                scope.launch {
                    Diagnostics.copy(context)
                    copied = true
                }
            }
        }
    }
}

/**
 * A page in place of the list: Back and the page's name, then its sections. Back (the button,
 * the gesture, Circle) returns to the list. With a controller the ring starts on the control
 * that takes [first], or on Back when the page has none; [refocus] changing puts it there again,
 * for a page whose focused button can go away.
 */
@Composable
internal fun SettingsPage(
    title: String,
    onBack: () -> Unit,
    refocus: Any? = Unit,
    content: @Composable ColumnScope.(first: FocusRequester) -> Unit,
) {
    BackHandler(onBack = onBack)
    val back = remember { FocusRequester() }
    val first = remember { FocusRequester() }
    val inputMode = LocalInputModeManager.current
    LaunchedEffect(refocus) {
        if (inputMode.inputMode == InputMode.Keyboard) {
            // A frame later, so the control that takes [first] is on screen.
            withFrameNanos { }
            if (runCatching { first.requestFocus() }.isFailure) runCatching { back.requestFocus() }
        }
    }
    Column(Modifier.verticalScroll(rememberScrollState()).padding(bottom = Space.Group)) {
        SubpageHeader(title, back, onBack)
        content(first)
    }
}

/**
 * One group of a form: an optional [header] over it and [footer] under it, both quiet, and the
 * rows on one rounded surface between them.
 */
@Composable
internal fun FormSection(header: String? = null, footer: String? = null, content: @Composable ColumnScope.() -> Unit) {
    Column(Modifier.padding(horizontal = GroupInset).padding(top = Space.Group)) {
        header?.let {
            Text(
                it, style = Type.footnote, color = Tone.secondary,
                modifier = Modifier.padding(start = RowPad, end = RowPad, bottom = Space.Item).semantics { heading() },
            )
        }
        Column(
            Modifier.fillMaxWidth().clip(GroupShape).background(Tone.fill)
                // Every row draws the line under itself; a pixel short, the group hides its last one.
                .layout { measurable, constraints ->
                    val placeable = measurable.measure(constraints)
                    layout(placeable.width, (placeable.height - 1.dp.roundToPx()).coerceAtLeast(0)) { placeable.place(0, 0) }
                },
            content = content,
        )
        footer?.let {
            Text(it, style = Type.footnote, color = Tone.secondary, modifier = Modifier.padding(start = RowPad, end = RowPad, top = Space.Item))
        }
    }
}

/**
 * One row of a form: the [title] with its quiet [note] under it, and what the row shows or
 * switches at the [trailing] end, centred on them. [modifier] carries the row's click, so the
 * whole width is the target. [noteBelow] runs the note the full width, under a trailing value
 * too long to share a line with it, and [below] holds a control that needs the full width (a slider).
 * [line] false for a row that closes a group built row by row (a lazy list), which has no
 * [FormSection] to hide its last line.
 */
@Composable
internal fun FormRow(
    title: String,
    modifier: Modifier = Modifier,
    note: String? = null,
    dim: Boolean = false,
    ring: Boolean = true,
    noteBelow: Boolean = false,
    titleStyle: TextStyle = Type.body,
    titleMaxLines: Int = Int.MAX_VALUE,
    line: Boolean = true,
    trailing: (@Composable () -> Unit)? = null,
    below: (@Composable () -> Unit)? = null,
) {
    Column(
        Modifier.fillMaxWidth()
            .then(if (ring) Modifier.rowRing() else Modifier)
            .then(modifier)
            .drawBehind {
                if (!line) return@drawBehind
                val width = 1.dp.toPx()
                val from = RowPad.toPx()
                drawRect(Tone.line, Offset(from, size.height - width), Size(size.width - from, width))
            }
            .heightIn(min = 52.dp) // a row's height, not spacing
            .padding(horizontal = RowPad, vertical = Space.Related),
        verticalArrangement = Arrangement.Center,
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Space.Item)) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(Space.Bond)) {
                Text(
                    title, style = titleStyle, color = if (dim) Tone.secondary else Tone.primary,
                    maxLines = titleMaxLines, overflow = TextOverflow.Ellipsis,
                )
                if (!noteBelow) note?.let { Text(it, style = Type.subheadline, color = Tone.secondary) }
            }
            trailing?.invoke()
        }
        if (noteBelow) note?.let { Text(it, style = Type.subheadline, color = Tone.secondary, modifier = Modifier.padding(top = Space.Bond)) }
        below?.invoke()
    }
}

/**
 * The controller's ring for a row in a group, drawn just inside the row: the group clips its
 * rows to its own rounded shape, so a ring outside the row (as on a button) would be cut off.
 * It follows focus anywhere in the row, so a slider's row wears it too.
 */
@Composable
private fun Modifier.rowRing(): Modifier {
    var focused by remember { mutableStateOf(false) }
    val keys = LocalInputModeManager.current.inputMode == InputMode.Keyboard
    val shown by animateFloatAsState(
        if (focused && keys) 1f else 0f,
        // As the app's other rings: it appears at once, and only the old one fades.
        if (focused && keys) snap() else spring(stiffness = 1400f),
        label = "row ring",
    )
    return onFocusChanged { focused = it.hasFocus }.drawWithContent {
        drawContent()
        if (shown > 0.01f) {
            val width = 2.5.dp.toPx()
            // Ring geometry: just inside the row, so the group's clip doesn't cut it.
            val inset = 3.dp.toPx() + width / 2
            val radius = (Corner.group.toPx() - inset).coerceAtLeast(0f)
            drawRoundRect(
                Tone.primary.copy(alpha = shown),
                topLeft = Offset(inset, inset),
                size = Size(size.width - 2 * inset, size.height - 2 * inset),
                cornerRadius = CornerRadius(radius),
                style = Stroke(width),
            )
        }
    }
}

/** The whole row toggles, so the target is the full width and not just the switch. */
@Composable
internal fun ToggleRow(title: String, checked: Boolean, modifier: Modifier = Modifier, note: String? = null, onChange: (Boolean) -> Unit) {
    FormRow(
        title,
        modifier.toggleable(checked, role = Role.Switch, onValueChange = onChange),
        note = note,
        trailing = { Switch(checked = checked, onCheckedChange = null) },
    )
}

/**
 * A choice among a few, as Apple's menu picker: what is chosen shows at the row's end, and the
 * row opens a menu of all of them with the chosen one ticked. With a controller the menu opens
 * on that one.
 */
@Composable
internal fun <T> PickerRow(
    title: String,
    options: List<T>,
    selected: T,
    label: (T) -> String,
    modifier: Modifier = Modifier,
    note: String? = null,
    onPick: (T) -> Unit,
) {
    var open by remember { mutableStateOf(false) }
    val picked = remember { FocusRequester() }
    val inputMode = LocalInputModeManager.current
    LaunchedEffect(open) {
        if (open && inputMode.inputMode == InputMode.Keyboard) {
            withFrameNanos { }
            runCatching { picked.requestFocus() }
        }
    }
    FormRow(
        title,
        modifier.clickable(role = Role.DropdownList) { open = true },
        note = note,
        noteBelow = true,
        trailing = {
            Box {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Space.Bond)) {
                    Text(
                        label(selected), style = Type.body, color = Tone.secondary,
                        textAlign = TextAlign.End,
                        modifier = Modifier.widthIn(max = 160.dp),
                    )
                    UpDownGlyph()
                }
                DropdownMenu(
                    expanded = open,
                    onDismissRequest = { open = false },
                    containerColor = MaterialTheme.colorScheme.surfaceContainerHighest,
                    shape = RoundedCornerShape(Corner.menu),
                ) {
                    for (option in options) {
                        DropdownMenuItem(
                            text = { Text(label(option)) },
                            onClick = {
                                open = false
                                onPick(option)
                            },
                            // Every item keeps the tick's room (its size, not a gap), so the names line up.
                            leadingIcon = { if (option == selected) CheckGlyph() else Spacer(Modifier.size(16.dp)) },
                            modifier = if (option == selected) Modifier.focusRequester(picked) else Modifier,
                        )
                    }
                }
            }
        },
    )
}

/**
 * A row with one thing to do, named on a small capsule at its end as Apple's bordered button.
 * The whole row is the target, so a finger and a remote both have more than the capsule to hit.
 */
@Composable
internal fun ActionRow(
    title: String,
    action: String,
    modifier: Modifier = Modifier,
    note: String? = null,
    noteBelow: Boolean = false,
    usable: Boolean = true,
    onClick: () -> Unit,
) {
    var focused by remember { mutableStateOf(false) }
    FormRow(
        title,
        modifier
            .onFocusChanged { focused = it.isFocused }
            .focusProperties { canFocus = usable || focused }
            .clickable(role = Role.Button, onClickLabel = action) { if (usable) onClick() }
            .semantics { if (!usable) disabled() },
        note = note,
        noteBelow = noteBelow,
        trailing = if (!usable) null else {
            {
                Text(
                    action,
                    style = Type.subheadline.copy(fontWeight = FontWeight.Medium),
                    color = Tone.primary,
                    maxLines = 1,
                    modifier = Modifier.background(Tone.glass, CircleShape).padding(horizontal = Space.Inset, vertical = Space.Item),
                )
            }
        },
    )
}

// Glyphs, drawn here on the stroke of the theme's own.

/** A right chevron: the row opens a page. */
@Composable
private fun ChevronForward() = Chevron(Tone.secondary, Modifier.size(14.dp))

/** Two chevrons, one up and one down: the row opens a menu of choices. */
@Composable
private fun UpDownGlyph() {
    Canvas(Modifier.size(14.dp)) {
        val w = size.width
        drawPath(Path().apply {
            moveTo(w * 0.26f, w * 0.38f)
            lineTo(w * 0.5f, w * 0.14f)
            lineTo(w * 0.74f, w * 0.38f)
            moveTo(w * 0.26f, w * 0.62f)
            lineTo(w * 0.5f, w * 0.86f)
            lineTo(w * 0.74f, w * 0.62f)
        }, Tone.secondary, style = Stroke(width = w * 0.13f, cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

/** A tick beside the choice in use. */
@Composable
private fun CheckGlyph() {
    Canvas(Modifier.size(16.dp)) {
        val w = size.width
        drawPath(Path().apply {
            moveTo(w * 0.16f, w * 0.54f)
            lineTo(w * 0.4f, w * 0.78f)
            lineTo(w * 0.86f, w * 0.24f)
        }, Tone.primary, style = Stroke(width = w * 0.13f, cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}
