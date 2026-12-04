package dev.couchjet.android

import android.os.SystemClock
import android.provider.Settings
import android.view.HapticFeedbackConstants
import android.view.View
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.AnimationSpec
import androidx.compose.animation.core.VectorConverter
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.absoluteOffset
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathOperation
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.PointerInputChange
import androidx.compose.ui.input.pointer.PointerInputScope
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextMeasurer
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.max
import androidx.compose.ui.unit.min
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import kotlin.math.cos
import kotlin.math.roundToInt
import kotlin.math.sin
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

// Smoked glass, the way Apple draws controls over a picture: a dark tint, a lip of light along the
// top edge, white symbols. Under a finger the plate fills with light and the symbol goes dark, which
// shows around the thumb. No colour, so the controls never argue with the game's picture.
private val Plate = Color.Black.copy(alpha = 0.34f)
private val Ink = Color.White.copy(alpha = 0.94f)
private val PlateDown = Color.White.copy(alpha = 0.85f)
private val InkDown = Color.Black.copy(alpha = 0.85f)
/** The edge: bright where light catches the top, nearly gone at the bottom. Without bounds it
 *  spans whatever it is drawn into; bounded, it spans one circle drawn from y = 0. */
private fun lip(endY: Float = Float.POSITIVE_INFINITY) = Brush.verticalGradient(
    0f to Color.White.copy(alpha = 0.42f), 1f to Color.White.copy(alpha = 0.06f), endY = endY,
)
private val Lip = lip()
/** The resting stick ring: a dark line under the light one, so it shows over a bright sky too. */
private val Line = Color.White.copy(alpha = 0.4f)
private val LineShade = Color.Black.copy(alpha = 0.22f)

/** Which symbols the buttons wear. Stored in the app's preferences under [GLYPHS_KEY]. */
enum class Glyphs { PlayStation, Xbox }

internal const val PREFS = "couchjet"
internal const val GLYPHS_KEY = "touch.glyphs"

/** How strongly the layer is drawn while in use, and after [IDLE_AFTER_MS] without a touch. */
private const val AWAKE_ALPHA = 1f
private const val IDLE_ALPHA = 0.55f
private const val IDLE_AFTER_MS = 4000L

/** L3/R3: a tap of at most [TAP_MS], then a second touch within [SECOND_TOUCH_MS] of the first. */
private const val TAP_MS = 200L
private const val SECOND_TOUCH_MS = 250L

/**
 * The touch controls over the picture.
 *
 * Every control follows the one finger that pressed it and tells [pad] what that finger holds, so
 * sticks and buttons work together. A finger that lifts or is taken by the system, hidden
 * controls, a paused app and a window that lost focus all end in [PadState.release],
 * [PadState.releaseTouches] or [PadState.reset]: nothing stays pressed.
 */
@Composable
fun TouchControls(pad: PadState, visible: Boolean, onVisibleChange: (Boolean) -> Unit, onEnd: () -> Unit, onStats: () -> Unit) {
    val context = LocalContext.current
    // "Remove animations" in the system settings sets this scale to 0.
    val still = remember {
        Settings.Global.getFloat(context.contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f
    }

    val prefs = remember { context.getSharedPreferences(PREFS, android.content.Context.MODE_PRIVATE) }
    var glyphs by remember {
        mutableStateOf(if (prefs.getString(GLYPHS_KEY, null) == Glyphs.Xbox.name) Glyphs.Xbox else Glyphs.PlayStation)
    }
    LaunchedEffect(visible) { if (!visible) pad.releaseTouches() }
    val focused = LocalWindowInfo.current.isWindowFocused
    LaunchedEffect(focused) { if (!focused) pad.reset() }
    LifecycleEventEffect(Lifecycle.Event.ON_PAUSE) { pad.reset() }
    DisposableEffect(pad) { onDispose { pad.reset() } }

    val shown = animateFloatAsState(if (visible) 1f else 0f, if (still) snap() else tween(150, easing = Strong), label = "shown")
    // Composition only needs to know when the layer comes and goes, not every frame of the fade.
    val shownUp by remember { derivedStateOf { shown.value > 0.01f } }
    // Left is left: a controller does not mirror for right-to-left languages.
    CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Ltr) {
        Box(Modifier.fillMaxSize()) {
            if (!visible) {
                // One tap brings the controls back. It presses nothing.
                Box(Modifier.fillMaxSize().pointerInput(Unit) { detectTapGestures { onVisibleChange(true) } })
            }
            if (visible || shownUp) {
                Pad(
                    pad, live = visible && focused, still = still, shown = shown, glyphs = glyphs,
                    onGlyphs = {
                        glyphs = it
                        prefs.edit().putString(GLYPHS_KEY, it.name).apply()
                    },
                    onHide = { onVisibleChange(false) },
                    onEnd = onEnd,
                    onStats = onStats,
                )
            }
        }
    }
}

