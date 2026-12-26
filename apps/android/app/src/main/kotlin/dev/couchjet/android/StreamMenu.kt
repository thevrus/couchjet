package dev.couchjet.android

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.Placeable
import androidx.compose.ui.layout.SubcomposeLayout
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.roundToInt
import kotlinx.coroutines.delay

/** What the quick menu shows. The activity owns every value; the menu only reads them. */
data class QuickMenuModel(
    val consoleName: String,
    /** The connection in plain words, or what went wrong turning the console off ([failed]). */
    val status: String,
    val failed: Boolean,
    val stats: StreamStats,
    /** "1920 × 1080 · H.265"; null until the console has said. */
    val picture: String?,
    /** The pad's charge as words; null with no pad, or one that can't say. */
    val controller: String?,
    /** elapsedRealtime when the game first showed; null before. */
    val playingSince: Long?,
    val soundMuted: Boolean,
    /** The quality the running stream asked for. */
    val quality: Quality,
    /** Whether this stream asked for HDR; null when the screen can't show it, so there is no switch. */
    val hdr: Boolean?,
    val turningOff: Boolean,
    /** No controller is connected: PS, Create and Options get a menu of their own, as on the Mac. */
    val consoleButtons: Boolean,
    /** The picture can change mid-game: not over the internet, where the engine refuses it. */
    val pictureChoices: Boolean = true,
)

/** What the quick menu's controls do. */
interface QuickMenuActions {
    fun resume()
    fun setQuality(q: Quality)
    fun setHdr(on: Boolean)
    fun toggleSound()
    /** A short press of a console button ([Btn] bit) for a player without a pad. */
    fun press(button: UInt)
    fun stop()
    fun stopAndTurnOff()
}

private enum class Sub { Picture, Buttons, Stop }

/**
 * The mid-game overlay, as on the Mac and iPad: the stream's figures on a pane of glass at the
 * top left and one short row of controls along the bottom, with the game left bright and running
 * behind them. Resume, Back, or a tap on the game closes it.
 *
 * Controller and remote: Resume takes focus when it opens, the D-pad moves along the row, and the
 * Picture, Buttons and Stop menus open above their pill with the current choice focused. Back
 * closes an open menu first, then the quick menu.
 */
