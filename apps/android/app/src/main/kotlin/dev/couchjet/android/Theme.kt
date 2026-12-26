package dev.couchjet.android

import android.animation.ValueAnimator
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.EaseOut
import androidx.compose.animation.core.FiniteAnimationSpec
import androidx.compose.animation.core.tween
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.spring
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.InteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.SheetValue
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.ui.draw.clip
import androidx.compose.ui.window.Dialog
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.focus.focusProperties
import androidx.compose.ui.semantics.disabled
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.platform.LocalContext
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.drawOutline
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** The same near-black and PlayStation blue as the Mac and iPad app. */
object Tone {
    val ink = Color(0xFF030509)
    val blue = Color(0xFF0070D1)
    val primary = Color(0xFFF2F4F7)
    /** Apple's secondary label on dark: readable over the backdrop's dark lower half. */
    val secondary = Color(0xFFEBEBF5).copy(alpha = 0.62f)
    /** The console's amber standby light, for "asleep" and low battery. */
    val amber = Color(0xFFE88A2E)
    val danger = Color(0xFFFF6961)
    /** Sheets and menus: a step off the ink, not the stock Material grey. */
    val raised = Color(0xFF14161B)
    /** A quiet surface on whatever it sits on: a group of rows, a text field. No outline of its own. */
    val fill = Color.White.copy(alpha = 0.07f)
    /** The line between two rows of a group, and a rule in a menu. */
    val line = Color.White.copy(alpha = 0.09f)
    /** Glass's own pale fill: a glass button, a small capsule on a row, an empty track. */
    val glass = Color.White.copy(alpha = 0.13f)
    /** The quiet edge a text field gains while it has focus. */
    val edge = Color.White.copy(alpha = 0.28f)
    /** Words that aren't there yet or can't be used: a placeholder, a disabled label. */
    val faint = Color(0xFFEBEBF5).copy(alpha = 0.3f)
}

/** The app's four corner radii. Capsules and circles are [CircleShape]. */
object Corner {
    /** A panel that floats: a dialog, the stream's pane, the reconnecting card. */
    val panel = 28.dp
    /** A group of rows in a form. */
    val group = 22.dp
    val menu = 16.dp
    /** A text field, and the ring round a line of quiet text. */
    val field = 12.dp
}

/**
 * Type roles, matching Apple's: `heroTitle()` and `screenTitle()`, then the system text styles the
 * views name (`.title2`, `.title3`, `.headline`, `.body`, `.callout`, `.subheadline`, `.footnote`,
 * `.caption`) at the sizes they have under a finger on iPad. Sizes are sp, so they follow the
 * system's font size as Dynamic Type does.
 */
object Type {
    val hero = TextStyle(fontSize = 44.sp, fontWeight = FontWeight.Bold, letterSpacing = (-0.8).sp, lineHeight = 50.sp)
    val screen = TextStyle(fontSize = 32.sp, fontWeight = FontWeight.Bold, letterSpacing = (-0.4).sp, lineHeight = 38.sp)
    /** A sheet's or a page's own title: `.title2.weight(.bold)`. */
    val title2 = TextStyle(fontSize = 22.sp, fontWeight = FontWeight.Bold, letterSpacing = (-0.2).sp, lineHeight = 28.sp)
    /** `.title3.weight(.semibold)`: a line that stands where a button would, and a row's icon weight. */
    val title3 = TextStyle(fontSize = 20.sp, fontWeight = FontWeight.SemiBold, lineHeight = 25.sp)
    /** The line under the console's name: `.title3.weight(.medium)`. */
    val status = TextStyle(fontSize = 20.sp, fontWeight = FontWeight.Medium, lineHeight = 25.sp)
    val headline = TextStyle(fontSize = 17.sp, fontWeight = FontWeight.SemiBold, lineHeight = 22.sp)
    val body = TextStyle(fontSize = 17.sp, lineHeight = 22.sp)
    /** Hints and notes: a step under body. */
    val callout = TextStyle(fontSize = 16.sp, lineHeight = 21.sp)
    val subheadline = TextStyle(fontSize = 15.sp, lineHeight = 20.sp)
    val footnote = TextStyle(fontSize = 13.sp, lineHeight = 18.sp)
    val caption = TextStyle(fontSize = 12.sp, lineHeight = 16.sp)
    /** The label in a large capsule: `.title3.weight(.semibold)`. */
    val button = TextStyle(fontSize = 20.sp, fontWeight = FontWeight.SemiBold)
    /**
     * A code typed from another screen (the pairing code, a passcode, an address): data, so the
     * one place a fixed-width face belongs.
     */
    val code = TextStyle(fontFamily = FontFamily.Monospace, fontWeight = FontWeight.SemiBold, fontSize = 34.sp, lineHeight = 41.sp, letterSpacing = 4.sp)
}