/** What every control needs to know. [k] scales the layout to the screen; [u] is one scaled dp in px. */
private class Feel(val pad: PadState, val view: View, val live: Boolean, val still: Boolean, val k: Float, val u: Float) {
    fun tick(kind: Int) {
        view.performHapticFeedback(kind)
    }

    fun <T> motion(spec: AnimationSpec<T>): AnimationSpec<T> = if (still) snap() else spec
}

private val PressSpring = spring<Float>(dampingRatio = 1f, stiffness = 1800f)
private val ReleaseSpring = spring<Float>(dampingRatio = 1f, stiffness = 700f)

@Composable
private fun Pad(
    pad: PadState,
    live: Boolean,
    still: Boolean,
    shown: State<Float>,
    glyphs: Glyphs,
    onGlyphs: (Glyphs) -> Unit,
    onHide: () -> Unit,
    onEnd: () -> Unit,
    onStats: () -> Unit,
) {
    val xbox = glyphs == Glyphs.Xbox
    val view = LocalView.current
    val density = LocalDensity.current
    val cutout = WindowInsets.displayCutout
    var trayOpen by rememberSaveable { mutableStateOf(false) }

    // The layer dims when nobody has touched it for a while, and wakes on the next touch. It
    // takes input either way.
    var idle by remember { mutableStateOf(false) }
    val touches = remember { TouchClock() }
    LaunchedEffect(Unit) {
        while (true) {
            delay(500)
            idle = touches.down == 0 && SystemClock.uptimeMillis() - touches.last > IDLE_AFTER_MS
        }
    }
    val wake = animateFloatAsState(
        if (idle) IDLE_ALPHA else AWAKE_ALPHA,
        if (still) snap() else tween(if (idle) 1200 else 150),
        label = "wake",
    )

    BoxWithConstraints(
        Modifier
            .fillMaxSize()
            .graphicsLayer {
                alpha = shown.value * wake.value
                // No offscreen buffer the size of the screen: each line is simply drawn fainter.
                compositingStrategy = CompositingStrategy.ModulateAlpha
            }
            .pointerInput(Unit) {
                awaitPointerEventScope {
                    while (true) {
                        val event = awaitPointerEvent(PointerEventPass.Initial)
                        touches.last = SystemClock.uptimeMillis()
                        touches.down = event.changes.count { it.pressed }
                        if (idle) idle = false
                    }
                }
            },
    ) {
        val w = maxWidth
        val h = maxHeight
        val k = (h / 400.dp).coerceIn(0.85f, 1.1f)
        val feel = remember(pad, view, live, still, k, density) {
            Feel(pad, view, live, still, k, with(density) { 1.dp.toPx() } * k)
        }
        // Distances from the side edges start after the camera cutout.
        val insetLeft = with(density) { cutout.getLeft(this, LayoutDirection.Ltr).toDp() }
        val insetRight = with(density) { cutout.getRight(this, LayoutDirection.Ltr).toDp() }
        fun fromLeft(d: Dp) = insetLeft + d * k
        fun fromRight(d: Dp) = w - insetRight - d * k

        val clusterY = h * 0.44f
        val stickY = h - 88.dp * k
        // The small buttons stand on the edge of the clear centre third.
        val innerLeft = max(w / 3 - 30.dp * k, fromLeft(236.dp))
        val innerRight = min(w * 2 / 3 + 30.dp * k, fromRight(236.dp))
        val topY = 38.dp * k
        val bottomY = h - 34.dp * k

        // Sticks first: every other control lies on top of their zones.
        val zoneW = w * 0.42f
        val zoneTop = h * 0.22f
        Stick(
            feel, right = false,
            modifier = Modifier.absoluteOffset(0.dp, zoneTop).size(zoneW, h - zoneTop),
            homeX = fromLeft(184.dp), homeY = stickY - zoneTop,
        )
        Stick(
            feel, right = true,
            modifier = Modifier.absoluteOffset(w - zoneW, zoneTop).size(zoneW, h - zoneTop),
            homeX = fromRight(184.dp) - (w - zoneW), homeY = stickY - zoneTop,
        )

        val shoulderW = 84.dp * k
        val shoulderH = 46.dp * k
        fun pick(ps: String, xb: String) = if (xbox) xb else ps
        PadButton(feel, Modifier.centred(fromLeft(66.dp), topY, shoulderW, shoulderH), Mark.Text, pick("L2", "LT"), l2 = 255)
        PadButton(feel, Modifier.centred(fromLeft(160.dp), topY + 12.dp * k, shoulderW, shoulderH), Mark.Text, pick("L1", "LB"), Btn.L1)
        PadButton(feel, Modifier.centred(fromRight(66.dp), topY, shoulderW, shoulderH), Mark.Text, pick("R2", "RT"), r2 = 255)
        PadButton(feel, Modifier.centred(fromRight(160.dp), topY + 12.dp * k, shoulderW, shoulderH), Mark.Text, pick("R1", "RB"), Btn.R1)

        DPad(feel, Modifier.centred(fromLeft(104.dp), clusterY, 132.dp * k))

        val face = 54.dp * k
        val reach = 48.dp * k
        val faceX = fromRight(104.dp)
        for (f in FaceButtons) {
            PadButton(
                feel, Modifier.centred(faceX + reach * f.dx, clusterY + reach * f.dy, face),
                if (xbox) Mark.Text else f.mark, pick(f.name, f.xbox), f.bit,
            )
        }

        val small = 36.dp * k
        PadButton(feel, Modifier.centred(innerLeft, topY, small), if (xbox) Mark.View else Mark.Create, pick("Create", "View"), Btn.CREATE)
        PadButton(feel, Modifier.centred(innerRight, topY, small), Mark.Options, pick("Options", "Menu"), Btn.OPTIONS)
        PadButton(feel, Modifier.centred(innerRight, bottomY, small), Mark.Touchpad, "Touchpad", Btn.TOUCHPAD)

        // The tray grows up out of the More button and goes back into it.
        val tray = animateFloatAsState(
            if (trayOpen) 1f else 0f,
            feel.motion(spring(dampingRatio = 1f, stiffness = 600f)),
            label = "tray",
        )
        val trayUp by remember { derivedStateOf { tray.value > 0.01f } }
        if (trayOpen || trayUp) {
            val step = with(density) { (52.dp * k).toPx() }
            val trayFeel = remember(feel, trayOpen) { Feel(pad, view, live && trayOpen, still, k, feel.u) }
            fun Modifier.trayItem(slot: Int) = this
                .centred(innerLeft, bottomY, small)
                .absoluteOffset { IntOffset(0, -(step * slot * tray.value).roundToInt()) }
                .graphicsLayer { alpha = tray.value }
            // Back to the console list; the same word as the stream bar's End on iPad and Mac.
            PadButton(trayFeel, Modifier.trayItem(5), Mark.Text, "End stream", text = "End", onTap = onEnd)
            PadButton(trayFeel, Modifier.trayItem(4), Mark.Stats, "Stream stats", onTap = { trayOpen = false; onStats() })
            PadButton(trayFeel, Modifier.trayItem(3), Mark.Hide, "Hide the controls", onTap = onHide)
            // Shows the other style's face symbol: tap it to switch.
            PadButton(
                trayFeel, Modifier.trayItem(2), if (xbox) Mark.Cross else Mark.Text,
                if (xbox) "Show PlayStation symbols" else "Show Xbox symbols",
                text = if (xbox) null else "A",
                onTap = { onGlyphs(if (xbox) Glyphs.PlayStation else Glyphs.Xbox) },
            )
            PadButton(trayFeel, Modifier.trayItem(1), if (xbox) Mark.Xbox else Mark.Text, if (xbox) "Xbox button" else "PS", Btn.PS)
        }
        PadButton(feel, Modifier.centred(innerLeft, bottomY, small), Mark.More, "More buttons", onTap = { trayOpen = !trayOpen })
    }
}