@Composable
fun QuickMenu(m: QuickMenuModel, byKeys: Boolean, actions: QuickMenuActions) {
    var open by remember { mutableStateOf<Sub?>(null) }
    var lastOpen by remember { mutableStateOf<Sub?>(null) }
    val anchors = remember { mutableStateMapOf<Sub, LayoutCoordinates>() }
    var root by remember { mutableStateOf<LayoutCoordinates?>(null) }
    val pillFocus = remember { Sub.entries.associateWith { FocusRequester() } }
    val inputMode = LocalInputModeManager.current
    // Opened from a pad or remote: key mode, so Resume shows its ring even if the last input was a touch.
    LaunchedEffect(Unit) { if (byKeys) inputMode.requestInputMode(InputMode.Keyboard) }
    // A closed menu hands focus back to its pill, so the D-pad carries on from where it was.
    LaunchedEffect(open) {
        val back = lastOpen
        if (open == null && back != null) runCatching { pillFocus.getValue(back).requestFocus() }
    }
    BackHandler(enabled = open != null) { open = null }
    // A controller connecting takes the Buttons pill away: its menu goes with it, with nothing to hand focus back to.
    LaunchedEffect(m.consoleButtons, m.pictureChoices) {
        if ((!m.consoleButtons && open == Sub.Buttons) || (!m.pictureChoices && open == Sub.Picture)) {
            lastOpen = null
            open = null
        }
    }
    val toggle: (Sub) -> Unit = { s ->
        open = if (open == s) null else s
        if (open != null) lastOpen = open
    }
    Box(
        Modifier
            .fillMaxSize()
            .onGloballyPositioned { root = it }
            .semantics { paneTitle = "Quick menu" },
    ) {
        // No dimming: the picture is what the figures are about. A tap on it goes back to the game.
        Box(Modifier.fillMaxSize().pointerInput(Unit) { detectTapGestures { actions.resume() } })

        BoxWithConstraints(Modifier.fillMaxSize().windowInsetsPadding(Layout.safe)) {
            // A phone on its side is short and wide: the two cards go side by side there, where the
            // Mac would shed them.
            val sideBySide = maxHeight < 560.dp && maxWidth >= 600.dp
            Column(Modifier.fillMaxSize().padding(if (maxHeight < 480.dp) Space.Inset else Layout.gutter)) {
                Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.TopStart) {
                    ReadoutPanel(m.consoleName, m.status, m.failed, m.stats, m.picture, m.controller, m.playingSince, sideBySide)
                }
                // The panel's own padding is [Space.Inset], so the gap to the row is no larger.
                Box(Modifier.padding(top = Space.Inset).fillMaxWidth()) {
                    // Words where they fit, symbols alone on a narrow screen.
                    FirstThatFits(
                        vertical = false,
                        options = listOf(false, true).map { iconOnly ->
                            @Composable {
                                Controls(
                                    m, actions, iconOnly, menuOpen = open != null, pillFocus = pillFocus,
                                    anchor = { s, c -> anchors[s] = c }, toggle = toggle,
                                )
                            }
                        },
                    )
                }
            }
        }

        val sub = open
        val anchor = sub?.let { anchors[it] }
        val base = root
        if (sub != null && anchor != null && base != null && anchor.isAttached && base.isAttached) {
            // A tap anywhere else closes the menu and nothing more, as a click outside a Mac menu does.
            Box(Modifier.fillMaxSize().pointerInput(Unit) { detectTapGestures { open = null } })
            MenuPanel(
                at = base.localBoundingBoxOf(anchor),
                alignEnd = sub == Sub.Stop,
            ) {
                val close = { open = null; lastOpen = sub }
                when (sub) {
                    Sub.Picture -> {
                        MenuHeader("Quality")
                        Quality.entries.forEach { q ->
                            MenuItem(q.title, check = q == m.quality, autofocus = q == m.quality) { close(); actions.setQuality(q) }
                        }
                        m.hdr?.let { hdr ->
                            MenuDivider()
                            MenuItem("Brighter Colors (HDR)", check = hdr) { close(); actions.setHdr(!hdr) }
                        }
                    }
                    Sub.Buttons -> CONSOLE_BUTTONS.forEachIndexed { i, (title, bit) ->
                        MenuItem(title, autofocus = i == 0) { close(); actions.press(bit) }
                    }
                    Sub.Stop -> {
                        MenuItem("Stop Playing", icon = { CloseGlyph(it) }, autofocus = true) { close(); actions.stop() }
                        MenuItem(
                            "Stop and Turn Off ${m.consoleName}", icon = { PowerGlyph(it) }, enabled = !m.turningOff,
                        ) { close(); actions.stopAndTurnOff() }
                    }
                }
            }
        }
    }
}

/** PS, Create and Options as on the pad, for a player with no controller. */
private val CONSOLE_BUTTONS = listOf("PS" to Btn.PS, "Create" to Btn.CREATE, "Options" to Btn.OPTIONS)

/**
 * Back to the game, what gets flipped mid-game, then one menu each for the picture, the console's
 * buttons and leaving. Settings that restart the stream sit a tap deeper on purpose.
 */
