package dev.couchjet.android

import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp

/**
 * The update dialogs over Home: a new version to say yes to, the download after a yes, Android's
 * "install unknown apps" switch, and an update Android wants a tap for. With Automatically a
 * downloaded update waits silently for Home to leave the screen (Updates.onHomeStopped).
 */
@Composable
fun UpdatePrompt() {
    val context = LocalContext.current
    val state by Updates.state.collectAsState()
    // Hide closes only the dialog; the download carries on, and Settings shows how far it is.
    var hiddenFor by remember { mutableStateOf<Long?>(null) }
    val asked by Updates.asked.collectAsState()

    // After a yes, Android's own confirmation follows straight away.
    val confirm = state as? UpdateState.NeedsConfirm
    LaunchedEffect(confirm, asked) {
        if (confirm != null && asked && !confirm.shown) Updates.openConfirm(context, confirm)
    }

    val later = { Updates.decline(context) }
    when (val s = state) {
        is UpdateState.Available -> Ask(
            "Couchjet ${s.release.version} is out",
            "Update now? It downloads in a minute, then Couchjet restarts.",
            "Update", { Updates.accept(context) }, "Not Now", later,
        )
        is UpdateState.Downloading -> if (asked && hiddenFor != s.release.versionCode) {
            AlertDialog(
                onDismissRequest = { hiddenFor = s.release.versionCode },
                title = { Text("Downloading Couchjet ${s.release.version}", style = Type.title2) },
                text = {
                    Column(verticalArrangement = Arrangement.spacedBy(Space.Related)) {
                        // White on a faint track, as every other control here: no Material purple.
                        LinearProgressIndicator(
                            progress = { s.progress },
                            modifier = Modifier.fillMaxWidth(),
                            color = Tone.primary,
                            trackColor = Tone.glass,
                            strokeCap = StrokeCap.Round,
                            drawStopIndicator = {},
                        )
                        Text("Couchjet restarts when it’s done.", style = Type.body)
                    }
                },
                confirmButton = { QuietButton("Hide", { hiddenFor = s.release.versionCode }, prominent = true) },
                containerColor = Tone.raised,
                titleContentColor = Tone.primary,
                textContentColor = Tone.secondary,
            )
        }
        is UpdateState.NeedsPermission -> Ask(
            "Allow Couchjet to update itself",
            "Android asks first. Turn on “Allow from this source”, then come back to Couchjet.",
            "Open Settings", {
                runCatching {
                    context.startActivity(
                        Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${context.packageName}")),
                    )
                }
            }, "Not Now", later,
        )
        is UpdateState.NeedsConfirm -> if (!asked && !s.shown) Ask(
            "Couchjet ${s.release.version} is ready",
            "Install it now? Couchjet restarts.",
            "Install", { Updates.openConfirm(context, s) }, "Not Now", later,
        )
        is UpdateState.Failed -> if (s.tell) Ask(
            "Couchjet didn’t update", s.message, "OK", later, null, later,
        )
        else -> {}
    }
}

/**
 * A question over Home, set as the app's sheets are: a bold title, the words under it quiet, and
 * the two answers as text, the one that goes ahead bright (Apple's alert, where the Mac and iPad
 * ask the same thing).
 */
@Composable
private fun Ask(title: String, body: String, yes: String, onYes: () -> Unit, no: String?, onNo: () -> Unit) {
    AlertDialog(
        onDismissRequest = onNo,
        title = { Text(title, style = Type.title2) },
        text = { Text(body, style = Type.body) },
        confirmButton = { QuietButton(yes, onYes, prominent = true) },
        dismissButton = no?.let { { QuietButton(it, onNo) } },
        containerColor = Tone.raised,
        titleContentColor = Tone.primary,
        textContentColor = Tone.secondary,
    )
}

/** One line for Settings: where updates stand. */
fun UpdateState.summary(): String = when (this) {
    UpdateState.Idle -> "Couchjet ${BuildConfig.VERSION_NAME}"
    UpdateState.Checking -> "Checking…"
    UpdateState.UpToDate -> "Couchjet ${BuildConfig.VERSION_NAME} is the newest version"
    is UpdateState.Available -> "Couchjet ${release.version} is out"
    is UpdateState.Downloading -> "Downloading Couchjet ${release.version}… ${(progress * 100).toInt()}%"
    is UpdateState.Ready, is UpdateState.NeedsConfirm -> "Couchjet ${(this as UpdateState.Pending).release.version} is ready to install"
    is UpdateState.NeedsPermission -> "Waiting for permission to install"
    is UpdateState.Installing -> "Installing Couchjet ${release.version}…"
    is UpdateState.Failed -> message
}