/** A face button: where it sits from the cluster's centre, in reaches, and what it wears. */
private class Face(val dx: Float, val dy: Float, val mark: Mark, val name: String, val xbox: String, val bit: UInt)

// Xbox letters sit where the PlayStation shapes do: A is Cross, B Circle, X Square, Y Triangle.
private val FaceButtons = listOf(
    Face(0f, -1f, Mark.Triangle, "Triangle", "Y", Btn.TRIANGLE),
    Face(1f, 0f, Mark.Circle, "Circle", "B", Btn.CIRCLE),
    Face(0f, 1f, Mark.Cross, "Cross", "A", Btn.CROSS),
    Face(-1f, 0f, Mark.Square, "Square", "X", Btn.SQUARE),
)

private class TouchClock {
    var last = SystemClock.uptimeMillis()
    var down = 0
}

/** The hit area reaches this far beyond the drawn shape. */
private val HitMargin = 4.dp

/** Puts a control of the drawn size [w] x [h] with its centre at ([x], [y]). */
private fun Modifier.centred(x: Dp, y: Dp, w: Dp, h: Dp = w) =
    absoluteOffset(x - w / 2 - HitMargin, y - h / 2 - HitMargin).size(w + HitMargin * 2, h + HitMargin * 2)

/**
 * Follows one finger from its touch-down until it lifts or is taken away. [end] always runs, also
 * when the system cancels the touch or the control leaves the screen; it gets true for a real lift.
 */