/**
 * The app's motion, as `Motion` on Apple: springs for things that settle, fades for things that
 * toggle or leave. `.smooth(duration:)` is a spring with no overshoot, so these are critically
 * damped at the stiffness that gives the same time to rest.
 */
object Motion {
    /** Decelerates to rest with no overshoot, the way the system's own panels arrive (0.45 s). */
    fun <T> settle(): FiniteAnimationSpec<T> = spring(dampingRatio = 1f, stiffness = 195f)
    /** The same settle, quicker, for content swapped in place (0.25 s). */
    fun <T> swap(): FiniteAnimationSpec<T> = spring(dampingRatio = 1f, stiffness = 632f)
    /** A brief fade for an overlay that opens and closes on demand. */
    fun <T> toggle(): FiniteAnimationSpec<T> = tween(150, easing = EaseOut)
    /** Short, so a page on its way out never sits as a ghost behind the one arriving. */
    fun <T> leave(): FiniteAnimationSpec<T> = tween(120, easing = EaseOut)
    /** How far new content rises as it arrives (`AnyTransition.rise`): a motion distance, not spacing. */
    val rise = 14.dp

    /**
     * Apple's `rise`: new content comes up [px] (from [risePx]) as it comes into focus, and the old
     * content just fades.
     */
    fun riseIn(px: Int): ContentTransform =
        (fadeIn(swap(), initialAlpha = 0.2f) + slideInVertically(swap()) { px }) togetherWith fadeOut(leave())
}

/**
 * [Motion.rise] in pixels, or none with animations off (Developer options, Accessibility, Battery
 * Saver), which keeps the fade only as Reduce Motion does on Apple.
 */
@Composable
fun risePx(): Int = if (ValueAnimator.areAnimatorsEnabled()) with(LocalDensity.current) { Motion.rise.roundToPx() } else 0

object Layout {
    /** A sheet's or a dialog's own margin, the same on every screen: roomy card padding. */
    val sheet = Space.Group

    /**
     * The margin every screen keeps from its edges: [Space.Block] wherever there is room for it (a
     * tablet, a phone on its side), and [Space.Group] on a phone held upright, where more would
     * leave the hero's buttons no room. A TV keeps the narrow one too: its overscan margin is added on top.
     */
    val gutter: Dp
        @Composable @ReadOnlyComposable get() =
            if (LocalConfiguration.current.screenWidthDp >= 600 && !LocalContext.current.isTv) Space.Block else Compact

    /**
     * Where content may go: the system's safe area, and on a TV the overscan margin too. Android's
     * TV layout guide keeps content 48 dp from the sides and 27 dp from the top and bottom; the
     * gutter supplies the rest of the 48. Backdrops still fill the screen.
     */
    val safe: WindowInsets
        @Composable get() {
            val system = WindowInsets.safeDrawing
            val tv = LocalContext.current.isTv
            return remember(system, tv) { if (tv) system.union(TvOverscan) else system }
        }

    private val Compact = Space.Group

    // Android's TV layout guide (48 a side, 27 top and bottom): platform geometry, not tokens.

    private val TvOverscan = (48.dp - Compact).let { side -> WindowInsets(left = side, top = 27.dp, right = side, bottom = 27.dp) }
}

/** The app's one curve for things arriving and leaving: fast at first, so the change shows at once. */
val Strong = CubicBezierEasing(0.23f, 1f, 0.32f, 1f)

