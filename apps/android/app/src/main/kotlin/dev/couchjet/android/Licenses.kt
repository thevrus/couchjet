package dev.couchjet.android

import android.content.Context
import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import org.json.JSONArray

/** One license text and the packages it covers. */
private class LicenseEntry(val packages: String, val text: String)

/** The Android entries of `licenses.json`, which `tools/licenses/gen.py` writes. */
private fun loadLicenses(context: Context): List<LicenseEntry> = runCatching {
    val all = JSONArray(context.assets.open("licenses.json").bufferedReader().use { it.readText() })
    (0 until all.length()).map { all.getJSONObject(it) }
        .filter { e ->
            val platforms = e.getJSONArray("platforms")
            (0 until platforms.length()).any { platforms.getString(it) == "android" }
        }
        .map { e ->
            val names = e.getJSONArray("packages")
            LicenseEntry((0 until names.length()).joinToString(", ") { names.getString(it) }, e.getString("text"))
        }
}.getOrDefault(emptyList())

/**
 * The license texts of the code the app ships, in place of Settings inside the drawer.
 * Back returns to Settings; a row opens its text in place.
 */
@Composable
fun LicensesContent(onBack: () -> Unit) {
    val context = LocalContext.current
    val entries = remember { loadLicenses(context) }
    val open = remember { mutableStateListOf<Int>() }
    BackHandler(onBack = onBack)
    // A controller arrived here from the Licenses row; keep its ring inside the drawer.
    val back = remember { FocusRequester() }
    val inputMode = LocalInputModeManager.current
    LaunchedEffect(Unit) { if (inputMode.inputMode == InputMode.Keyboard) runCatching { back.requestFocus() } }

    LazyColumn(contentPadding = PaddingValues(bottom = Space.Group)) {
        item {
            SubpageHeader("Licenses", back, onBack)
            FormSection {
                FormRow(
                    "Couchjet is free software under the GNU AGPL 3.0. It is built with these open-source packages, each under its own license.",
                    dim = true, ring = false,
                )
            }
        }
        // One group, built a row at a time so a long list stays lazy: the first row rounds the
        // group's top, the last its bottom, and the last draws no line under itself.
        itemsIndexed(entries) { index, entry ->
            val isOpen = index in open
            // The disclosure mark turns down as the text opens, as a disclosure group's does.
            val turn by animateFloatAsState(if (isOpen) 90f else 0f, Motion.swap(), label = "disclosure")
            // Corner radii, not spacing: square where the row meets its neighbours.
            val top = if (index == 0) Corner.group else 0.dp
            val bottom = if (index == entries.lastIndex) Corner.group else 0.dp
            Box(
                Modifier
                    .padding(horizontal = GroupInset)
                    .padding(top = if (index == 0) Space.Group else Space.None)
                    .clip(RoundedCornerShape(topStart = top, topEnd = top, bottomStart = bottom, bottomEnd = bottom))
                    .background(Tone.fill),
            ) {
                FormRow(
                    entry.packages,
                    Modifier.clickable(role = Role.Button) { if (isOpen) open.remove(index) else open.add(index) },
                    titleMaxLines = if (isOpen) Int.MAX_VALUE else 3,
                    line = index != entries.lastIndex,
                    trailing = { Chevron(Tone.secondary, Modifier.size(14.dp).rotate(turn)) },
                    below = if (!isOpen) null else {
                        {
                            // A license is set as its file is: fixed width, at caption size.
                            Text(
                                entry.text,
                                style = Type.caption.copy(fontFamily = FontFamily.Monospace),
                                color = Tone.secondary,
                                modifier = Modifier.padding(top = Space.Item, bottom = Space.Bond),
                            )
                        }
                    },
                )
            }
        }
    }
}

/** A page inside the Settings drawer: a Back button ([back] focuses it) and the page's title. */
@Composable
internal fun SubpageHeader(title: String, back: FocusRequester, onBack: () -> Unit, backLabel: String = "Back to Settings") {
    // No padding below: the first group's own top gap is the heading's, which keeps it closer to
    // what it introduces than an extra gap would.
    Row(Modifier.padding(start = GroupInset, end = Space.Group, top = Space.Inset), verticalAlignment = Alignment.CenterVertically) {
        IconButton(
            onClick = onBack,
            modifier = Modifier.focusRequester(back).focusRing(CircleShape).semantics { contentDescription = backLabel },
        ) { ChevronBack(Tone.primary) }
        Text(
            title,
            style = Type.title2,
            modifier = Modifier.padding(start = Space.Bond).semantics { heading() },
        )
    }
}

/** A left chevron for the Back button. */
@Composable
private fun ChevronBack(color: Color) = Chevron(color, Modifier.size(18.dp).rotate(180f))

/** A chevron pointing right, on the stroke of the app's other line glyphs. */
@Composable
internal fun Chevron(color: Color, modifier: Modifier) {
    Canvas(modifier) {
        val w = size.width
        drawPath(Path().apply {
            moveTo(w * 0.36f, w * 0.14f)
            lineTo(w * 0.7f, w * 0.5f)
            lineTo(w * 0.36f, w * 0.86f)
        }, color, style = Stroke(width = w * 0.13f, cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}