private suspend fun PointerInputScope.eachHold(
    begin: (PointerInputChange) -> Unit,
    move: (PointerInputChange) -> Unit = {},
    end: (lifted: Boolean) -> Unit,
) = awaitEachGesture {
    val down = awaitFirstDown(requireUnconsumed = false)
    down.consume()
    var lifted = false
    try {
        begin(down)
        while (true) {
            val change = awaitPointerEvent().changes.firstOrNull { it.id == down.id } ?: break
            if (!change.pressed) {
                lifted = !change.isConsumed // a system cancel arrives consumed: not a tap
                break
            }
            change.consume()
            move(change)
        }
    } finally {
        end(lifted)
    }
}

/**
 * A button that is down for as long as a finger is on it. It holds [bits], [l2] and [r2] on the
 * pad; [onTap] runs when the finger lifts.
 */
@Composable
private fun PadButton(
    feel: Feel,
    modifier: Modifier,
    mark: Mark,
    label: String,
    bits: UInt = 0u,
    l2: Int = 0,
    r2: Int = 0,
    text: String? = null,
    onTap: (() -> Unit)? = null,
) {
    var pressed by remember { mutableStateOf(false) }
    val press = animateFloatAsState(
        if (pressed) 1f else 0f,
        feel.motion(if (pressed) PressSpring else ReleaseSpring),
        label = "press",
    )
    val tap by rememberUpdatedState(onTap)
    val measurer = rememberTextMeasurer()
    val pad = feel.pad

    val input = if (!feel.live) Modifier else Modifier.pointerInput(feel, pad.epoch, bits, l2, r2) {
        var pointer = 0L
        eachHold(
            begin = {
                pointer = it.id.value
                pressed = true
                feel.tick(HapticFeedbackConstants.VIRTUAL_KEY)
                if (bits != 0u || l2 != 0 || r2 != 0) pad.hold(pointer, bits, l2, r2)
            },
            end = { lifted ->
                pressed = false
                pad.release(pointer)
                if (lifted) {
                    feel.tick(HapticFeedbackConstants.VIRTUAL_KEY_RELEASE)
                    tap?.invoke()
                }
            },
        )
    }

    Canvas(modifier.semantics { contentDescription = label }.then(input)) {
        val p = press.value
        val margin = HitMargin.toPx()
        val shape = Size(size.width - margin * 2, size.height - margin * 2)
        // Round when it is as wide as it is tall, a capsule when it isn't.
        val corner = shape.minDimension / 2
        scale(if (feel.still) 1f else 1f - 0.07f * p) {
            val radius = CornerRadius(corner)
            drawRoundRect(lerp(Plate, PlateDown, p), Offset(margin, margin), shape, radius)
            drawRoundRect(Lip, Offset(margin, margin), shape, radius, alpha = 1f - p, style = Stroke(feel.u))
            // Face buttons are big: their letters are too.
            val big = shape.minDimension > 48f * feel.u && shape.width == shape.height
            mark(mark, center, feel.u, lerp(Ink, InkDown, p), measurer, text ?: label, if (big) 22f else 15f)
        }
    }
}

