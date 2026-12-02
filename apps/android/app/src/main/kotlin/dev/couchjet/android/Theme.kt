package dev.couchjet.android

import androidx.compose.animation.core.CubicBezierEasing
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
import androidx.compose.foundation.layout.Spacer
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
import androidx.compose.material3.SheetState
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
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
}

/** Type roles, matching `heroTitle()` and `screenTitle()` on Apple. */
object Type {
    val hero = TextStyle(fontSize = 44.sp, fontWeight = FontWeight.Bold, letterSpacing = (-0.8).sp, lineHeight = 50.sp)
    val screen = TextStyle(fontSize = 32.sp, fontWeight = FontWeight.Bold, letterSpacing = (-0.4).sp, lineHeight = 38.sp)
    val status = TextStyle(fontSize = 20.sp, fontWeight = FontWeight.Medium, lineHeight = 25.sp)
    val headline = TextStyle(fontSize = 17.sp, fontWeight = FontWeight.SemiBold, lineHeight = 22.sp)
    val body = TextStyle(fontSize = 16.sp, lineHeight = 21.sp)
    val button = TextStyle(fontSize = 19.sp, fontWeight = FontWeight.SemiBold)
}

object Layout {
    val gutter = 28.dp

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

    private val TvOverscan = (48.dp - gutter).let { side -> WindowInsets(left = side, top = 27.dp, right = side, bottom = 27.dp) }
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
 * The app's bottom sheet: the raised tone, clear of a TV's overscan. A TV gets a plain gap for a
 * grab handle: nothing drags a sheet there, and the remote's focus would land on the handle first.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun Sheet(
    onDismissRequest: () -> Unit,
    // Opens all the way: half-open on a short TV screen hides the sheet's buttons.
    sheetState: SheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
    content: @Composable ColumnScope.() -> Unit,
) {
    val tv = LocalContext.current.isTv
    ModalBottomSheet(
        onDismissRequest = onDismissRequest,
        sheetState = sheetState,
        containerColor = Tone.raised,
        dragHandle = if (tv) { { Spacer(Modifier.height(24.dp)) } } else { { BottomSheetDefaults.DragHandle() } },
        contentWindowInsets = { Layout.safe.only(WindowInsetsSides.Vertical) },
        content = content,
    )
}

/**
 * [opaque] false for the layer over the game: colours and type only, with nothing drawn
 * behind the content, so the video under it shows.
 */
@Composable
fun CouchjetTheme(opaque: Boolean = true, content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = Colors) {
        // Surface sets the content colour: bare Text would otherwise be black on ink.
        Surface(color = if (opaque) Tone.ink else Color.Transparent, contentColor = Tone.primary, content = content)
    }
}

/** Presses give a little under the finger, like Apple's glass buttons; nothing moves on its own. */
@Composable
private fun Modifier.squish(source: MutableInteractionSource): Modifier {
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
            val gap = 4.dp.toPx()
            val outline = shape.createOutline(Size(size.width + 2 * gap, size.height + 2 * gap), layoutDirection, this)
            translate(-gap, -gap) { drawOutline(outline, Tone.primary.copy(alpha = shown), style = Stroke(2.5.dp.toPx())) }
        }
    }
}

/** The one action that matters on a screen: a white capsule with black text, as on Apple. */
@Composable
fun PrimaryButton(
    title: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    icon: (@Composable () -> Unit)? = null,
    enabled: Boolean = true,
) {
    val source = remember { MutableInteractionSource() }
    Row(
        modifier
            .squish(source)
            .focusRing(source)
            .height(56.dp)
            .defaultMinSize(minWidth = 132.dp)
            .background(if (enabled) Color.White else Color.White.copy(alpha = 0.35f), CircleShape)
            .clickable(source, indication = null, enabled = enabled, role = Role.Button, onClick = onClick)
            .padding(horizontal = 26.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        icon?.invoke()
        Text(title, style = Type.button, color = Color.Black, maxLines = 1)
    }
}

/**
 * Glass over the backdrop: a pale fill and a lip of light along the top edge that fades
 * toward the bottom, so the edge is felt rather than drawn.
 */
fun Modifier.glass(shape: androidx.compose.ui.graphics.Shape = CircleShape): Modifier = this
    .background(Color.White.copy(alpha = 0.13f), shape)
    .border(
        1.dp,
        Brush.verticalGradient(listOf(Color.White.copy(alpha = 0.34f), Color.White.copy(alpha = 0.04f))),
        shape,
    )

@Composable
fun GlassButton(title: String, onClick: () -> Unit, modifier: Modifier = Modifier, enabled: Boolean = true) {
    val source = remember { MutableInteractionSource() }
    Box(
        modifier
            .squish(source)
            .focusRing(source)
            .height(50.dp)
            .glass()
            .clickable(source, indication = null, enabled = enabled, role = Role.Button, onClick = onClick)
            .padding(horizontal = 24.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(title, style = Type.headline, color = if (enabled) Tone.primary else Tone.secondary)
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

/** Quiet text action: the secondary choice beside a primary button, never a second button. */
@Composable
fun QuietButton(title: String, onClick: () -> Unit, modifier: Modifier = Modifier) {
    val source = remember { MutableInteractionSource() }
    Text(
        title,
        style = Type.headline.copy(fontWeight = FontWeight.Medium),
        color = Tone.secondary,
        modifier = modifier
            .squish(source)
            .focusRing(source, RoundedCornerShape(12.dp))
            .clickable(source, indication = null, role = Role.Button, onClick = onClick)
            .padding(horizontal = 12.dp, vertical = 14.dp),
    )
}

// Glyphs, drawn here: the Material icon packs aren't in the app, and these four are all it needs.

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
