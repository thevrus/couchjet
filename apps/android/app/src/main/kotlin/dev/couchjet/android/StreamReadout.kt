package dev.couchjet.android

import androidx.compose.ui.graphics.StrokeCap
import android.os.SystemClock
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.focus.focusProperties
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.Shape
import kotlinx.coroutines.delay
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** One hue in three strengths: the order says which stage is which, left to right. */
private val StageInk = listOf(Color.White, Color.White.copy(alpha = 0.6f), Color.White.copy(alpha = 0.32f))

/** Brighter than the app's secondary, which washes out over a bright scene. */
internal val LabelInk = Color.White.copy(alpha = 0.72f)

// Figures keep their columns as they change: every number in the panel is set in tabular digits.
private val Figure = Type.screen.copy(fontSize = 30.sp, lineHeight = 34.sp, fontWeight = FontWeight.SemiBold, letterSpacing = 0.sp, fontFeatureSettings = "tnum")
private val Plain = Type.callout.copy(fontFeatureSettings = "tnum")
private val UnitInk = Plain.copy(fontWeight = FontWeight.Medium)

/** The cards sit [Inset] inside the panel and round concentrically with it, as on the Mac. */
private val Inset = Space.Inset
private val PanelShape = RoundedCornerShape(Corner.panel)
private val CardShape = RoundedCornerShape(Corner.panel - Inset)

/**
 * The pane the figures sit on. The Mac's is glass with a little smoke in it. Nothing can blur the
 * live picture here, so it is the near-black the Mac falls back to when asked for less
 * transparency, let through a little, with the same lip of light along its top edge.
 */
private val PanelFill = Color(0xFF1C1C1C).copy(alpha = 0.86f)
private val PanelLip = Brush.verticalGradient(listOf(Color.White.copy(alpha = 0.26f), Color.White.copy(alpha = 0.04f)))

/**
 * What the engine measures, on the quick menu's pane at the top left: headed by the console's
 * name and the connection in plain words ([status]; [failed] marks a refusal to turn off), then
 * the three figures worth reading from the couch, the time each frame takes and the table. A dash
 * stands in until the first report lands. The table's clock ticks from [playingSince].
 */
