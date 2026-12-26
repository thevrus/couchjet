package dev.couchjet.android

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp

/**
 * Settings › Buttons, in place of the list inside the drawer: each controller button with what
 * it sends in a game, chosen from a menu on its row as on Apple. Each change is saved at once and
 * applies the next time a game starts. Couchjet's own screens keep the usual buttons, so a remap
 * can never lock anyone out of here.
 */
@Composable
fun ButtonsContent(onBack: () -> Unit) {
    val context = LocalContext.current
    val settings = remember { AppSettings.of(context) }
    var map by remember { mutableStateOf(settings.buttonMap) }
    fun commit(next: ButtonMap) {
        map = next
        settings.buttonMap = next
    }
    SettingsPage("Buttons", onBack) { first ->
        Text(
            "Choose what each button does in games. Couchjet’s menus keep the usual buttons. Changes apply the next time you play.",
            style = Type.subheadline,
            color = Tone.secondary,
            modifier = Modifier.padding(start = GroupInset + RowPad, end = GroupInset + RowPad, top = Space.Bond),
        )
        FormSection {
            ToggleRow(
                "Nintendo layout", map.isNintendoSwapped, Modifier.focusRequester(first),
                note = "Swaps A with B and X with Y, for controllers with A on the right.",
            ) { commit(map.nintendoSwapped(it)) }
        }
        FormSection {
            PadButton.entries.forEachIndexed { i, button ->
                val target = map[button]
                PickerRow(
                    button.title, PSButton.entries, target, { it.title },
                    Modifier,
                    // Only a changed button says what it was.
                    note = buttonNote(button, target),
                ) { commit(map.with(button, it)) }
            }
        }
        FormSection {
            FormRow(
                "Reset to Default",
                // Stays pressable when there is nothing to reset: disabling it under a controller's
                // ring would drop the focus off the page.
                Modifier.clickable(role = Role.Button) { if (!map.isStandard) commit(ButtonMap.Standard) },
                dim = map.isStandard,
            )
        }
    }
}

/** Under a button whose target was changed: what it does with no change. The Mac's words. */
internal fun buttonNote(button: PadButton, target: PSButton): String? {
    val standard = PSButton.standard(button)
    return when {
        target == standard -> null
        standard == PSButton.Off -> "Does nothing by default."
        else -> "Normally ${standard.title}."
    }
}
