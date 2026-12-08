package dev.couchjet.android

import android.content.Intent
import android.content.pm.ApplicationInfo
import android.graphics.drawable.ColorDrawable
import android.os.Bundle
import android.view.KeyEvent
import android.view.MotionEvent
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.animation.core.MutableTransitionState
import androidx.compose.foundation.layout.Box
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.rememberDrawerState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.toArgb
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {
    private val library by lazy { Library(applicationContext) }
    private val pad = HomePad()
    /** Settings is open or opening: Home's first-press handling stays out of the drawer. */
    private var drawerOpen: () -> Boolean = { false }
    /** The last press was a controller's, not a touch. */
    private var byController by mutableStateOf(false)

    override fun onCreate(savedInstanceState: Bundle?) {
        // Light status bar text on the dark backdrop, drawn edge to edge like the Mac's window.
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        super.onCreate(savedInstanceState)
        window.setBackgroundDrawable(ColorDrawable(Tone.ink.toArgb()))
        // Before any PSN call: the engine's HTTPS checks certificates through Android, and aborts without the context.
        NativeWindow.init(applicationContext)
        // Anonymous install count: a no-op with no PostHog key configured.
        InstallCount.start(this)
        // Debug builds only: `am start -n .../.MainActivity --ez preview true` shows the touch
        // controls without a stream (StreamActivity is not exported).
        if (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0 &&
            intent.getBooleanExtra(StreamActivity.EXTRA_PREVIEW, false)
        ) {
            startActivity(Intent(this, StreamActivity::class.java).putExtra(StreamActivity.EXTRA_PREVIEW, true))
        }
        setContent {
            CouchjetTheme {
                if (isTv) {
                    val drawer = rememberDrawerState(DrawerValue.Closed)
                    val scope = rememberCoroutineScope()
                    drawerOpen = { drawer.targetValue == DrawerValue.Open }
                    SettingsDrawer(drawer, byController) {
                        // The gear and Options open Settings; Options again closes it. Home takes focus
                        // back once the drawer has finished closing (isClosed), not when closing starts.
                        Home(library, pad, settingsShown = !drawer.isClosed, onSettings = { scope.launch { if (drawer.isClosed) drawer.open() else drawer.close() } })
                    }
                } else {
                    // A phone's Settings fills the screen. Home takes focus back once it has left.
                    val settings = remember { MutableTransitionState(false) }
                    drawerOpen = { settings.targetState }
                    Box {
                        Home(
                            library, pad,
                            settingsShown = settings.currentState || settings.targetState,
                            onSettings = { settings.targetState = !settings.targetState },
                        )
                        SettingsScreen(settings, byController) { settings.targetState = false }
                    }
                }
                UpdatePrompt()
            }
        }
    }

    override fun onStart() {
        super.onStart()
        Updates.resume(this)
        Updates.checkIfDue(this)
    }

    override fun onStop() {
        super.onStop()
        if (!isChangingConfigurations) Updates.onHomeStopped(this)
    }

    // Android turns an unused Triangle (Y) into Space and Options (Start) into a d-pad centre
    // press, so they'd press the focused control. Outside a game, Options opens and closes
    // Settings and Triangle does nothing. A TV remote's Menu does what Options does.
    // A touch puts the ring away; the next controller press brings it back on the main button.
    override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
        pad.ringShown = false
        byController = false
        return super.dispatchTouchEvent(ev)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean = when (event.keyCode) {
        KeyEvent.KEYCODE_BUTTON_Y -> true
        KeyEvent.KEYCODE_BUTTON_START, KeyEvent.KEYCODE_MENU -> {
            if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                byController = true
                pad.key(KeyEvent.KEYCODE_BUTTON_START)
            }
            true
        }
        // Taken before Compose, which would otherwise move focus from nowhere on its own.
        else -> (event.action == KeyEvent.ACTION_DOWN && !drawerOpen() && pad.key(event.keyCode)) || super.dispatchKeyEvent(event)
    }
}