private val Colors: ColorScheme = darkColorScheme(
    primary = Color.White,
    onPrimary = Color.Black,
    background = Tone.ink,
    surface = Tone.raised,
    surfaceContainer = Tone.raised,
    surfaceContainerHigh = Tone.raised,
    surfaceContainerHighest = Color(0xFF1C1F25),
    onBackground = Tone.primary,
    onSurface = Tone.primary,
    onSurfaceVariant = Tone.secondary,
    error = Tone.danger,
)

/**
 * Material's own components (menus, text fields, switches' rows) set in the app's roles, so a bare
 * Text is body and a menu item reads at the size Apple's menus do.
 */
private val Typeface = Typography(
    titleLarge = Type.title2,
    titleMedium = Type.headline,
    bodyLarge = Type.body,
    bodyMedium = Type.callout,
    bodySmall = Type.footnote,
    labelLarge = Type.body,
    labelMedium = Type.footnote,
    labelSmall = Type.caption,
)

/**
 * Where a sheet shows as a centred card rather than from the bottom: a TV, or a tablet (600 dp
 * or more on its short side). The Mac and iPad present a form as a card of its own size in the
 * middle; an iPhone slides it up from the bottom, and so does a phone here, in either orientation.
 */
@Composable
fun sheetIsCard(): Boolean {
    val context = LocalContext.current
    return context.isTv || LocalConfiguration.current.smallestScreenWidthDp >= 600
}

/**
 * The app's sheet: the raised tone, clear of a TV's overscan. On a phone it rises from the
 * bottom. On a TV or tablet it is a card in the middle, as on the Mac and iPad ([sheetIsCard]),
 * so nothing falls off the bottom of a short TV screen. Back, a tap outside or a swipe down
 * closes it unless [dismissible] is false (work under way that must not be left unseen).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun Sheet(
    onDismissRequest: () -> Unit,
    dismissible: Boolean = true,
    content: @Composable ColumnScope.() -> Unit,
) {
    val canDismiss by rememberUpdatedState(dismissible)
    val dismiss = { if (canDismiss) onDismissRequest() }
    if (sheetIsCard()) {
        Dialog(onDismissRequest = dismiss, properties = DialogProperties(usePlatformDefaultWidth = false)) {
            Card(dismiss, content)
        }
        return
    }
    // Opens all the way, and can't be swiped away while [dismissible] is false.
    val sheetState = rememberBottomSheetState(
        SheetValue.Hidden,
        setOf(SheetValue.Hidden, SheetValue.Expanded),
        confirmValueChange = { it != SheetValue.Hidden || canDismiss },
    )
    ModalBottomSheet(
        onDismissRequest = dismiss,
        sheetState = sheetState,
        containerColor = Tone.raised,
        dragHandle = { BottomSheetDefaults.DragHandle() },
        contentWindowInsets = { Layout.safe.only(WindowInsetsSides.Vertical) },
    ) {
        // A phone on its side with the keyboard up is short: the form scrolls to its buttons.
        Column(Modifier.verticalScroll(rememberScrollState()), content = content)
    }
}

/**
 * The Mac's form sheet: 440 wide, as tall as its content, in the middle of the screen. Taller
 * than the screen (a TV is 540 dp high), it scrolls, and a remote's focus scrolls with it.
 */
@Composable
private fun Card(onDismissRequest: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    Box(
        Modifier
            .fillMaxSize()
            // The margin round the card is the dialog's own: a tap there is a tap outside.
            .pointerInput(Unit) { detectTapGestures { onDismissRequest() } }
            .windowInsetsPadding(Layout.safe)
            .padding(Layout.sheet),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            Modifier
                // Taps on the card's own blank space stay on it.
                .pointerInput(Unit) { detectTapGestures { } }
                .widthIn(max = SHEET_WIDTH)
                .fillMaxWidth()
                .clip(SheetShape)
                .background(Tone.raised, SheetShape)
                .verticalScroll(rememberScrollState())
                .padding(top = Layout.sheet),
            content = content,
        )
    }
}

/** The Mac's form width. */
val SHEET_WIDTH = 440.dp

private val SheetShape = RoundedCornerShape(Corner.panel)