@Composable
internal fun ReadoutPanel(
    title: String,
    status: String,
    failed: Boolean,
    stats: StreamStats,
    picture: String?,
    controller: String?,
    playingSince: Long?,
    sideBySide: Boolean,
) {
    var now by remember { mutableLongStateOf(SystemClock.elapsedRealtime()) }
    if (playingSince != null) {
        LaunchedEffect(playingSince) {
            while (true) {
                now = SystemClock.elapsedRealtime()
                delay(1000 - (now - playingSince) % 1000)
            }
        }
    }
    val clock = playingSince?.let { playingFor(now - it) }
    val readout = remember(stats, controller, picture, clock) { Readout(stats, controller = controller, picture = picture, playingFor = clock) }
    Column(
        Modifier
            .widthIn(max = if (sideBySide) 680.dp else 360.dp)
            .fillMaxWidth()
            .panelGlass(PanelShape)
            .clip(PanelShape)
            // Taps on the panel stay in the menu.
            .pointerInput(Unit) { detectTapGestures { } }
            .verticalScroll(rememberScrollState())
            .padding(Inset),
    ) {
        Column(Modifier.padding(horizontal = Inset).padding(top = Space.Bond)) {
            Text(
                title,
                style = Type.title2.copy(fontWeight = FontWeight.SemiBold),
                color = Color.White,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Row(Modifier.padding(top = Space.Bond), verticalAlignment = Alignment.CenterVertically) {
                if (failed) WarningGlyph(Tone.amber, Modifier.padding(end = Space.Bond))
                Text(status, style = Plain, color = LabelInk, maxLines = 2)
            }
        }
        // The three figures worth reading from the couch. Groups on the pane sit no further apart
        // than the pane's own padding, so they read as one pane.
        Row(
            Modifier.fillMaxWidth().padding(horizontal = Inset, vertical = Space.Inset),
            horizontalArrangement = Arrangement.spacedBy(Space.Item),
        ) {
            readout.headlines.forEach { h ->
                Column(
                    Modifier.weight(1f).semantics(mergeDescendants = true) { contentDescription = "${h.label} ${h.value} ${h.unit}" },
                ) {
                    Text(h.label, style = Plain, color = LabelInk, maxLines = 1)
                    Row(horizontalArrangement = Arrangement.spacedBy(Space.Bond)) {
                        // A wide figure (three digits and a point) steps down a size before it would clip.
                        BasicText(
                            h.value, style = Figure.copy(color = Color.White), maxLines = 1, softWrap = false,
                            autoSize = TextAutoSize.StepBased(minFontSize = 20.sp, maxFontSize = Figure.fontSize),
                            modifier = Modifier.weight(1f, fill = false).alignByBaseline(),
                        )
                        Text(h.unit, style = UnitInk, color = LabelInk, maxLines = 1, softWrap = false, modifier = Modifier.alignByBaseline())
                    }
                }
            }
        }
        // Cards may sit closer than their padding: their edges already part them.
        if (sideBySide) {
            Row(horizontalArrangement = Arrangement.spacedBy(Space.Item)) {
                Card(Modifier.weight(1f)) { Timing(readout) }
                Card(Modifier.weight(1f)) { Table(readout) }
            }
        } else {
            Card(Modifier.fillMaxWidth()) { Timing(readout) }
            Card(Modifier.fillMaxWidth().padding(top = Space.Item)) { Table(readout) }
        }
    }
}

/**
 * A pressed-in surface of the pane: light catches the card's top lip and fades down its sides, so
 * the edge reads as part of the glass rather than a drawn outline.
 */
@Composable
private fun Card(modifier: Modifier, content: @Composable () -> Unit) {
    Box(
        modifier
            .background(Tone.fill, CardShape)
            .border(
                0.75.dp,
                Brush.verticalGradient(
                    0f to Color.White.copy(alpha = 0.22f), 0.5f to Color.White.copy(alpha = 0.04f), 1f to Color.White.copy(alpha = 0.08f),
                ),
                CardShape,
            )
            .padding(Inset),
    ) { content() }
}

/**
 * The three measured stages of a frame, compared in one bar. No total: time spent waiting for the
 * decoder isn't measured, so their sum would read low exactly when things lag.
 */
@Composable
private fun Timing(readout: Readout) {
    Column(verticalArrangement = Arrangement.spacedBy(Space.Item)) {
        Text("Time spent on each frame", style = Plain, color = LabelInk)
        TimeBar(readout.shares)
        Row(horizontalArrangement = Arrangement.spacedBy(Space.Item)) {
            readout.stages.forEachIndexed { i, stage ->
                Column(Modifier.weight(1f).semantics(mergeDescendants = true) {}, verticalArrangement = Arrangement.spacedBy(Space.Bond)) {
                    Row(horizontalArrangement = Arrangement.spacedBy(Space.Bond), verticalAlignment = Alignment.CenterVertically) {
                        Box(Modifier.size(StageDot).background(StageInk[i], CircleShape))
                        Text(stage.name, style = Plain, color = LabelInk, maxLines = 1)
                    }
                    Text(stage.text, style = Plain, color = Color.White, maxLines = 1, modifier = Modifier.padding(start = StageDot + Space.Bond))
                }
            }
        }
    }
}

/** The coloured dot before a stage's name: a size, not a gap. The reading under it lines up with the name. */
private val StageDot = 7.dp

/** Name on the left, reading on the right. */
@Composable
private fun Table(readout: Readout) {
    Column(verticalArrangement = Arrangement.spacedBy(Space.Item)) {
        readout.rows.forEach { (name, value) ->
            Row(
                Modifier.fillMaxWidth().semantics(mergeDescendants = true) {},
                horizontalArrangement = Arrangement.spacedBy(Space.Item),
            ) {
                Text(name, style = Plain, color = LabelInk, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                Text(value, style = Plain, color = Color.White, maxLines = 1)
            }
        }
    }
}

/** The three stages compared in one bar; empty track until measured. */
@Composable
private fun TimeBar(shares: List<Float>) {
    Row(
        Modifier
            .fillMaxWidth()
            .height(6.dp)
            // One capsule, clipped: the segments inside are square-ended, as on the Mac.
            .clip(CircleShape)
            .background(Tone.glass),
        // A hairline cut between the segments, not a gap.
        horizontalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        shares.forEachIndexed { i, share ->
            Box(Modifier.weight(share.coerceAtLeast(0.001f)).height(6.dp).background(StageInk[i]))
        }
    }
}

/**
 * Every control over the live picture is this capsule: a symbol in its own slot, then the word.
 * [lit] is the one that goes back to the game, white with black ink. The rest are the pane's own
 * smoke with a lip of light, since there is no glass to be had over video. 48 dp tall, for a finger.
 */
@Composable
internal fun StreamPill(
    title: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    lit: Boolean = false,
    label: String = title,
    /** The symbol alone, for a narrow screen: [label] names it for TalkBack. */
    iconOnly: Boolean = false,
    /** Holds the width of a title that flips (Sound On, Sound Off), so the row doesn't shift. */
    widest: String? = null,
    /** False while a menu above the row is open, so the D-pad stays in the menu. */
    canFocus: Boolean = true,
    glyph: (@Composable (Color) -> Unit)? = null,
) {
    val source = remember { MutableInteractionSource() }
    val ink = if (lit) Color.Black else Color.White
    Row(
        modifier
            .squish(source)
            .focusRing(source)
            .defaultMinSize(minHeight = 48.dp) // the touch target, not spacing
            .then(if (lit) Modifier.background(Color.White, CircleShape) else Modifier.panelGlass(CircleShape))
            .clip(CircleShape)
            .focusProperties { this.canFocus = canFocus }
            .clickable(source, indication = null, role = Role.Button, onClickLabel = label, onClick = onClick)
            .then(if (iconOnly || label != title) Modifier.semantics { contentDescription = label } else Modifier)
            .padding(horizontal = if (iconOnly) Space.Related else Space.Inset),
        horizontalArrangement = Arrangement.spacedBy(Space.Bond),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        glyph?.let { Box(Modifier.size(20.dp), contentAlignment = Alignment.Center) { it(ink) } }
        if (!iconOnly) {
            Box {
                if (widest != null) Text(widest, style = Type.headline, color = Color.Transparent, maxLines = 1)
                Text(title, style = Type.headline, color = ink, maxLines = 1)
            }
        }
    }
}

/** The pane's look, for the panel, the pills and the menus over the game: [fill] with the lip of light. */
internal fun Modifier.panelGlass(shape: Shape, fill: Color = PanelFill): Modifier =
    background(fill, shape).border(1.dp, PanelLip, shape)

/** A filled warning triangle with the mark knocked out, for a status that went wrong. */
@Composable
internal fun WarningGlyph(color: Color, modifier: Modifier = Modifier) {
    Canvas(modifier.size(14.dp)) {
        val w = size.width
        val tri = Path().apply {
            moveTo(w * 0.5f, w * 0.06f)
            lineTo(w * 0.97f, w * 0.9f)
            lineTo(w * 0.03f, w * 0.9f)
            close()
        }
        drawPath(tri, color)
        drawLine(Color.Black, Offset(w * 0.5f, w * 0.38f), Offset(w * 0.5f, w * 0.62f), w * 0.11f, StrokeCap.Round)
        drawCircle(Color.Black, w * 0.06f, Offset(w * 0.5f, w * 0.76f))
    }
}

/** A cross on the stroke of the app's other line glyphs, as the Mac's mark for Stop Playing. */
@Composable
internal fun CloseGlyph(color: Color = Color.White) {
    Canvas(Modifier.size(14.dp)) {
        val w = size.width
        val line = w * 0.15f
        drawLine(color, Offset(w * 0.16f, w * 0.16f), Offset(w * 0.84f, w * 0.84f), line, StrokeCap.Round)
        drawLine(color, Offset(w * 0.84f, w * 0.16f), Offset(w * 0.16f, w * 0.84f), line, StrokeCap.Round)
    }
}
