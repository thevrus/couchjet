package dev.couchjet.android

import androidx.compose.foundation.focusGroup
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.DrawerState
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalDrawerSheet
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.RadioButton
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderState
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusProperties
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.compose.runtime.rememberCoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** Rows sit 12 dp in from the sheet's edge with round ends, like Material's drawer items. */
internal val RowShape = RoundedCornerShape(28.dp)
internal val RowInset = 12.dp
/** PlayStation blue lifted enough to read as small text on the sheet (the stock blue is 3.9:1). */
internal val HeaderBlue = Color(0xFF66B2FF)

/**
 * Settings as Material's modal navigation drawer over Home. Opened by the gear or Options;
 * closed by Back (with the predictive peek), a tap on the scrim, a swipe, or Options again.
 * [byController] is true when Options opened it, so the ring starts inside.
 * No edge swipe opens it: the system Back gesture and the console row own that edge.
 */
@Composable
fun SettingsDrawer(state: DrawerState, byController: Boolean, content: @Composable () -> Unit) {
    val open = state.targetValue == DrawerValue.Open || !state.isClosed
    // Blue for the switches, radios, slider and picked segment; everything else is the app theme.
    val colors = MaterialTheme.colorScheme.copy(
        primary = Tone.blue,
        onPrimary = Color.White,
        secondaryContainer = Tone.blue.copy(alpha = 0.32f),
        onSecondaryContainer = Tone.primary,
        outline = Color.White.copy(alpha = 0.24f),
        outlineVariant = Color.White.copy(alpha = 0.08f),
    )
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

/** Account, Picture, Controllers and Sound, in the Apple app's order. Each change is saved at once. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SettingsContent(byController: Boolean) {
    var showLicenses by remember { mutableStateOf(false) }
    if (showLicenses) {
        LicensesContent(onBack = { showLicenses = false })
        return
    }
    var showButtons by remember { mutableStateOf(false) }
    if (showButtons) {
        ButtonsContent(onBack = { showButtons = false })
        return
    }
    val context = LocalContext.current
    val settings = remember { AppSettings.of(context) }
    // Only a visual context has a display (this one always is): otherwise there is no HDR to offer.
    val screenHdr = remember { runCatching { context.display?.isHdr == true }.getOrDefault(false) }
    var signedIn by remember { mutableStateOf(!Pairing.accountId(context).isNullOrBlank()) }
    // Read again after a sign-in from here.
    val onlineId = remember(signedIn) { Pairing.onlineId(context) }
    var signingIn by remember { mutableStateOf(false) }

    var quality by remember { mutableStateOf(settings.quality) }
    var frameRate by remember { mutableIntStateOf(settings.frameRate) }
    var hdr by remember { mutableStateOf(settings.hdr) }
    var smoother by remember { mutableStateOf(settings.smootherMotion) }
    var haptics by remember { mutableStateOf(settings.haptics) }
    var touch by remember { mutableStateOf(settings.touchControls) }
    var glyphs by remember { mutableStateOf(settings.glyphs) }
    var muted by remember { mutableStateOf(settings.muted) }
    var updateMode by remember { mutableStateOf(settings.updateMode) }
    var countInstall by remember { mutableStateOf(settings.countInstall) }
    val volume = remember { SliderState(settings.volume) }
    // With a controller, start on the first choice so the ring is inside the drawer. Options is
    // taken before Compose sees it, so [byController] says a controller opened it.
    val first = remember { FocusRequester() }
    val inputMode = LocalInputModeManager.current
    LaunchedEffect(Unit) { if (byController || inputMode.inputMode == InputMode.Keyboard) runCatching { first.requestFocus() } }

    Column(Modifier.verticalScroll(rememberScrollState()).padding(bottom = 24.dp)) {
        Text(
            "Settings",
            style = MaterialTheme.typography.headlineSmall,
            modifier = Modifier.padding(start = 28.dp, end = 28.dp, top = 24.dp, bottom = 8.dp).semantics { heading() },
        )

        Section("Account", first = true) {
            if (signedIn) {
                // Signed in, but the sign-in itself is gone (key lost, ran out, an older build):
                // pairing still knows the account, play over the internet needs a new sign-in.
                val kept = remember(signedIn, signingIn) { KeystoreTokenStore(context).isKept() }
                Item(onlineId ?: "Signed in", trailing = { Row {
                    if (!kept) {
                        TextButton(onClick = { signingIn = true }, modifier = Modifier.focusRing(CircleShape)) {
                            Text("Sign in again", color = Tone.primary)
                        }
                    }
                    TextButton(
                        onClick = {
                            Pairing.signOut(context)
                            signedIn = false
                            // The focused button is gone; keep a controller user in the drawer.
                            runCatching { first.requestFocus() }
                        },
                        modifier = Modifier.focusRing(CircleShape),
                    ) { Text("Sign out", color = Tone.danger) }
                } })
            } else {
                // Signing in here lets the account's consoles play over the internet.
                Item("Not signed in", dim = true, trailing = {
                    TextButton(onClick = { signingIn = true }, modifier = Modifier.focusRing(CircleShape)) {
                        Text("Sign in", color = Tone.primary)
                    }
                })
            }
        }
        if (signingIn) {
            SignInDialog(
                onSignedIn = {
                    signingIn = false
                    signedIn = true
                },
                close = { signingIn = false },
            )
        }

        Section("Picture", Modifier.selectableGroup()) {
            Quality.entries.forEachIndexed { i, q ->
                RadioItem(
                    q.title,
                    quality == q,
                    if (i == 0) Modifier.focusRequester(first) else Modifier,
                    supporting = if (q == Quality.Auto) "Matches the picture to your screen" else null,
                ) {
                    quality = q
                    settings.quality = q
                }
            }
            Item("Frame rate", supporting = "60 looks smoother. Applies next time you play.", below = {
                Choices(listOf(60, 30), frameRate, { "$it fps" }) {
                    frameRate = it
                    settings.frameRate = it
                }
            })
            if (screenHdr) {
                Toggle("Brighter colors (HDR)", hdr) {
                    hdr = it
                    settings.hdr = it
                }
            }
            Toggle("Smoother motion", smoother, supporting = "Turns 30 fps games into 60. Adds a short delay to what you press. Applies next time you play.") {
                smoother = it
                settings.smootherMotion = it
            }
        }

        Section("Controllers") {
            Toggle("Vibration", haptics) {
                haptics = it
                settings.haptics = it
            }
            Item(
                "Buttons",
                Modifier.clickable(role = Role.Button) { showButtons = true },
                ring = true,
                supporting = "Choose what each controller button does in a game",
            )
            // A TV has no touchscreen to put controls on.
            if (!context.isTv) {
                Toggle("On-screen controls", touch, supporting = "Shown when no controller is connected") {
                    touch = it
                    settings.touchControls = it
                }
                if (touch) {
                    Item("Button symbols", below = {
                        Choices(Glyphs.entries, glyphs, { it.name }) {
                            glyphs = it
                            settings.glyphs = it
                        }
                    })
                }
            }
        }

        Section("Sound") {
            Item("Volume", dim = muted, below = {
                Slider(
                    volume,
                    { volume.value = it },
                    onValueChangeFinished = { settings.volume = volume.value },
                    enabled = !muted,
                    modifier = Modifier.fillMaxWidth().focusRing(CircleShape)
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
            Toggle("Mute game sound", muted, supporting = "Silences the game on ${context.thisDevice} only") {
                muted = it
                settings.muted = it
            }
        }

        if (Updates.enabled) {
            Section("Updates") {
                val update by Updates.state.collectAsState()
                Item("Install updates", supporting = "Automatically installs when you leave Couchjet, never during a game.", below = {
                    Choices(UpdateMode.entries, updateMode, { it.title }) {
                        updateMode = it
                        settings.updateMode = it
                    }
                })
                val ready = update.canAccept
                val busy = update.busy
                Item(
                    update.summary(),
                    supporting = if (ready) "Update now" else if (busy) null else "Check now",
                    trailing = {
                        if (!busy) TextButton(
                            onClick = { if (ready) Updates.accept(context) else Updates.checkNow(context) },
                            modifier = Modifier.focusRing(CircleShape),
                        ) { Text(if (ready) "Update" else "Check") }
                    },
                )
            }
        }

        Section("Privacy") {
            Toggle(
                "Count this install",
                countInstall,
                supporting = "Once a day, sends the app version and whether this is a phone or a TV. No account, no device ID, nothing about your consoles.",
            ) {
                countInstall = it
                settings.countInstall = it
            }
        }

        Section("Help") {
            var copied by remember { mutableStateOf(false) }
            val scope = rememberCoroutineScope()
            LaunchedEffect(copied) {
                if (copied) {
                    delay(4000)
                    copied = false
                }
            }
            Item(
                "Report a problem",
                Modifier.clickable(role = Role.Button) {
                    scope.launch {
                        Diagnostics.copy(context)
                        copied = true
                    }
                },
                ring = true,
                supporting = if (copied) "Copied. Paste it into your report." else
                    "Copies the app and Android versions, ${context.thisDevice}’s model, the picture you asked for, the last minute of your last game’s log, and the last crash if Couchjet crashed in the past 30 days. Your console’s name, network addresses and keys are left out.",
            )
        }

        Section("About") {
            Item(
                "Licenses",
                Modifier.clickable(role = Role.Button) { showLicenses = true },
                ring = true,
                supporting = "Open-source packages in Couchjet",
            )
        }
    }
}

/** A Material list subheader over its rows, with a divider above every section but the first. */
@Composable
private fun Section(title: String, modifier: Modifier = Modifier, first: Boolean = false, content: @Composable ColumnScope.() -> Unit) {
    if (!first) HorizontalDivider(Modifier.padding(horizontal = 28.dp, vertical = 8.dp))
    Text(
        title,
        style = MaterialTheme.typography.titleSmall,
        color = HeaderBlue,
        modifier = Modifier.padding(start = 28.dp, end = 28.dp, top = 12.dp, bottom = 4.dp).semantics { heading() },
    )
    Column(modifier, content = content)
}

/** One row of a radio list: [selected] shows in its radio button, and the whole row picks it. */
@Composable
internal fun RadioItem(
    title: String,
    selected: Boolean,
    modifier: Modifier = Modifier,
    supporting: String? = null,
    onClick: () -> Unit,
) = Item(
    title,
    modifier.selectable(selected, role = Role.RadioButton, onClick = onClick),
    ring = true,
    supporting = supporting,
    leading = { RadioButton(selected = selected, onClick = null) },
)

/**
 * One Material list item. [modifier] carries the row's click, so the whole width is the target,
 * and [ring] puts the controller ring round the row;
 * [below] holds a control that needs the full width (a slider or a segmented choice).
 */
@Composable
internal fun Item(
    title: String,
    modifier: Modifier = Modifier,
    ring: Boolean = false,
    supporting: String? = null,
    dim: Boolean = false,
    leading: (@Composable () -> Unit)? = null,
    trailing: (@Composable () -> Unit)? = null,
    below: (@Composable () -> Unit)? = null,
) {
    ListItem(
        headlineContent = { Text(title, color = if (dim) Tone.secondary else Tone.primary) },
        modifier = Modifier.padding(horizontal = RowInset).then(if (ring) Modifier.focusRing(RowShape) else Modifier)
            .clip(RowShape).then(modifier),
        supportingContent = if (supporting == null && below == null) null else {
            {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    supporting?.let { Text(it) }
                    below?.invoke()
                }
            }
        },
        leadingContent = leading,
        trailingContent = trailing,
        colors = ListItemDefaults.colors(containerColor = Color.Transparent, supportingColor = Tone.secondary),
    )
}

/** The whole row toggles, so the target is the full width and not just the switch. */
@Composable
private fun Toggle(title: String, checked: Boolean, supporting: String? = null, onChange: (Boolean) -> Unit) {
    Item(
        title,
        Modifier.toggleable(checked, role = Role.Switch, onValueChange = onChange),
        ring = true,
        supporting = supporting,
        trailing = { Switch(checked = checked, onCheckedChange = null) },
    )
}

/** Two or three short choices as Material's single-choice segmented buttons. */
@Composable
private fun <T> Choices(options: List<T>, selected: T, label: (T) -> String, onPick: (T) -> Unit) {
    SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
        options.forEachIndexed { i, o ->
            val shape = SegmentedButtonDefaults.itemShape(i, options.size)
            SegmentedButton(
                selected = o == selected,
                onClick = { onPick(o) },
                shape = shape,
                modifier = Modifier.focusRing(shape),
                label = { Text(label(o)) },
            )
        }
    }
}