/**
 * [opaque] false for the layer over the game: colours and type only, with nothing drawn
 * behind the content, so the video under it shows.
 */
@Composable
fun CouchjetTheme(opaque: Boolean = true, content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = Colors, typography = Typeface) {
        // Surface sets the content colour: bare Text would otherwise be black on ink.
        Surface(color = if (opaque) Tone.ink else Color.Transparent, contentColor = Tone.primary, content = content)
    }
}

/** Presses give a little under the finger, like Apple's glass buttons. Nothing moves on its own. */
@Composable
internal fun Modifier.squish(source: MutableInteractionSource): Modifier {
    val pressed by source.collectIsPressedAsState()
    val scale by animateFloatAsState(
        if (pressed) 0.96f else 1f,
        // The press lands at once; the release keeps a little give.
        if (pressed) spring(dampingRatio = 1f, stiffness = 1500f) else spring(dampingRatio = 0.6f, stiffness = 600f),
        label = "squish",
    )
    return graphicsLayer { scaleX = scale; scaleY = scale }
}

/**
 * The controller's ring: a line a little outside the control the A button will press, as on
 * the Mac and iPad. Only while keys or a controller drive the app; a touch hides it.
 */
@Composable
fun Modifier.focusRing(source: InteractionSource, shape: Shape = CircleShape): Modifier {
    val focused by source.collectIsFocusedAsState()
    return ring(focused, shape)
}

/** The same ring for a control whose interaction source isn't at hand: it follows focus anywhere inside. */
@Composable
fun Modifier.focusRing(shape: Shape): Modifier {
    var focused by remember { mutableStateOf(false) }
    return onFocusChanged { focused = it.hasFocus }.ring(focused, shape)
}

@Composable
private fun Modifier.ring(focused: Boolean, shape: Shape): Modifier {
    val keys = LocalInputModeManager.current.inputMode == InputMode.Keyboard
    val shown by animateFloatAsState(
        if (focused && keys) 1f else 0f,
        // A key moves the ring hundreds of times a day: it appears at once, and only the old one fades.
        if (focused && keys) snap() else spring(stiffness = 1400f),
        label = "ring",
    )
    return drawWithContent {
        drawContent()
        if (shown > 0.01f) {
            val gap = Space.Bond.toPx()
            val outline = shape.createOutline(Size(size.width + 2 * gap, size.height + 2 * gap), layoutDirection, this)
            translate(-gap, -gap) { drawOutline(outline, Tone.primary.copy(alpha = shown), style = Stroke(2.5.dp.toPx())) }
        }
    }
}

/**
 * A button's press. One that can't be used now ([usable] false: disabled, or busy with work it
 * started) still holds the remote's focus if it had it, so a busy button doesn't throw focus off
 * the screen. It isn't a stop for the remote otherwise, and TalkBack reads it as disabled.
 */
@Composable
internal fun Modifier.press(source: MutableInteractionSource, usable: Boolean, onClick: () -> Unit): Modifier {
    val focused by source.collectIsFocusedAsState()
    val action by rememberUpdatedState(onClick)
    // Read here, not in the block, so a change of either recomposes and updates the node.
    val focusable = usable || focused
    return focusProperties { canFocus = focusable }
        .clickable(source, indication = null, role = Role.Button) { if (usable) action() }
        .semantics { if (!usable) disabled() }
}

/**
 * Apple's two control sizes in use: `.extraLarge` for the hero's Play, `.large` for the column of
 * actions on a message screen and in a sheet. Both clear Android's 48 dp touch target.
 */
enum class ControlSize(val height: Dp, val label: TextStyle) {
    Large(50.dp, Type.headline),
    ExtraLarge(56.dp, Type.button),
}