/** One rocker for the four directions. The finger can slide from one to the next; a diagonal presses two. */
@Composable
private fun DPad(feel: Feel, modifier: Modifier) {
    var mask by remember { mutableStateOf(0u) }
    val pad = feel.pad
    val up = animateFloatAsState(if (mask and Btn.UP != 0u) 1f else 0f, feel.motion(PressSpring), label = "up")
    val right = animateFloatAsState(if (mask and Btn.RIGHT != 0u) 1f else 0f, feel.motion(PressSpring), label = "right")
    val down = animateFloatAsState(if (mask and Btn.DOWN != 0u) 1f else 0f, feel.motion(PressSpring), label = "down")
    val left = animateFloatAsState(if (mask and Btn.LEFT != 0u) 1f else 0f, feel.motion(PressSpring), label = "left")

    val input = if (!feel.live) Modifier else Modifier.pointerInput(feel, pad.epoch) {
        var pointer = 0L
        fun aim(change: PointerInputChange) {
            val next = dpadButtons(change.position.x - size.width / 2f, change.position.y - size.height / 2f, size.width * 0.11f)
            if (next == mask) return
            // A tick for every direction that goes down, as a real rocker clicks.
            if (next and mask.inv() != 0u) feel.tick(if (mask == 0u) HapticFeedbackConstants.VIRTUAL_KEY else HapticFeedbackConstants.CLOCK_TICK)
            mask = next
            pad.hold(pointer, next)
        }
        eachHold(
            begin = {
                pointer = it.id.value
                aim(it)
            },
            move = ::aim,
            end = { lifted ->
                if (lifted && mask != 0u) feel.tick(HapticFeedbackConstants.VIRTUAL_KEY_RELEASE)
                mask = 0u
                pad.release(pointer)
            },
        )
    }

    Box(
        modifier
            .semantics { contentDescription = "Directional buttons" }
            .then(input)
            .drawWithCache {
                val u = feel.u
                val margin = HitMargin.toPx()
                val span = size.width - margin * 2
                val arm = span * (46f / 132f)
                val near = (size.width - arm) / 2
                val corner = CornerRadius(9f * u)
                val plus = Path().apply {
                    val upright = Path().apply { addRoundRect(RoundRect(near, margin, near + arm, margin + span, corner)) }
                    val level = Path().apply { addRoundRect(RoundRect(margin, near, margin + span, near + arm, corner)) }
                    op(upright, level, PathOperation.Union)
                }
                onDrawBehind {
                    drawPath(plus, Plate)
                    val amounts = floatArrayOf(right.value, down.value, left.value, up.value)
                    clipPath(plus) {
                        // Each arm from the hub outward, quarter turn by quarter turn.
                        for (i in 0..3) {
                            if (amounts[i] <= 0f) continue
                            val (dx, dy) = Quarter[i]
                            val c = center + Offset(dx, dy) * ((arm + span) / 4f)
                            val half = Size(if (dx != 0f) (span - arm) / 2 else arm, if (dy != 0f) (span - arm) / 2 else arm)
                            drawRect(PlateDown.copy(alpha = PlateDown.alpha * amounts[i]), c - Offset(half.width / 2, half.height / 2), half)
                        }
                    }
                    drawPath(plus, Lip, style = Stroke(u))
                    for (i in 0..3) {
                        val (dx, dy) = Quarter[i]
                        val tip = center + Offset(dx, dy) * (span / 2 - 15f * u)
                        val back = Offset(-dx, -dy) * (5.5f * u)
                        val side = Offset(-dy, dx) * (6.5f * u)
                        val chevron = Path().apply {
                            moveTo(tip.x + back.x + side.x, tip.y + back.y + side.y)
                            lineTo(tip.x, tip.y)
                            lineTo(tip.x + back.x - side.x, tip.y + back.y - side.y)
                        }
                        drawPath(chevron, lerp(Ink, InkDown, amounts[i]), style = Stroke(2f * u, cap = StrokeCap.Round, join = StrokeJoin.Round))
                    }
                }
            },
    )
}

