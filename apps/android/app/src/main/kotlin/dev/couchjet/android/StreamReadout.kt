package dev.couchjet.android

import androidx.compose.ui.graphics.StrokeCap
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
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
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
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalInputModeManager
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
private val LabelInk = Color.White.copy(alpha = 0.72f)

// Figures keep their columns as they change: every number in the panel is set in tabular digits.
private val Figure = Type.screen.copy(fontSize = 30.sp, lineHeight = 34.sp, fontWeight = FontWeight.SemiBold, letterSpacing = 0.sp, fontFeatureSettings = "tnum")
private val Plain = Type.callout.copy(fontFeatureSettings = "tnum")
private val UnitInk = Plain.copy(fontWeight = FontWeight.Medium)

/** The cards sit [Inset] inside the panel and round concentrically with it, as on the Mac. */
private val Inset = 14.dp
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
 * The mid-game overlay, as the Mac's quick menu: what the engine measures on a pane at the top
 * left, headed by the console's name, and one short row of controls under it, with the game left
 * bright and running behind them (the Mac's pane also has the picture and how long you've played,
 * left out here). A dash stands in until the first report lands. Resume takes focus, so a
 * controller's A or a remote's Select closes it; a tap on the game closes it too, and Back is
 * handled by the activity.
 */
@Composable
fun StreamReadout(
    title: String,
    stats: StreamStats,
    controller: String?,
    byKeys: Boolean,
    onClose: () -> Unit,
    onEnd: (() -> Unit)? = null,
    /** False while it fades out: a menu on its way out takes no touches, so the game gets the next one. */
    open: Boolean = true,
) {
    val readout = remember(stats, controller) { Readout(stats, controller = controller) }
    val focus = remember { FocusRequester() }
    val inputMode = LocalInputModeManager.current
    LaunchedEffect(Unit) {
        // Opened from a pad or remote: key mode, so Resume is focused and shows its ring even if the last input was a touch.
        if (byKeys) inputMode.requestInputMode(InputMode.Keyboard)
        focus.requestFocus()
    }

    BoxWithConstraints(
        Modifier
            .fillMaxSize()
            // No dimming: the picture is what the figures are about. Takes every touch, so
            // nothing reaches the game under it.
            .then(if (open) Modifier.pointerInput(Unit) { detectTapGestures { onClose() } } else Modifier)
            .windowInsetsPadding(Layout.safe),
    ) {
        // A phone on its side is short and wide: the two cards go side by side there, where the
        // Mac would shed them.
        val sideBySide = maxHeight < 560.dp && maxWidth >= 600.dp
        Column(Modifier.fillMaxSize().padding(if (maxHeight < 480.dp) 16.dp else Layout.gutter)) {
            Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.TopStart) {
                Panel(title, readout, sideBySide, open)
            }
            Row(
                Modifier.padding(top = 16.dp),
                horizontalArrangement = Arrangement.spacedBy(24.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                // White with black ink, like Play on the console's page.
                StreamPill("Resume", onClose, Modifier.focusRequester(focus), lit = true) { PlayGlyph(size = 14.dp) }
                onEnd?.let { StreamPill("Stop Playing", it) { CloseGlyph() } }
            }
        }
    }
}

@Composable
private fun Panel(title: String, readout: Readout, sideBySide: Boolean, open: Boolean) {
    Column(
        Modifier
            .widthIn(max = if (sideBySide) 680.dp else 360.dp)
            .fillMaxWidth()
            .background(PanelFill, PanelShape)
            .border(1.dp, PanelLip, PanelShape)
            .clip(PanelShape)
            // Taps on the panel stay in the menu.
            .then(if (open) Modifier.pointerInput(Unit) { detectTapGestures { } } else Modifier)
            .verticalScroll(rememberScrollState())
            .padding(Inset),
    ) {
        Text(
            title,
            style = Type.title2.copy(fontWeight = FontWeight.SemiBold),
            color = Color.White,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(horizontal = Inset).padding(top = 6.dp),
        )
        // The three figures worth reading from the couch.
        Row(
            Modifier.fillMaxWidth().padding(horizontal = Inset, vertical = 16.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            readout.headlines.forEach { h ->
                Column(
                    Modifier.weight(1f).semantics(mergeDescendants = true) { contentDescription = "${h.label} ${h.value} ${h.unit}" },
                ) {
                    Text(h.label, style = Plain, color = LabelInk, maxLines = 1)
                    Row(horizontalArrangement = Arrangement.spacedBy(3.dp)) {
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
        if (sideBySide) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Card(Modifier.weight(1f)) { Timing(readout) }
                Card(Modifier.weight(1f)) { Table(readout) }
            }
        } else {
            Card(Modifier.fillMaxWidth()) { Timing(readout) }
            Card(Modifier.fillMaxWidth().padding(top = 8.dp)) { Table(readout) }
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
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text("Time spent on each frame", style = Plain, color = LabelInk)
        TimeBar(readout.shares)
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            readout.stages.forEachIndexed { i, stage ->
                Column(Modifier.weight(1f).semantics(mergeDescendants = true) {}, verticalArrangement = Arrangement.spacedBy(1.dp)) {
                    Row(horizontalArrangement = Arrangement.spacedBy(5.dp), verticalAlignment = Alignment.CenterVertically) {
                        Box(Modifier.size(7.dp).background(StageInk[i], CircleShape))
                        Text(stage.name, style = Plain, color = LabelInk, maxLines = 1)
                    }
                    Text(stage.text, style = Plain, color = Color.White, maxLines = 1, modifier = Modifier.padding(start = 12.dp))
                }
            }
        }
    }
}

/** Name on the left, reading on the right. */
@Composable
private fun Table(readout: Readout) {
    Column(verticalArrangement = Arrangement.spacedBy(9.dp)) {
        readout.rows.forEach { (name, value) ->
            Row(
                Modifier.fillMaxWidth().semantics(mergeDescendants = true) {},
                horizontalArrangement = Arrangement.spacedBy(12.dp),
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
    glyph: (@Composable () -> Unit)? = null,
) {
    val source = remember { MutableInteractionSource() }
    Row(
        modifier
            .squish(source)
            .focusRing(source)
            .defaultMinSize(minHeight = 48.dp)
            .then(
                if (lit) Modifier.background(Color.White, CircleShape)
                else Modifier.background(PanelFill, CircleShape).border(1.dp, PanelLip, CircleShape),
            )
            .clip(CircleShape)
            .clickable(source, indication = null, role = Role.Button, onClickLabel = label, onClick = onClick)
            .then(if (label == title) Modifier else Modifier.semantics { contentDescription = label })
            .padding(horizontal = 18.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        glyph?.let { Box(Modifier.size(20.dp), contentAlignment = Alignment.Center) { it() } }
        Text(title, style = Type.headline, color = if (lit) Color.Black else Color.White, maxLines = 1)
    }
}

/** A cross on the stroke of the app's other line glyphs, as the Mac's mark for Stop Playing. */
@Composable
private fun CloseGlyph() {
    Canvas(Modifier.size(14.dp)) {
        val w = size.width
        val line = w * 0.15f
        drawLine(Color.White, Offset(w * 0.16f, w * 0.16f), Offset(w * 0.84f, w * 0.84f), line, StrokeCap.Round)
        drawLine(Color.White, Offset(w * 0.84f, w * 0.16f), Offset(w * 0.16f, w * 0.84f), line, StrokeCap.Round)
    }
}