/** The one action that matters on a screen: a white capsule with black text, as on Apple. */
@Composable
fun PrimaryButton(
    title: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    icon: (@Composable () -> Unit)? = null,
    enabled: Boolean = true,
    size: ControlSize = ControlSize.ExtraLarge,
    /** Work it started is going on: a spinner takes the label's place and it can't be pressed. */
    busy: Boolean = false,
) {
    val source = remember { MutableInteractionSource() }
    val usable = enabled && !busy
    Box(
        modifier
            .squish(source)
            .focusRing(source)
            .height(size.height)
            .defaultMinSize(minWidth = 132.dp) // control size
            .background(if (usable) Color.White else Color.White.copy(alpha = 0.35f), CircleShape)
            .press(source, usable, onClick)
            .semantics { if (busy) stateDescription = "In progress" }
            // A large capsule is roomier than a small control's [Space.Inset].
            .padding(horizontal = Space.Group),
        contentAlignment = Alignment.Center,
    ) {
        // The label keeps its place under the spinner, so the capsule doesn't change width.
        Row(
            Modifier.graphicsLayer { alpha = if (busy) 0f else 1f },
            horizontalArrangement = Arrangement.spacedBy(Space.Bond),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            icon?.invoke()
            Text(title, style = size.label, color = Color.Black, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        if (busy) Spinner(color = Color.Black)
    }
}

/** Work is going on and there is no telling how long: the small ring beside a line, or alone. */
@Composable
fun Spinner(modifier: Modifier = Modifier, size: Dp = 16.dp, color: Color = Tone.secondary) {
    CircularProgressIndicator(modifier.size(size), color = color, strokeWidth = 2.dp)
}

/**
 * Glass over the backdrop: a pale fill and a lip of light along the top edge that fades
 * toward the bottom, so the edge is felt rather than drawn.
 */
fun Modifier.glass(shape: Shape = CircleShape): Modifier = this
    .background(Tone.glass, shape)
    .border(
        1.dp,
        Brush.verticalGradient(listOf(Color.White.copy(alpha = 0.34f), Color.White.copy(alpha = 0.04f))),
        shape,
    )

@Composable
fun GlassButton(
    title: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    /** [Tone.danger] names the one action that takes something away, as a destructive role does on Apple. */
    color: Color = Tone.primary,
) {
    val source = remember { MutableInteractionSource() }
    Box(
        modifier
            .squish(source)
            .focusRing(source)
            .height(50.dp)
            .glass()
            .press(source, enabled, onClick)
            .padding(horizontal = Space.Group),
        contentAlignment = Alignment.Center,
    ) {
        // Regular beside the primary's semibold, as Apple's glass buttons under a prominent one.
        Text(title, style = Type.body, color = if (enabled) color else Tone.faint, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
fun GlassCircle(onClick: () -> Unit, label: String, modifier: Modifier = Modifier, size: Dp = 56.dp, content: @Composable () -> Unit) {
    val source = remember { MutableInteractionSource() }
    Box(
        modifier
            .squish(source)
            .focusRing(source)
            .size(size)
            .glass()
            .clickable(source, indication = null, role = Role.Button, onClickLabel = label, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) { content() }
}

/**
 * Quiet text action, as Apple's borderless button in `.callout.weight(.medium)`: the secondary
 * choice beside a primary button, never a second button. [prominent] for the one of a pair that
 * goes ahead (Sign In beside Not Now): bright, where the other stays quiet.
 */
@Composable
fun QuietButton(title: String, onClick: () -> Unit, modifier: Modifier = Modifier, prominent: Boolean = false, enabled: Boolean = true) {
    val source = remember { MutableInteractionSource() }
    Text(
        title,
        style = Type.callout.copy(fontWeight = FontWeight.Medium),
        color = if (!enabled) Tone.faint else if (prominent) Tone.primary else Tone.secondary,
        modifier = modifier
            .squish(source)
            .focusRing(source, RoundedCornerShape(Corner.field))
            .press(source, enabled, onClick)
            .padding(horizontal = QuietPad, vertical = Space.Related),
    )
}

/** A [QuietButton]'s own padding: pull it back by this to line its first word up with the text. */
internal val QuietPad = Space.Related

// The form sheet's parts, as Apple's `FormSheet`: a title, instructions, one field, a status line
// and Cancel beside the one action. Adding a console, setting one up and its passcode all use them.

/**
 * A plain text field's surface: a quiet fill and no outline until it has focus, and then only a
 * quiet one, so what is typed is the only thing drawn.
 */
@Composable
fun Modifier.field(): Modifier {
    var focused by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(Corner.field)
    return focusRing(shape)
        .onFocusChanged { focused = it.isFocused }
        .background(Tone.fill, shape)
        .border(1.dp, if (focused) Tone.edge else Color.Transparent, shape)
}

/**
 * The line under a form's field: what went wrong ([error]) or what is going on. It keeps its
 * height when there is nothing to say, so the buttons under it don't jump.
 */
@Composable
fun FormStatus(message: String?, modifier: Modifier = Modifier, error: Boolean = true, top: Dp = Space.Item) {
    Text(
        message ?: " ", style = Type.callout, color = if (error) Tone.danger else Tone.secondary,
        modifier = modifier.padding(top = top).then(
            if (message == null) Modifier.clearAndSetSemantics {} else Modifier.semantics { liveRegion = LiveRegionMode.Polite },
        ),
    )
}

/** Cancel beside the form's one action, at the trailing edge. */
@Composable
fun FormActions(onCancel: () -> Unit, modifier: Modifier = Modifier, primary: @Composable () -> Unit) {
    Row(
        modifier.fillMaxWidth().padding(top = Space.Related),
        horizontalArrangement = Arrangement.spacedBy(Space.Item, Alignment.End),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        QuietButton("Cancel", onCancel)
        primary()
    }
}

// Glyphs, drawn here: the Material icon packs aren't in the app, and these few are all it needs.

/** A filled play triangle with softened corners, optically centred (nudged right of its box). */
@Composable
fun PlayGlyph(color: Color = Color.Black, size: Dp = 16.dp) {
    Canvas(Modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val path = Path().apply {
            moveTo(w * 0.18f, h * 0.08f)
            lineTo(w * 0.94f, h * 0.5f)
            lineTo(w * 0.18f, h * 0.92f)
            close()
        }
        drawPath(path, color)
        drawPath(path, color, style = Stroke(width = w * 0.12f, join = StrokeJoin.Round))
    }
}

@Composable
fun ArrowGlyph(color: Color = Color.Black, size: Dp = 16.dp) {
    Canvas(Modifier.size(size)) {
        val w = this.size.width
        val stroke = Stroke(width = w * 0.15f, cap = StrokeCap.Round, join = StrokeJoin.Round)
        drawLine(color, Offset(w * 0.12f, w * 0.5f), Offset(w * 0.86f, w * 0.5f), w * 0.15f, StrokeCap.Round)
        drawPath(Path().apply {
            moveTo(w * 0.54f, w * 0.18f)
            lineTo(w * 0.86f, w * 0.5f)
            lineTo(w * 0.54f, w * 0.82f)
        }, color, style = stroke)
    }
}

@Composable
fun MoreGlyph(color: Color = Tone.primary) {
    Canvas(Modifier.size(22.dp)) {
        val r = size.width * 0.095f
        val y = size.height / 2
        for (x in listOf(0.2f, 0.5f, 0.8f)) drawCircle(color, r, Offset(size.width * x, y))
    }
}

/** A power mark: a ring open at the top with a short bar through the gap. */
@Composable
fun PowerGlyph(color: Color = Tone.primary) {
    Canvas(Modifier.size(22.dp)) {
        val w = size.width
        val line = w * 0.1f
        val r = w * 0.36f
        val c = Offset(w / 2, w * 0.54f)
        drawArc(
            color, startAngle = -60f, sweepAngle = 300f, useCenter = false,
            topLeft = Offset(c.x - r, c.y - r), size = Size(r * 2, r * 2),
            style = Stroke(line, cap = StrokeCap.Round),
        )
        drawLine(color, Offset(c.x, w * 0.08f), Offset(c.x, w * 0.5f), line, StrokeCap.Round)
    }
}

/** A gear: a ring with eight short teeth, drawn so it matches the other line glyphs. */
@Composable
fun GearGlyph(color: Color = Tone.primary) {
    Canvas(Modifier.size(22.dp)) {
        val c = Offset(size.width / 2, size.height / 2)
        val w = size.width
        drawCircle(color, w * 0.25f, c, style = Stroke(w * 0.1f))
        for (i in 0 until 8) {
            val a = i * Math.PI / 4
            val dir = Offset(kotlin.math.cos(a).toFloat(), kotlin.math.sin(a).toFloat())
            drawLine(color, c + dir * (w * 0.31f), c + dir * (w * 0.43f), strokeWidth = w * 0.13f, cap = StrokeCap.Round)
        }
    }
}

/** Wi-Fi fan with [bars] of three lit (0...3); the unlit arcs stay faint, as SF Symbols' variable value. */
@Composable
fun WifiGlyph(bars: Int, color: Color, offline: Boolean = false) {
    Canvas(Modifier.size(24.dp)) {
        val w = size.width
        val base = Offset(w / 2, w * 0.86f)
        val stroke = w * 0.1f
        for (i in 1..3) {
            val r = w * (0.17f + 0.2f * i)
            drawArc(
                color.copy(alpha = if (i <= bars) 1f else 0.28f),
                startAngle = 225f, sweepAngle = 90f, useCenter = false,
                topLeft = Offset(base.x - r, base.y - r), size = androidx.compose.ui.geometry.Size(r * 2, r * 2),
                style = Stroke(stroke, cap = StrokeCap.Round),
            )
        }
        drawCircle(color, w * 0.075f, base)
        if (offline) drawLine(color, Offset(w * 0.14f, w * 0.12f), Offset(w * 0.86f, w * 0.9f), stroke, StrokeCap.Round)
    }
}

/**
 * The internet, as Apple's "globe": a ring, the equator and one meridian drawn as an ellipse, on
 * the Wi-Fi fan's stroke so the connection row's two icons weigh the same.
 */
@Composable
fun GlobeGlyph(color: Color) {
    Canvas(Modifier.size(24.dp)) {
        val w = size.width
        val line = Stroke(w * 0.085f, cap = StrokeCap.Round)
        val r = w * 0.4f
        val c = Offset(w / 2, w / 2)
        drawCircle(color, r, c, style = line)
        drawOval(color, topLeft = Offset(c.x - r * 0.45f, c.y - r), size = Size(r * 0.9f, r * 2), style = line)
        drawLine(color, Offset(c.x - r, c.y), Offset(c.x + r, c.y), line.width, StrokeCap.Round)
    }
}

/** A controller seen from above: body, two grips, a d-pad cross and four face buttons. */
@Composable
fun PadGlyph(color: Color, filled: Boolean) {
    Canvas(Modifier.size(26.dp)) {
        val w = size.width
        val h = size.height
        val body = Path().apply {
            moveTo(w * 0.28f, h * 0.26f)
            lineTo(w * 0.72f, h * 0.26f)
            cubicTo(w * 0.9f, h * 0.26f, w * 0.98f, h * 0.5f, w * 0.99f, h * 0.7f)
            cubicTo(w * 1.0f, h * 0.84f, w * 0.88f, h * 0.88f, w * 0.8f, h * 0.78f)
            lineTo(w * 0.7f, h * 0.64f)
            lineTo(w * 0.3f, h * 0.64f)
            lineTo(w * 0.2f, h * 0.78f)
            cubicTo(w * 0.12f, h * 0.88f, w * 0.0f, h * 0.84f, w * 0.01f, h * 0.7f)
            cubicTo(w * 0.02f, h * 0.5f, w * 0.1f, h * 0.26f, w * 0.28f, h * 0.26f)
            close()
        }
        val line = w * 0.075f
        if (filled) drawPath(body, color) else drawPath(body, color, style = Stroke(line, join = StrokeJoin.Round))
        val mark = if (filled) Tone.ink else color
        val dx = w * 0.27f
        val dy = h * 0.45f
        val arm = w * 0.075f
        drawLine(mark, Offset(dx - arm, dy), Offset(dx + arm, dy), line, StrokeCap.Round)
        drawLine(mark, Offset(dx, dy - arm), Offset(dx, dy + arm), line, StrokeCap.Round)
        val bx = w * 0.73f
        val r = w * 0.032f
        for ((ox, oy) in listOf(0f to -1f, 1f to 0f, 0f to 1f, -1f to 0f)) {
            drawCircle(mark, r, Offset(bx + ox * arm, dy + oy * arm))
        }
    }
}