@Composable
private fun Controls(
    m: QuickMenuModel,
    actions: QuickMenuActions,
    iconOnly: Boolean,
    menuOpen: Boolean,
    pillFocus: Map<Sub, FocusRequester>,
    anchor: (Sub, LayoutCoordinates) -> Unit,
    toggle: (Sub) -> Unit,
) {
    val probe = LocalProbe.current
    fun Modifier.anchoredAs(s: Sub) = if (probe) this else onGloballyPositioned { anchor(s, it) }
    Row(
        // A near miss beside a button must not close the menu.
        Modifier.pointerInput(Unit) { detectTapGestures { } },
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // White with black ink, like Play on the console's page.
        val resume = remember { FocusRequester() }
        if (!probe) LaunchedEffect(Unit) { runCatching { resume.requestFocus() } }
        val canFocus = !menuOpen
        fun Modifier.focusAs(s: Sub?) = if (probe) this else focusRequester(if (s == null) resume else pillFocus.getValue(s))
        StreamPill(
            "Resume", actions::resume, Modifier.focusAs(null), lit = true, iconOnly = iconOnly, canFocus = canFocus,
        ) { PlayGlyph(it, 14.dp) }
        Spacer(Modifier.width(Space.Group))
        Row(horizontalArrangement = Arrangement.spacedBy(Space.Item)) {
            StreamPill(
                if (m.soundMuted) "Sound Off" else "Sound On", actions::toggleSound,
                label = if (m.soundMuted) "Sound Off. Game sound is muted" else "Sound On. Game sound is playing",
                iconOnly = iconOnly, widest = "Sound Off", canFocus = canFocus,
            ) { SpeakerGlyph(it, muted = m.soundMuted) }
            // Over the internet the picture is fixed for the session: no menu that can only fail.
            if (m.pictureChoices) {
                StreamPill(
                    "Picture", { toggle(Sub.Picture) }, Modifier.focusAs(Sub.Picture).anchoredAs(Sub.Picture),
                    label = "Picture, ${m.quality.title}" + if (m.hdr == true) ", HDR" else "",
                    iconOnly = iconOnly, canFocus = canFocus,
                ) { PictureGlyph(it) }
            }
            // The pad already has these; they're for a player without one.
            if (m.consoleButtons) {
                StreamPill(
                    "Buttons", { toggle(Sub.Buttons) }, Modifier.focusAs(Sub.Buttons).anchoredAs(Sub.Buttons),
                    label = "Console buttons", iconOnly = iconOnly, canFocus = canFocus,
                ) { Box(Modifier.size(20.dp)) { PadGlyph(it, filled = true) } }
            }
        }
        Spacer(Modifier.width(Space.Group))
        StreamPill(
            "Stop", { toggle(Sub.Stop) }, Modifier.focusAs(Sub.Stop).anchoredAs(Sub.Stop),
            iconOnly = iconOnly, canFocus = canFocus,
        ) { StopGlyph(it) }
    }
}

private val MenuPad = Space.Item
/** A menu row's sides; with [MenuPad], the tick sits [Space.Inset] in from the menu's edge. */
private val MenuRowPad = Space.Item
/** The tick's or icon's slot: a size, not a gap. */
private val MenuSlot = 20.dp
private val MenuShape = RoundedCornerShape(Corner.menu)
/** Concentric with the menu, inside its padding. */
private val ItemShape = RoundedCornerShape(Corner.menu - MenuPad)

/** A pop-up menu above the pill at [at]: its left edge on the pill's, or its right edge for the last pill, kept on screen. */
@Composable
private fun MenuPanel(at: Rect, alignEnd: Boolean, content: @Composable ColumnScope.() -> Unit) {
    Column(
        Modifier
            .layout { measurable, c ->
                val p: Placeable = measurable.measure(c.copy(minWidth = 0, minHeight = 0))
                val margin = Space.Item.roundToPx()
                val x = (if (alignEnd) at.right.roundToInt() - p.width else at.left.roundToInt())
                    .coerceIn(margin, (c.maxWidth - p.width - margin).coerceAtLeast(margin))
                val y = (at.top.roundToInt() - p.height - margin).coerceAtLeast(margin)
                layout(c.maxWidth, c.maxHeight) { p.place(x, y) }
            }
            .widthIn(min = 220.dp)
            .width(IntrinsicSize.Max)
            .panelGlass(MenuShape)
            // Taps inside the menu but off an item keep it open.
            .pointerInput(Unit) { detectTapGestures { } }
            .padding(MenuPad),
        content = content,
    )
}