/** Right, down, left, up as unit steps on screen. */
private val Quarter = arrayOf(1f to 0f, 0f to 1f, -1f to 0f, 0f to -1f)

/** What a stick remembers between touches, to tell a second touch (L3/R3) from a first. */
private class TapMemory {
    var downAt = 0L
    var at = Offset.Zero
    var wasTap = false
}

/**
 * A stick that starts under the thumb. [modifier] is its whole touch zone; ([homeX], [homeY]) is
 * where the faint ring rests, in the zone.
 *
 * While the thumb is down the knob is the thumb, one to one. Past full travel the knob stays on
 * the rim and the base follows behind, so turning back answers at once. Letting go centres the
 * pad's stick at once; only the drawing springs home.
 */
@Composable
private fun Stick(feel: Feel, right: Boolean, modifier: Modifier, homeX: Dp, homeY: Dp) {
    val density = LocalDensity.current
    val home = with(density) { Offset(homeX.toPx(), homeY.toPx()) }
    val pad = feel.pad
    val scope = rememberCoroutineScope()

    var held by remember { mutableStateOf(false) }
    var click by remember { mutableStateOf(false) }
    var base by remember { mutableStateOf(home) }
    var knob by remember { mutableStateOf(Offset.Zero) }
    val restBase = remember(home) { Animatable(home, Offset.VectorConverter) }
    val restKnob = remember { Animatable(Offset.Zero, Offset.VectorConverter) }
    val presence = animateFloatAsState(if (held) 1f else 0f, feel.motion(if (held) PressSpring else ReleaseSpring), label = "stick")
    val clicked = animateFloatAsState(if (click) 1f else 0f, feel.motion(PressSpring), label = "click")
    val taps = remember { TapMemory() }
    val baseLip = remember(feel.u) { lip(92f * feel.u) }
    val knobLip = remember(feel.u) { lip(50f * feel.u) }
    val name = if (right) "Right stick" else "Left stick"

    val input = if (!feel.live) Modifier else Modifier.pointerInput(feel, pad.epoch, right) {
        val travel = 40f * feel.u
        val keepIn = 52f * feel.u
        var pointer = 0L
        var origin = Offset.Zero
        var onRim = false
        var furthest = 0f
        var lastAt = 0L

        // The base stays whole on the screen: at its outer side and at the bottom.
        fun onScreen(o: Offset) = Offset(
            if (right) o.x.coerceAtMost(size.width - keepIn) else o.x.coerceAtLeast(keepIn),
            o.y.coerceAtMost(size.height - keepIn),
        )

        fun follow(change: PointerInputChange) {
            lastAt = change.uptimeMillis
            var d = change.position - origin
            val length = d.getDistance()
            if (length > travel) {
                origin = onScreen(origin + d * (1f - travel / length))
                d = change.position - origin
                val now = d.getDistance()
                if (now > travel) d *= travel / now
            }
            furthest = maxOf(furthest, length)
            val rim = length >= travel
            if (rim && !onRim) feel.tick(HapticFeedbackConstants.TEXT_HANDLE_MOVE)
            onRim = rim && length > travel * 0.9f
            base = origin
            knob = d
            val value = stickValue(d.x, d.y, travel)
            val button = if (!click) 0u else if (right) Btn.R3 else Btn.L3
            if (right) pad.hold(pointer, button, right = value) else pad.hold(pointer, button, left = value)
        }

        eachHold(
            begin = {
                pointer = it.id.value
                val second = taps.wasTap &&
                    it.uptimeMillis - taps.downAt <= SECOND_TOUCH_MS &&
                    (it.position - taps.at).getDistance() <= 48f * feel.u
                taps.downAt = it.uptimeMillis
                taps.at = it.position
                taps.wasTap = false
                origin = onScreen(it.position)
                onRim = false
                furthest = 0f
                click = second
                held = true
                if (second) feel.tick(HapticFeedbackConstants.CONTEXT_CLICK)
                follow(it)
            },
            move = ::follow,
            end = { lifted ->
                taps.wasTap = lifted && !click && lastAt - taps.downAt <= TAP_MS && furthest < travel / 2
                if (lifted && click) feel.tick(HapticFeedbackConstants.VIRTUAL_KEY_RELEASE)
                pad.release(pointer)
                held = false
                click = false
                val fromBase = base
                val fromKnob = knob
                scope.launch {
                    restBase.snapTo(fromBase)
                    restBase.animateTo(home, feel.motion(spring(dampingRatio = 0.8f, stiffness = 500f)))
                }
                scope.launch {
                    restKnob.snapTo(fromKnob)
                    restKnob.animateTo(Offset.Zero, feel.motion(spring(dampingRatio = 0.8f, stiffness = 500f)))
                }
            },
        )
    }

    Canvas(
        modifier
            .semantics { contentDescription = name }
            // A thumb that starts at the very edge must not be read as the system's Back swipe.
            // The system honours 200 dp per edge at most.
            .systemGestureExclusion { area ->
                val wide = with(density) { 48.dp.toPx() }
                val tall = minOf(with(density) { 200.dp.toPx() }, area.size.height.toFloat())
                val x = if (right) area.size.width - wide else 0f
                Rect(x, area.size.height - tall, x + wide, area.size.height.toFloat())
            }
            .then(input),
    ) {
        val u = feel.u
        val at = if (held) base else restBase.value
        val thumb = at + if (held) knob else restKnob.value
        val p = presence.value
        val c = clicked.value
        // At rest a faint ring where the thumb usually lands. Under the thumb, smoked glass and a lit knob.
        drawCircle(Plate.copy(alpha = Plate.alpha * p), 46f * u, at)
        drawCircle(LineShade, 46f * u - 1.5f * u, at, alpha = 1f - p, style = Stroke(3f * u))
        drawCircle(Line, 46f * u - 0.75f * u, at, alpha = 1f - p, style = Stroke(1.5f * u))
        val baseR = 46f * u
        if (p > 0f) translate(at.x - baseR, at.y - baseR) {
            drawCircle(baseLip, baseR, Offset(baseR, baseR), alpha = p, style = Stroke(u))
        }
        val knobRadius = 25f * u * (if (feel.still) 1f else 1f - 0.08f * c)
        drawCircle(Color.White.copy(alpha = 0.18f + 0.32f * p + 0.4f * c * p), knobRadius, thumb)
        if (p * (1f - c) > 0f) translate(thumb.x - knobRadius, thumb.y - knobRadius) {
            drawCircle(knobLip, knobRadius, Offset(knobRadius, knobRadius), alpha = p * (1f - c), style = Stroke(u))
        }
    }
}