@Composable
private fun MenuHeader(title: String) {
    Text(
        title, style = Type.body.copy(fontSize = 13.sp, fontWeight = FontWeight.Medium), color = Color.White.copy(alpha = 0.5f),
        // Lined up with the items' words, past the tick's slot. The row under it is tall enough to
        // give the header its air below.
        modifier = Modifier.padding(start = MenuRowPad + MenuSlot + Space.Bond, end = MenuRowPad, top = Space.Bond),
    )
}

@Composable
private fun MenuDivider() {
    Box(Modifier.fillMaxWidth().padding(horizontal = MenuRowPad, vertical = Space.Bond).height(1.dp).background(Color.White.copy(alpha = 0.12f)))
}

/**
 * One row of a menu. The highlight is the Mac's: a blue fill under the row the pointer (here the
 * finger or the D-pad) is on. [check] null leaves no tick slot; [icon] fills the same slot.
 */
@Composable
private fun MenuItem(
    title: String,
    check: Boolean? = null,
    icon: (@Composable (Color) -> Unit)? = null,
    enabled: Boolean = true,
    autofocus: Boolean = false,
    onClick: () -> Unit,
) {
    val source = remember { MutableInteractionSource() }
    val focus = remember { FocusRequester() }
    if (autofocus) LaunchedEffect(Unit) { runCatching { focus.requestFocus() } }
    val focused by source.collectIsFocusedAsState()
    val pressed by source.collectIsPressedAsState()
    val keys = LocalInputModeManager.current.inputMode == InputMode.Keyboard
    val lit = enabled && (pressed || (focused && keys))
    val ink = if (enabled) Color.White else Color.White.copy(alpha = 0.35f)
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 40.dp) // a row's height, not spacing
            .background(if (lit) Tone.blue else Color.Transparent, ItemShape)
            .focusRequester(focus)
            .clickable(source, indication = null, enabled = enabled, role = Role.Button, onClick = onClick)
            .semantics(mergeDescendants = true) { if (check == true) contentDescription = "$title, selected" }
            .padding(horizontal = MenuRowPad),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (check != null || icon != null) {
            Box(Modifier.size(MenuSlot), contentAlignment = Alignment.Center) {
                when {
                    icon != null -> icon(ink)
                    check == true -> CheckGlyph(ink)
                }
            }
            Spacer(Modifier.width(Space.Bond))
        }
        Text(title, style = Type.body, color = ink, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

/**
 * Measures each option in turn and shows the first that fits the space along one axis (the
 * Mac's ViewThatFits); the last one shows whatever happens.
 */
@Composable
private fun FirstThatFits(vertical: Boolean, options: List<@Composable () -> Unit>, modifier: Modifier = Modifier) {
    SubcomposeLayout(modifier) { c ->
        val loose = c.copy(minWidth = 0, minHeight = 0)
        val probe = if (vertical) loose.copy(maxHeight = Constraints.Infinity) else loose.copy(maxWidth = Constraints.Infinity)
        // Options are tried in a probe composition with no focus or anchors of their own, so an option
        // that doesn't fit never holds a focus requester the shown one needs.
        var pick = options.lastIndex
        for (i in 0 until options.lastIndex) {
            val p = subcompose("probe" to i) {
                CompositionLocalProvider(LocalProbe provides true) { options[i]() }
            }.firstOrNull()?.measure(probe) ?: continue
            if (if (vertical) p.height <= c.maxHeight else p.width <= c.maxWidth) {
                pick = i
                break
            }
        }
        val chosen: Placeable? = subcompose("shown" to pick, options[pick]).firstOrNull()?.measure(loose)
        val w = (chosen?.width ?: 0).coerceIn(c.minWidth, c.maxWidth)
        val h = (chosen?.height ?: 0).coerceIn(c.minHeight, c.maxHeight)
        layout(w, h) { chosen?.place(0, 0) }
    }
}

/** True inside [FirstThatFits]'s measuring pass: controls skip focus and anchors there. */
private val LocalProbe = staticCompositionLocalOf { false }

/** What a notice over the game is about; each has the Mac's symbol, drawn. */
enum class NoticeKind { Network, Vpn, Problem, PadIn, PadOut, Smoothness }

/** A short notice over the game. [id] tells two notices with the same words apart, so the clock restarts. */
data class StreamNotice(val kind: NoticeKind, val text: String, val id: Long = System.nanoTime())

/**
 * The Mac's toast: one line on a glass capsule, at the bottom, or at the top while the quick
 * menu's controls own the bottom edge. Gone after 5 s; a newer one replaces it and restarts the clock.
 */
@Composable
fun StreamNoticeHost(notice: StreamNotice?, atTop: Boolean, onGone: (StreamNotice) -> Unit) {
    var shown by remember { mutableStateOf(notice) }
    if (notice != null) shown = notice
    LaunchedEffect(notice?.id) {
        val n = notice ?: return@LaunchedEffect
        delay(5_000)
        onGone(n)
    }
    Box(
        Modifier.fillMaxSize().windowInsetsPadding(Layout.safe).padding(horizontal = Space.Inset),
        contentAlignment = if (atTop) Alignment.TopCenter else Alignment.BottomCenter,
    ) {
        AnimatedVisibility(
            notice != null,
            enter = fadeIn(tween(250)) + slideInVertically(tween(350, easing = Strong)) { if (atTop) -it else it },
            exit = fadeOut(tween(200)) + slideOutVertically(tween(250)) { if (atTop) -it else it },
        ) {
            val n = shown ?: return@AnimatedVisibility
            Row(
                Modifier
                    .padding(top = if (atTop) Space.Related else Space.None, bottom = if (atTop) Space.None else Space.Group)
                    .height(40.dp) // the capsule's height, not spacing
                    .panelGlass(CircleShape)
                    .semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite }
                    .padding(horizontal = Space.Inset),
                horizontalArrangement = Arrangement.spacedBy(Space.Bond),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(Modifier.size(20.dp), contentAlignment = Alignment.Center) {
                    when (n.kind) {
                        NoticeKind.Network -> WifiGlyph(1, Color.White)
                        NoticeKind.Vpn -> GlobeGlyph(Color.White)
                        NoticeKind.Problem -> WarningGlyph(Color.White, Modifier.size(18.dp))
                        NoticeKind.PadIn -> PadGlyph(Color.White, filled = true)
                        NoticeKind.PadOut -> PadGlyph(Color.White, filled = false)
                        NoticeKind.Smoothness -> GaugeGlyph(Color.White)
                    }
                }
                Text(
                    n.text, style = Type.body.copy(fontWeight = FontWeight.SemiBold), color = Color.White,
                    maxLines = 1, overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

/**
 * Over the game while the stream restarts with a new Picture or HDR setting: the console pauses
 * the picture for a few seconds, and the game keeps running.
 */
@Composable
fun SwitchingPicture(to: String) {
    Box(
        Modifier
            .fillMaxSize()
            .background(Color.Black.copy(alpha = 0.55f))
            // Takes every touch, so nothing reaches the on-screen controls under it.
            .pointerInput(Unit) { awaitPointerEventScope { while (true) awaitPointerEvent() } }
            .semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite },
        contentAlignment = Alignment.Center,
    ) {
        Column(Modifier.padding(Layout.sheet), horizontalAlignment = Alignment.CenterHorizontally) {
            Spinner(size = 28.dp, color = Color.White)
            Text(
                "Switching to $to…", style = Type.status.copy(fontWeight = FontWeight.SemiBold), color = Color.White,
                textAlign = TextAlign.Center, modifier = Modifier.padding(top = Space.Related),
            )
            Text(
                "Back in a few seconds. Your game keeps running.", style = Type.body, color = LabelInk,
                textAlign = TextAlign.Center, modifier = Modifier.padding(top = Space.Item),
            )
        }
    }
}

// Glyphs for the row and its menus, drawn on the same strokes as Theme's.

@Composable
private fun SpeakerGlyph(color: Color, muted: Boolean) {
    Canvas(Modifier.size(20.dp)) {
        val w = size.width
        val body = Path().apply {
            moveTo(w * 0.08f, w * 0.38f)
            lineTo(w * 0.26f, w * 0.38f)
            lineTo(w * 0.5f, w * 0.16f)
            lineTo(w * 0.5f, w * 0.84f)
            lineTo(w * 0.26f, w * 0.62f)
            lineTo(w * 0.08f, w * 0.62f)
            close()
        }
        drawPath(body, color)
        drawPath(body, color, style = Stroke(w * 0.06f, join = StrokeJoin.Round))
        val line = Stroke(w * 0.08f, cap = StrokeCap.Round)
        if (muted) {
            drawLine(color, Offset(w * 0.64f, w * 0.36f), Offset(w * 0.92f, w * 0.64f), w * 0.08f, StrokeCap.Round)
            drawLine(color, Offset(w * 0.92f, w * 0.36f), Offset(w * 0.64f, w * 0.64f), w * 0.08f, StrokeCap.Round)
        } else {
            for (r in listOf(0.16f, 0.3f)) {
                drawArc(
                    color, startAngle = -45f, sweepAngle = 90f, useCenter = false,
                    topLeft = Offset(w * 0.52f - w * r, w * 0.5f - w * r), size = Size(w * r * 2, w * r * 2), style = line,
                )
            }
        }
    }
}

/** A screen on a short stand with a four-point sparkle in it: the Mac's "sparkles.tv". */
@Composable
private fun PictureGlyph(color: Color) {
    Canvas(Modifier.size(20.dp)) {
        val w = size.width
        val line = w * 0.08f
        drawRoundRect(
            color, topLeft = Offset(w * 0.06f, w * 0.16f), size = Size(w * 0.88f, w * 0.58f),
            cornerRadius = androidx.compose.ui.geometry.CornerRadius(w * 0.1f), style = Stroke(line),
        )
        drawLine(color, Offset(w * 0.32f, w * 0.88f), Offset(w * 0.68f, w * 0.88f), line, StrokeCap.Round)
        val c = Offset(w * 0.5f, w * 0.45f)
        val r = w * 0.17f
        drawPath(Path().apply {
            moveTo(c.x, c.y - r)
            quadraticTo(c.x, c.y, c.x + r, c.y)
            quadraticTo(c.x, c.y, c.x, c.y + r)
            quadraticTo(c.x, c.y, c.x - r, c.y)
            quadraticTo(c.x, c.y, c.x, c.y - r)
            close()
        }, color)
    }
}

@Composable
private fun StopGlyph(color: Color) {
    Canvas(Modifier.size(20.dp)) {
        val s = size.width * 0.56f
        val o = (size.width - s) / 2
        drawRoundRect(color, topLeft = Offset(o, o), size = Size(s, s), cornerRadius = androidx.compose.ui.geometry.CornerRadius(s * 0.18f))
    }
}

@Composable
private fun CheckGlyph(color: Color) {
    Canvas(Modifier.size(16.dp)) {
        val w = size.width
        drawPath(Path().apply {
            moveTo(w * 0.16f, w * 0.54f)
            lineTo(w * 0.4f, w * 0.78f)
            lineTo(w * 0.86f, w * 0.24f)
        }, color, style = Stroke(w * 0.13f, cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

/** A dial a third of the way round: the Mac's "gauge.with.dots.needle.33percent". */
@Composable
private fun GaugeGlyph(color: Color) {
    Canvas(Modifier.size(20.dp)) {
        val w = size.width
        val c = Offset(w / 2, w * 0.58f)
        val r = w * 0.4f
        drawArc(
            color, startAngle = 160f, sweepAngle = 220f, useCenter = false,
            topLeft = Offset(c.x - r, c.y - r), size = Size(r * 2, r * 2), style = Stroke(w * 0.08f, cap = StrokeCap.Round),
        )
        drawLine(color, c, Offset(c.x - r * 0.55f, c.y - r * 0.45f), w * 0.09f, StrokeCap.Round)
        drawCircle(color, w * 0.07f, c)
    }
}