/** The symbols, drawn by hand. [Text] draws the control's label instead. */
private enum class Mark { Triangle, Circle, Cross, Square, Options, Create, View, Xbox, Touchpad, More, Hide, Stats, Text }

/** Draws [mark] centred on [c]. [u] is one scaled dp in px. */
private fun DrawScope.mark(mark: Mark, c: Offset, u: Float, color: Color, measurer: TextMeasurer, label: String, textSize: Float = 15f) {
    val pen = Stroke(2.2f * u, cap = StrokeCap.Round, join = StrokeJoin.Round)
    fun line(ax: Float, ay: Float, bx: Float, by: Float) =
        drawLine(color, c + Offset(ax, ay) * u, c + Offset(bx, by) * u, pen.width, StrokeCap.Round)
    when (mark) {
        Mark.Triangle -> {
            // Equilateral, with its centre of mass on the button's centre.
            val r = 11.5f
            val path = Path().apply {
                for (i in 0..2) {
                    val a = Math.toRadians(-90.0 + 120.0 * i)
                    val p = c + Offset(cos(a).toFloat(), sin(a).toFloat()) * (r * u)
                    if (i == 0) moveTo(p.x, p.y) else lineTo(p.x, p.y)
                }
                close()
            }
            drawPath(path, color, style = pen)
        }
        Mark.Circle -> drawCircle(color, 9.5f * u, c, style = pen)
        Mark.Cross -> {
            line(-8f, -8f, 8f, 8f)
            line(-8f, 8f, 8f, -8f)
        }
        Mark.Square -> drawRoundRect(color, c - Offset(8.25f, 8.25f) * u, Size(16.5f * u, 16.5f * u), CornerRadius(1.5f * u), pen)
        Mark.Options -> for (y in -1..1) line(-6.5f, y * 5f, 6.5f, y * 5f)
        Mark.Create -> {
            // Three rays from one point below the centre.
            for (turn in -1..1) {
                val a = Math.toRadians(-90.0 + 42.0 * turn)
                val dx = cos(a).toFloat()
                val dy = sin(a).toFloat()
                line(dx * 4.5f, 6f + dy * 4.5f, dx * 11f, 6f + dy * 11f)
            }
        }
        Mark.View -> {
            // Two overlapping windows, the Xbox View button.
            drawRoundRect(color, c + Offset(-8f, -6.5f) * u, Size(12f * u, 9.5f * u), CornerRadius(2f * u), pen)
            drawRoundRect(color, c + Offset(-4f, -2.5f) * u, Size(12f * u, 9.5f * u), CornerRadius(2f * u), pen)
        }
        Mark.Xbox -> {
            drawCircle(color, 10f * u, c, style = pen)
            line(-5f, -5f, 5f, 5f)
            line(-5f, 5f, 5f, -5f)
        }
        Mark.Touchpad -> drawRoundRect(color, c - Offset(9.5f, 6f) * u, Size(19f * u, 12f * u), CornerRadius(3.5f * u), pen)
        Mark.More -> for (x in -1..1) drawCircle(color, 1.7f * u, c + Offset(x * 6.5f * u, 0f))
        Mark.Hide -> {
            val eye = Path().apply {
                moveTo(c.x - 10f * u, c.y)
                quadraticTo(c.x, c.y - 10f * u, c.x + 10f * u, c.y)
                quadraticTo(c.x, c.y + 10f * u, c.x - 10f * u, c.y)
                close()
            }
            drawPath(eye, color, style = pen)
            drawCircle(color, 2f * u, c)
            line(-7.5f, 8f, 7.5f, -8f)
        }
        Mark.Stats -> {
            // Three bars of different heights.
            for ((i, top) in listOf(2f, -7f, -2f).withIndex()) line(-7f + i * 7f, 8f, -7f + i * 7f, top)
        }
        Mark.Text -> {
            val size = textSize * u
            val layout = measurer.measure(
                label,
                TextStyle(
                    fontSize = size.toSp(),
                    fontWeight = FontWeight.SemiBold,
                    letterSpacing = 0.02.em,
                    platformStyle = PlatformTextStyle(includeFontPadding = false),
                ),
                maxLines = 1,
            )
            // Capitals and figures only: centre on the capital height, not on the line box.
            val capHeight = size * 0.711f
            drawText(layout, color, Offset(c.x - layout.size.width / 2f, c.y - (layout.firstBaseline - capHeight / 2f)))
        }
    }
}
