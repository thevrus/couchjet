package dev.couchjet.android

import android.content.Context
import android.content.pm.ApplicationInfo
import android.hardware.BatteryState
import android.hardware.input.InputManager
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.CombinedVibration
import android.app.GameManager
import android.os.Vibrator
import android.os.VibratorManager
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.os.VibrationEffect
import android.util.Log
import android.view.Gravity
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.WindowManager
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.compose.setContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.platform.ComposeView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.lifecycleScope
import java.io.File
import kotlin.math.roundToInt
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.rp_ffi.EngineConfig
import uniffi.rp_ffi.EngineEvent
import uniffi.rp_ffi.EngineEvents
import uniffi.rp_ffi.EngineFailure
import uniffi.rp_ffi.EngineFix
import uniffi.rp_ffi.EngineLink
import uniffi.rp_ffi.EngineRemoteConfig
import uniffi.rp_ffi.EngineStream
import uniffi.rp_ffi.FfiException
import uniffi.rp_ffi.consoleKeys
import androidx.compose.animation.Crossfade
import androidx.compose.animation.core.EaseInOut
import androidx.compose.animation.core.EaseOut
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.snap
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.draw.BlurredEdgeTreatment
import androidx.compose.ui.draw.blur
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import android.animation.ValueAnimator
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.hypot
import kotlin.math.sin
import kotlin.math.sqrt
import androidx.compose.foundation.text.BasicSecureTextField
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.TextObfuscationMode

private const val TAG = "Couchjet"

/**
 * The stream screen: a 16:9 SurfaceView with the touch controls over it.
 *
 * The engine cannot move to another surface. When the surface goes away (the app is backgrounded)
 * the stream is stopped and destroyed, and the next surfaceCreated starts a fresh one. So nothing
 * streams in the background and no foreground service is needed; the Wi-Fi lock lives here.
 */
class StreamActivity : ComponentActivity() {
    private val main = Handler(Looper.getMainLooper())
    private var stream: EngineStream? = null

    /** Bumped on every start and stop, so late events of an old stream are ignored. */
    private var generation = 0
    private var wifiLock: WifiManager.WifiLock? = null

    private var phase by mutableStateOf<Phase>(Phase.Connecting(waking = false, resting = false))
    private var passcodeWrong by mutableStateOf<Boolean?>(null)
    private var consoleName = "PlayStation"
    private var consoleId = ""
    /** Asleep when Play was pressed: the connecting screen says "Waking up" and glows amber. */
    private var resting = false
    private var holder: SurfaceHolder? = null
    private var retry: () -> Unit = {}
    private var lastConnecting = Phase.Connecting(waking = false, resting = false)
    /** Played over the internet: the console's PSN id, from the intent, in memory only. */
    private var internetId: String? = null
    /** This screen's hold on [Live], which tells Home a game is open. */
    private val liveOwner = Live.newOwner()

    /** Over the internet, what comes before connecting. */
    private enum class Reaching { AskingPsn, FindingPath }

    private sealed interface Phase {
        data class Connecting(val waking: Boolean, val resting: Boolean, val reaching: Reaching? = null) : Phase
        data object Streaming : Phase
        data object Reconnecting : Phase
        data class Failed(val title: String, val message: String, val canRetry: Boolean = true) : Phase
    }
    private var controlsVisible by mutableStateOf(true)

    /** The engine's latest report; dashes until the first one of a stream. */
    private var stats by mutableStateOf(StreamStats())

    /** The quick menu (the readout and its controls) is up. While it is, nothing reaches the console: the pad's keys and sticks drive the menu instead. */
    private var statsOpen by mutableStateOf(false)
    private var statsByKeys = false
    /** The pad's charge, read when the quick menu opens. */
    private var controllerCharge by mutableStateOf<String?>(null)

    /** The engine's connection verdict for this stream; null until it lands, and again from a reconnect on. */
    private var netCheck by mutableStateOf<NetVerdict?>(null)
    /** This game so far, summed up for the end screen (SessionSummary.kt). */
    private var game = SessionSummary()
    private var route by mutableStateOf<PlayRoute?>(null)
    /** What the console sends, as words; null until it has said. */
    private var pictureNow by mutableStateOf<String?>(null)
    /** elapsedRealtime when this session's game first showed. */
    private var playingSince by mutableStateOf<Long?>(null)
    private var soundMuted by mutableStateOf(false)
    /** The Picture quality and HDR the running stream asked for (a switch changes them once the engine takes it). */
    private var runningQuality by mutableStateOf(Quality.Auto)
    private var askedHdr by mutableStateOf(false)
    /** This screen can show HDR: the quick menu offers the switch only then. */
    private var displayHdr = false
    /** The picture is being switched to this; its overlay covers the restart. */
    private var switchingTo by mutableStateOf<String?>(null)
    private var lastSwitching = ""
    private var turningOff by mutableStateOf(false)
    /** Why the console didn't turn off, in place of the connection line for a few seconds. */
    private var turnOffNotice by mutableStateOf<String?>(null)
    /** The notice over the game, and a network one the quick menu held back until it closes. */
    private var notice by mutableStateOf<StreamNotice?>(null)
    private var heldNotice: StreamNotice? = null
    private var toldFramegenBehind = false
    /** How to open the quick menu was said once this stream (a controller has no button for it). */
    private var toldMenu = false
    /** A controller is connected; without one, the quick menu offers PS, Create and Options. */
    private var padsConnected by mutableStateOf(false)
    private val padNames = mutableMapOf<Int, String>()

    /** Last input of any kind (touch, controller, keyboard, mouse); the screen may sleep (ending the stream) when it is old. */
    private var lastInput = SystemClock.elapsedRealtime()
    private var screenHeld = true

    private val pad = PadState { send() }
    private val gamepads = Gamepads(pad) { hasAnalogTriggers(InputDevice.getDevice(it)) }

    /** Connected controllers; the touch controls hide while there is one. */
    private val controllers = mutableSetOf<Int>()
    private var inputManager: InputManager? = null

    /** The controller that last sent input gets the rumble; [rumbling] is the one vibrating now. */
    private var rumbleDevice: Int? = null
    private var rumbling: Int? = null

    /** The Vibration setting, read when a stream starts. */
    private var rumbleOn = true
    private var rumbleStrength = VibrationStrength.Strong

    /** The On-screen controls setting, read when the screen opens. */
    private var touchOn = true

    private val deviceListener = object : InputManager.InputDeviceListener {
        override fun onInputDeviceAdded(deviceId: Int) {
            val device = InputDevice.getDevice(deviceId)
            if (isController(device) && controllers.add(deviceId)) {
                controlsVisible = false
                padsConnected = true
                val name = padName(device!!).also { padNames[deviceId] = it }
                // Mid-game, a controller coming or going is worth a word, as on the Mac. The first
                // one also hears how to reach the quick menu.
                if (phase is Phase.Streaming) {
                    notice = if (toldMenu) StreamNotice(NoticeKind.PadIn, "$name connected") else menuHint(device)
                }
            }
        }

        override fun onInputDeviceRemoved(deviceId: Int) {
            gamepads.remove(deviceId)
            if (rumbleDevice == deviceId) rumbleDevice = null
            if (rumbling == deviceId) rumbling = null
            if (controllers.remove(deviceId)) {
                if (controllers.isEmpty()) {
                    controlsVisible = true
                    padsConnected = false
                }
                val name = padNames.remove(deviceId)
                if (name != null && phase is Phase.Streaming) notice = StreamNotice(NoticeKind.PadOut, "$name disconnected")
            }
        }

        // A pad whose sticks are reported a moment after it connects counts from then on.
        override fun onInputDeviceChanged(deviceId: Int) {
            if (deviceId !in controllers) onInputDeviceAdded(deviceId)
        }
    }

    // Every input event reaches the window through these, whatever handles it after.
    override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
        lastInput = SystemClock.elapsedRealtime()
        if (touchpadClick(ev)) return true
        return super.dispatchTouchEvent(ev)
    }

    override fun dispatchGenericMotionEvent(ev: MotionEvent): Boolean {
        // The readout is up and the console already let go: the system turns an unhandled hat
        // (the DualSense D-pad) into D-pad keys that move the readout's focus. Nothing reaches the pad.
        if (statsOpen) return super.dispatchGenericMotionEvent(ev)
        if (ev.isFromSource(InputDevice.SOURCE_JOYSTICK) && ev.actionMasked == MotionEvent.ACTION_MOVE) {
            // Only a real change counts as activity: a resting stick's noise must let the screen sleep.
            if (gamepads.motion(ev.deviceId, GamepadAxes.of(ev))) {
                lastInput = SystemClock.elapsedRealtime()
                rumbleDevice = ev.deviceId
            }
            return true
        }
        lastInput = SystemClock.elapsedRealtime()
        if (touchpadClick(ev)) return true
        return super.dispatchGenericMotionEvent(ev)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        lastInput = SystemClock.elapsedRealtime()
        // The readout is up: navigation keys go to its focus (A or Select closes it, B is Back);
        // every other pad key is swallowed, so PS can't fall back to Home and nothing reaches the console.
        if (statsOpen) {
            val fromPad = event.isFromSource(InputDevice.SOURCE_GAMEPAD) || event.isFromSource(InputDevice.SOURCE_JOYSTICK) ||
                KeyEvent.isGamepadButton(event.keyCode)
            return if (fromPad && event.keyCode !in READOUT_KEYS) true else super.dispatchKeyEvent(event)
        }
        // A TV remote's Menu key is not a pad button and never reaches the console: held, it opens the readout.
        if (event.keyCode == KeyEvent.KEYCODE_MENU) {
            if (event.action == KeyEvent.ACTION_DOWN && event.isLongPress) openStats(byKeys = true)
            return true
        }
        // Consumed, so the system never acts on a pad button: B would otherwise fall back to
        // Back and end the stream, MODE to Home. Keys that aren't pad buttons, Back among them, go on.
        val fromPad = event.isFromSource(InputDevice.SOURCE_GAMEPAD) || event.isFromSource(InputDevice.SOURCE_JOYSTICK) ||
            KeyEvent.isGamepadButton(event.keyCode)
        // A pad with its own Back key (some generic layouts) must not end the stream either; it is Create.
        // A held key's down repeats; only the first one is a press.
        val repeat = event.repeatCount > 0
        if (fromPad && event.keyCode == KeyEvent.KEYCODE_BACK) {
            gamepads.key(event.deviceId, KeyEvent.KEYCODE_BUTTON_SELECT, event.action == KeyEvent.ACTION_DOWN, repeat = repeat)
            return true
        }
        if (fromPad && gamepads.key(event.deviceId, event.keyCode, event.action == KeyEvent.ACTION_DOWN, repeat = repeat)) {
            rumbleDevice = event.deviceId
            return true
        }
        return super.dispatchKeyEvent(event)
    }

    /**
     * With Linux's hid-playstation driver the DualSense touchpad is a device of its own, a pointer
     * with Sony's vendor id, and its click is a primary button rather than a pad key. That click is
     * the touchpad button; its pointer must not press the on-screen controls.
     */
    private fun touchpadClick(ev: MotionEvent): Boolean {
        val device = ev.device ?: return false
        val pointer = ev.isFromSource(InputDevice.SOURCE_MOUSE) || ev.isFromSource(InputDevice.SOURCE_TOUCHPAD)
        if (device.vendorId != SONY_VENDOR_ID || !pointer || ev.isFromSource(InputDevice.SOURCE_TOUCHSCREEN)) return false
        if (statsOpen) return true
        gamepads.key(ev.deviceId, KeyEvent.KEYCODE_BUTTON_1, ev.buttonState and MotionEvent.BUTTON_PRIMARY != 0)
        return true
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NativeWindow.init(applicationContext)
        // Off on a TV, where the remote's Back ends the stream.
        touchOn = AppSettings.of(this).touchControls
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
        }
        WindowInsetsControllerCompat(window, window.decorView).apply {
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(WindowInsetsCompat.Type.systemBars())
        }

        // Debug builds only: shows the controls without starting a stream.
        val preview = applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0 &&
            intent.getBooleanExtra(EXTRA_PREVIEW, false)
        internetId = intent.getStringExtra(EXTRA_INTERNET_ID)?.takeIf { it.isNotBlank() }
        val address = intent.getStringExtra(EXTRA_ADDRESS) ?: if (preview || internetId != null) "" else null
        if (address == null) {
            finish()
            return
        }
        val hostId = intent.getStringExtra(EXTRA_HOST_ID)
        val name = intent.getStringExtra(EXTRA_NAME) ?: "PlayStation"
        consoleName = name
        consoleId = intent.getStringExtra(EXTRA_ID) ?: hostId ?: "manual-$address"
        // Over the internet there is no waking from here: PSN asks the console itself.
        resting = internetId == null && intent.getBooleanExtra(EXTRA_RESTING, false)
        phase = if (preview) Phase.Streaming else Phase.Connecting(waking = resting, resting = resting)
        val keysDir = File(filesDir, "keys").absolutePath
        retry = { holder?.let { startStream(it, address, hostId, name, keysDir) } }

        inputManager = getSystemService(InputManager::class.java).apply {
            registerInputDeviceListener(deviceListener, main)
            inputDeviceIds.filterTo(controllers) { isController(getInputDevice(it)) }
            controllers.forEach { id -> getInputDevice(id)?.let { padNames[id] = padName(it) } }
        }
        if (controllers.isNotEmpty()) {
            controlsVisible = false
            padsConnected = true
        }

        val root = FrameLayout(this).apply { setBackgroundColor(android.graphics.Color.BLACK) }
        val surface = SurfaceView(this)
        root.addView(surface, FrameLayout.LayoutParams(1, 1, Gravity.CENTER))
        // 16:9, as large as fits, black bars elsewhere.
        root.addOnLayoutChangeListener { _, l, t, r, b, _, _, _, _ ->
            val w = r - l
            val h = b - t
            val fitW = minOf(w, h * 16 / 9)
            val fitH = fitW * 9 / 16
            val lp = surface.layoutParams
            if (fitW > 0 && (lp.width != fitW || lp.height != fitH)) {
                lp.width = fitW
                lp.height = fitH
                surface.layoutParams = lp
            }
        }
        root.addView(ComposeView(this).apply { setContent { Overlay() } })
        setContentView(root)

        if (preview) {
            setBackgroundPreview(root)
        } else surface.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) {
                this@StreamActivity.holder = holder
                startStream(holder, address, hostId, name, keysDir)
            }
            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}
            override fun surfaceDestroyed(holder: SurfaceHolder) {
                this@StreamActivity.holder = null
                stopStream()
            }
        })

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                if (statsOpen) {
                    closeMenu()
                    return
                }
                stopStream()
                finish()
            }
        })

        // The controls repeat while held: the console treats silence as letting go.
        lifecycleScope.launch {
            while (isActive) {
                delay(50)
                if (pad.active) {
                    lastInput = SystemClock.elapsedRealtime()
                    send()
                }
                // Create and Options together for a second: the readout. Neither reaches the console during the chord.
                if (gamepads.tick()) openStats(byKeys = true)
                holdScreen(SystemClock.elapsedRealtime() - lastInput < IDLE_MS)
            }
        }
    }

    /**
     * Keeps the screen on while someone plays. After IDLE_MS with no input at all (touch,
     * controller, keyboard or mouse; a held control counts) the phone's own
     * screen timeout applies; the screen turning off stops the stream, so a phone left on the
     * table doesn't hold the console (it takes one client).
     */
    private fun holdScreen(on: Boolean) {
        if (on == screenHeld) return
        screenHeld = on
        if (on) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
    }

    // Updates neither download beside a game nor install over one (Updates.kt).
    override fun onStart() {
        super.onStart()
        Updates.gameStarted()
    }

    /** Not visible any more (home, app switch, screen off): end the stream, free the console. */
    override fun onStop() {
        stopStream()
        Updates.gameEnded(this)
        super.onStop()
    }

    override fun onDestroy() {
        stopStream()
        inputManager?.unregisterInputDeviceListener(deviceListener)
        super.onDestroy()
    }

    private fun setBackgroundPreview(root: FrameLayout) = root.setBackgroundColor(0xFF1B2A3A.toInt())

    /** Shows the quick menu over the game and lets go of the console's controls. Not mid-switch. */
    private fun openStats(byKeys: Boolean = false) {
        if (phase !is Phase.Streaming || switchingTo != null) return
        statsByKeys = byKeys
        pad.reset()
        controllerCharge = controllers.firstNotNullOfOrNull { InputDevice.getDevice(it)?.chargeText() }
        // A notice already up would jump across the screen as its edge changes.
        notice = null
        statsOpen = true
    }

    /** Back to the game. A network notice the menu held back comes up now, as on the Mac. */
    private fun closeMenu() {
        if (!statsOpen) return
        statsOpen = false
        val held = heldNotice
        if (held != null && phase is Phase.Streaming) {
            heldNotice = null
            notice = held
        } else {
            tellFramegenBehind()
        }
    }

    /** The connected pad's charge as the Mac's readout words it ("64%, charging"); null when it can't say (Android 11, or no reading). */
    private fun InputDevice.chargeText(): String? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S || !batteryState.isPresent) return null
        val level = batteryState.capacity.takeIf { !it.isNaN() && it >= 0f } ?: return null
        return chargeWords(level, batteryState.status == BatteryState.STATUS_CHARGING)
    }

    /** A DualSense by its name, as the Mac says it; any other pad by the name it reports. */
    private fun padName(device: InputDevice): String =
        if (device.vendorId == SONY_VENDOR_ID && device.productId in DUALSENSE_PRODUCTS) "DualSense" else device.name

    /** Smoother motion was asked for and this device can't make the frames in time: says so once. */
    /** The chord that opens the quick menu, named as on [device]: the console's own pad, or any other. */
    private fun menuHint(device: InputDevice): StreamNotice {
        toldMenu = true
        val keys = if (device.vendorId == SONY_VENDOR_ID) "Create and Options" else "View and Menu"
        return StreamNotice(NoticeKind.PadIn, "Hold $keys for the menu")
    }

    private fun tellFramegenBehind() {
        if (!stats.framegenBehind || toldFramegenBehind || phase !is Phase.Streaming || statsOpen) return
        toldFramegenBehind = true
        notice = StreamNotice(NoticeKind.Smoothness, "Smoother motion paused. It’ll retry on its own.")
    }

    /** The rows the picture fills on this screen, for Automatic. */
    private fun fit(): Int = resources.displayMetrics.let { fitRows(it.widthPixels, it.heightPixels) }

    private val canRestart: Boolean get() = phase is Phase.Streaming && switchingTo == null && stream != null && internetId == null

    /** Picture and HDR are fixed when a stream starts, so the engine restarts it inside the session; sound and controls carry on. */
    private fun switchPicture(to: Quality) {
        if (to == runningQuality || !canRestart) return
        val settings = AppSettings.of(this)
        settings.quality = to
        restart(to.title, to, askedHdr) { settings.quality = runningQuality }
    }

    private fun switchHdr(on: Boolean) {
        if (on == askedHdr || !canRestart) return
        val settings = AppSettings.of(this)
        settings.hdr = on
        restart(if (on) "HDR" else "standard color", runningQuality, on) { settings.hdr = askedHdr }
    }

    /** [undo] puts the setting back when the engine refuses the change. */
    private fun restart(name: String, quality: Quality, hdr: Boolean, undo: () -> Unit) {
        val s = stream ?: return
        val wantHdr = hdr && displayHdr
        switchingTo = name
        lastSwitching = name
        try {
            s.changePicture(quality.rows(fit()).toUInt(), quality.highQuality, wantHdr)
            runningQuality = quality
            askedHdr = wantHdr
        } catch (e: Exception) {
            // Refused, or a panic in the engine (InternalException): the stream carries on as it was.
            Log.w(TAG, "picture change refused: ${e.javaClass.simpleName}")
            undo()
            switchingTo = null
            notice = StreamNotice(NoticeKind.Problem, "Couldn’t change the picture.")
        }
    }

    private fun toggleSound() {
        soundMuted = !soundMuted
        AppSettings.of(this).muted = soundMuted
        stream?.setAudioMuted(soundMuted)
    }

    /** Puts the console in rest mode; the stream's end closes the screen. A refusal says so in the menu for a few seconds. */
    private fun turnOff() {
        val s = stream ?: return
        if (turningOff || phase !is Phase.Streaming) return
        turningOff = true
        turnOffNotice = null
        val gen = generation
        lifecycleScope.launch {
            val ok = withContext(Dispatchers.IO) {
                try {
                    s.rest()
                    true
                } catch (e: Exception) {
                    Log.w(TAG, "rest refused: ${e.javaClass.simpleName}")
                    false
                }
            }
            // Home shows it asleep, as the Mac does. Before the generation check: the stream's
            // end may already have arrived. Not one played over the internet: its Play goes
            // through PSN whatever state it is in.
            if (ok && internetId == null) Library.markResting(consoleId)
            if (gen != generation) return@launch
            turningOff = false
            if (!ok) {
                val message = "Couldn’t turn off $consoleName. It’s still on."
                turnOffNotice = message
                delay(4_000)
                if (turnOffNotice == message) turnOffNotice = null
            }
        }
    }

    /** A short press of a console button from the quick menu, for a player with no controller. */
    private fun tapButton(bit: UInt) {
        pad.hold(MENU_POINTER, buttons = bit)
        lifecycleScope.launch {
            delay(TAP_MS)
            pad.release(MENU_POINTER)
        }
    }

    /** How this device reaches the network, so the engine's advice can say Wi-Fi or wired. */
    private fun link(): EngineLink {
        val net = getSystemService(ConnectivityManager::class.java) ?: return EngineLink.UNKNOWN
        // Some builds throw here (a SecurityException); not knowing is fine.
        val caps = runCatching { net.getNetworkCapabilities(net.activeNetwork) }.getOrNull() ?: return EngineLink.UNKNOWN
        return when {
            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> EngineLink.WIRED
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> EngineLink.WI_FI
            else -> EngineLink.UNKNOWN
        }
    }

    private val menuActions = object : QuickMenuActions {
        override fun resume() = closeMenu()
        override fun setQuality(q: Quality) {
            closeMenu()
            switchPicture(q)
        }
        override fun setHdr(on: Boolean) {
            closeMenu()
            switchHdr(on)
        }
        override fun toggleSound() = this@StreamActivity.toggleSound()
        override fun press(button: UInt) = tapButton(button)
        override fun stop() {
            stopStream()
            finish()
        }
        override fun stopAndTurnOff() = turnOff()
    }

    private fun menuModel() = QuickMenuModel(
        consoleName = consoleName,
        status = turnOffNotice ?: if (turningOff) "Turning off…"
        else listOfNotNull(connectionStatus(netCheck, stats.rttMs), route?.title).joinToString(" · "),
        failed = turnOffNotice != null,
        stats = stats,
        picture = pictureNow,
        controller = controllerCharge,
        playingSince = playingSince,
        soundMuted = soundMuted,
        quality = runningQuality,
        hdr = if (displayHdr) askedHdr else null,
        turningOff = turningOff,
        consoleButtons = !padsConnected,
        // The engine refuses a picture change for a session over the internet.
        pictureChoices = internetId == null,
    )

    private fun send() {
        stream?.setController(pad.toController())
    }

    private fun startStream(holder: SurfaceHolder, address: String, hostId: String?, name: String, keysDir: String) {
        stopStream()
        stats = StreamStats()
        game = SessionSummary()
        val remote = internetId
        // Over the internet needs no keys of this device's: the console hands them out in the session.
        val keys = if (remote != null) null else consoleKeys(keysDir, hostId, name)
        if (remote == null && keys == null) {
            phase = Phase.Failed("Needs setup", "Set up $consoleName first: go back and choose Set Up on its page.", canRetry = false)
            return
        }
        val ptr = NativeWindow.fromSurface(holder.surface)
        if (ptr == 0L) {
            phase = Phase.Failed("Couldn’t connect", "Couldn’t open the screen for the picture.")
            return
        }
        lastInput = SystemClock.elapsedRealtime()
        val gen = ++generation
        // Settings are read once per stream; a change in Settings applies to the next one.
        val settings = AppSettings.of(this)
        displayHdr = runCatching { display?.isHdr == true }.getOrDefault(false)
        val picture = settings.picture(fit(), displayHdr)
        // What the quick menu reads for this session.
        runningQuality = settings.quality
        askedHdr = picture.hdr
        soundMuted = settings.muted
        netCheck = null
        route = if (remote == null) PlayRoute.HomeNetwork else null
        pictureNow = null
        playingSince = null
        switchingTo = null
        turningOff = false
        turnOffNotice = null
        heldNotice = null
        rumbleOn = settings.haptics
        rumbleStrength = settings.vibrationStrength
        gamepads.setMap(settings.buttonMap)
        // Smoother motion costs GPU time; the device's Battery game mode turns it off.
        NativeWindow.smootherMotion(settings.smootherMotion && !batteryGameMode())
        NativeWindow.sharperPicture(settings.sharperPictureOn)
        // The same picture and sound as on the LAN; only how the console is found differs.
        val remoteConfig = remote?.let {
            EngineRemoteConfig(
                consoleId = it,
                height = picture.height.toUInt(),
                fps = picture.fps.toUInt(),
                hdr = picture.hdr,
                microphone = false,
                highQuality = picture.highQuality,
            )
        }
        val lanConfig = keys?.let {
            EngineConfig(
                host = address,
                registKey = it.registKey,
                rpKey = it.rpKey,
                height = picture.height.toUInt(),
                fps = picture.fps.toUInt(),
                hdr = picture.hdr,
                microphone = false,
                highQuality = picture.highQuality,
            )
        }
        val asked = "${picture.height}p, ${picture.fps} fps, HDR ${if (picture.hdr) "on" else "off"}, " +
            "more bitrate ${if (picture.highQuality) "on" else "off"}"
        val report = Diagnostics.log.begin(
            asked, overInternet = remoteConfig != null, secrets = listOfNotNull(name, address, hostId, consoleId, remote),
        )
        val events = object : EngineEvents {
            // On an engine thread: hand over to the main thread at once.
            override fun onEvent(event: EngineEvent) {
                Diagnostics.log.event(report, event)
                // The end-of-session report arrives after stopStream has moved on: log it here.
                if (event is EngineEvent.Diagnostics) {
                    event.lines.forEach { Log.i(TAG, it) }
                    return
                }
                main.post { if (gen == generation) handle(event) }
            }
        }
        phase = Phase.Connecting(waking = resting, resting = resting)
        passcodeWrong = null
        // Read before the stream exists, so nothing between start() and keeping it can throw.
        val link = link()
        try {
            // start() owns the window reference from here on, also when it throws.
            val started = if (remoteConfig != null) EngineStream.startRemote(remoteConfig, events, ptr.toULong())
            else EngineStream.start(lanConfig!!, events, ptr.toULong())
            stream = started.also {
                it.setLink(link)
                it.setAudioMuted(settings.muted)
                it.setAudioVolume(settings.volume)
                // Off: the engine sends haptics as Rumble events (zeroed by rumble()) instead of
                // playing them on a USB DualSense's actuators itself.
                it.setHapticsEnabled(settings.haptics)
                it.setHapticsGain(settings.vibrationStrength.scale)
            }
            Live.connecting(liveOwner, consoleId)
        } catch (e: FfiException) {
            val detail = when (e) {
                is FfiException.InvalidConfig -> e.detail
                is FfiException.Refused -> e.detail
            }
            Log.w(TAG, "start failed: $detail")
            Diagnostics.log.end(report, "could not start: $detail")
            phase = Phase.Failed("Couldn’t connect", detail)
            return
        } catch (e: Exception) {
            // A panic in the engine arrives as InternalException.
            Log.e(TAG, "start failed", e)
            Diagnostics.log.end(report, "could not start: ${e.javaClass.simpleName}")
            phase = Phase.Failed("Couldn’t connect", "Couldn’t start the stream.")
            return
        }
        holdWifi(true)
    }

    /** Low-latency Wi-Fi (no power-save naps) while a stream runs. */
    private fun holdWifi(on: Boolean) {
        if (on && wifiLock == null) {
            // A TV on Ethernet only has no Wi-Fi to hold.
            val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager ?: return
            wifiLock = wifi.createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "couchjet-stream").apply {
                setReferenceCounted(false)
                acquire()
            }
        } else if (!on) {
            wifiLock?.takeIf { it.isHeld }?.release()
            wifiLock = null
        }
    }

    /** Stops and frees the stream, if there is one. Safe to call twice. */
    private fun stopStream() {
        generation++
        statsOpen = false
        val s = stream ?: return
        stream = null
        Live.ended(liveOwner)
        pad.reset()
        rumble(0f, 0f)
        s.stop()
        s.destroy()
        holdWifi(false)
    }

    private fun handle(event: EngineEvent) {
        game.on(event, streaming = phase is Phase.Streaming, changingPicture = switchingTo != null)
        when (event) {
            EngineEvent.Waking -> phase = Phase.Connecting(waking = true, resting = resting)
            // After Waking, Connecting means the console is up: the screen stops saying "Waking up…".
            EngineEvent.Connecting -> {
                // From any other phase (a reconnect, waking, the internet steps), not over itself.
                val now = phase as? Phase.Connecting
                if (now == null || now.waking || now.reaching != null) phase = Phase.Connecting(waking = false, resting = resting)
            }
            // A picture switch reports as reconnecting too; its own overlay covers it then.
            EngineEvent.Reconnecting -> {
                phase = Phase.Reconnecting
                Live.connecting(liveOwner, consoleId)
                statsOpen = false
                stats = StreamStats()
                netCheck = null // the verdict is measured again
                heldNotice = null // it was about the connection before this
                rumble(0f, 0f) // the console may not get to send a stop
            }
            is EngineEvent.Streaming -> {
                if (phase !is Phase.Streaming) Library.markPlayed(this, consoleId)
                if (!toldMenu) controllers.firstOrNull()?.let { InputDevice.getDevice(it) }?.let { notice = menuHint(it) }
                phase = Phase.Streaming
                Live.playing(liveOwner, consoleId)
                resting = false
                passcodeWrong = null
                switchingTo = null
                pictureNow = pictureSummary(event.width.toInt(), event.height.toInt(), event.hevc, event.hdr)
                if (playingSince == null) playingSince = SystemClock.elapsedRealtime()
            }
            is EngineEvent.PasscodeNeeded -> passcodeWrong = event.wrong
            is EngineEvent.Diagnostics -> {} // logged in onEvent
            is EngineEvent.Ended -> {
                passcodeWrong = null
                switchingTo = null
                val failure = event.failure
                stopStream()
                if (failure == null) finish()
                else phase = Phase.Failed(
                    if (failure == EngineFailure.ConnectionLost) "Connection lost" else "Couldn’t connect",
                    failureMessage(failure),
                    // Trying again can't work before a new sign-in, which happens in Settings.
                    canRetry = failure != EngineFailure.SignInNeeded,
                )
            }
            is EngineEvent.Rumble -> rumble(event.low, event.high)
            // Adaptive triggers: Android has no API for a controller's trigger motors, so the
            // effects can't reach a DualSense connected to the phone.
            is EngineEvent.Stats -> {
                val upscale = UpscaleStatus.of(NativeWindow.upscaleStatus())
                stats = StreamStats.of(event.stats).copy(upscale = upscale)
                // Only a stream that asked for it can find the device unfit for it. Remembered for
                // this app and OS build, so later streams start without it.
                if (upscale.unfit) AppSettings.of(this).let { if (it.sharperPictureOn) it.markSharperPictureTooSlow() }
                tellFramegenBehind()
            }
            // Bad Wi-Fi or a VPN in the way gets a notice over the game; any other advice waits
            // in the quick menu's connection line. With the menu up, the notice waits for it to close.
            is EngineEvent.NetCheck -> {
                val v = NetVerdict(event.check.grade, event.check.fix, event.check.advice)
                netCheck = v
                if (phase !is Phase.Streaming) return
                val text = netNotice(v, runningQuality)
                if (text == null) {
                    heldNotice = null // a newer, better verdict replaces one still waiting
                    return
                }
                val n = StreamNotice(if (v.fix == EngineFix.TURN_OFF_VPN) NoticeKind.Vpn else NoticeKind.Network, text)
                if (statsOpen) heldNotice = n else notice = n
            }
            is EngineEvent.Triggers -> {}
            // Over the internet: PSN is asked for the console, then a way to it is found.
            EngineEvent.AskingPsn -> phase = Phase.Connecting(waking = false, resting = false, reaching = Reaching.AskingPsn)
            EngineEvent.FindingPath -> phase = Phase.Connecting(waking = false, resting = false, reaching = Reaching.FindingPath)
            is EngineEvent.PathFound -> route = if (event.sameNetwork) PlayRoute.HomeNetworkThroughPsn else PlayRoute.Internet
        }
    }

    /** Runs the controller's motors at these levels, 0..1, until the next call. */
    private fun rumble(requestedLow: Float, requestedHigh: Float) {
        // Vibration off in Settings: the motors stay still.
        val low = if (rumbleOn) rumbleStrength.apply(requestedLow) else 0f
        val high = if (rumbleOn) rumbleStrength.apply(requestedHigh) else 0f
        val target = rumbleDevice
        rumbling?.takeIf { it != target }?.let { motors(it, 0f, 0f) }
        rumbling = null
        if (target != null && motors(target, low, high) && (low > 0f || high > 0f)) rumbling = target
    }

    /** The player picked Battery in the device's game mode (a handheld's performance switch). */
    private fun batteryGameMode(): Boolean =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
            getSystemService(GameManager::class.java)?.gameMode == GameManager.GAME_MODE_BATTERY

    /** [low] is the large motor, [high] the small one. False if the device has no vibrator. */
    private fun motors(deviceId: Int, low: Float, high: Float): Boolean {
        val device = InputDevice.getDevice(deviceId) ?: return false
        val on = low > 0f || high > 0f
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val manager = device.vibratorManager
                val ids = manager.vibratorIds.sorted()
                when (rumbleOut(ids.size, device.isExternal)) {
                    RumbleOut.Nowhere -> return false
                    RumbleOut.Body -> return body(on, maxOf(low, high))
                    RumbleOut.Pad -> {}
                }
                when {
                    !on -> manager.cancel()
                    // Android drives a Linux rumble pad as vibrator 0, the strong (large) motor,
                    // and 1, the weak (small) one (FF_STRONG/WEAK_MAGNITUDE_CHANNEL_IDX in EventHub).
                    ids.size >= 2 -> manager.vibrate(
                        CombinedVibration.startParallel()
                            .addVibrator(ids[0], steady(low))
                            .addVibrator(ids[1], steady(high))
                            .combine(),
                    )
                    else -> manager.vibrate(CombinedVibration.createParallel(steady(maxOf(low, high))))
                }
            } else {
                @Suppress("DEPRECATION")
                val vibrator = device.vibrator
                when (rumbleOut(if (vibrator.hasVibrator()) 1 else 0, device.isExternal)) {
                    RumbleOut.Nowhere -> return false
                    RumbleOut.Body -> return body(on, maxOf(low, high))
                    RumbleOut.Pad -> {}
                }
                if (on) vibrator.vibrate(steady(maxOf(low, high))) else vibrator.cancel()
            }
        } catch (e: RuntimeException) {
            // A controller that drops out mid-call must not take the stream with it.
            Log.w(TAG, "rumble failed", e)
            return false
        }
        return true
    }

    /** The device's own motor, for a handheld whose built-in controls have none. One motor, so the stronger level. */
    private fun body(on: Boolean, level: Float): Boolean {
        val vibrator = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            getSystemService(VibratorManager::class.java)?.defaultVibrator
        } else {
            @Suppress("DEPRECATION")
            getSystemService(Vibrator::class.java)
        }
        if (vibrator == null || !vibrator.hasVibrator()) return false
        if (on) vibrator.vibrate(steady(level)) else vibrator.cancel()
        return true
    }

    /** Repeats until cancelled or replaced: the engine sends a new level on every change. */
    private fun steady(level: Float): VibrationEffect =
        VibrationEffect.createWaveform(longArrayOf(1000), intArrayOf((level.coerceIn(0f, 1f) * 255).roundToInt()), 0)

    /** As the Apple app words them; the PSN step and status go to the log only. */
    private fun failureMessage(f: EngineFailure): String {
        val name = consoleName
        val overInternet = internetId != null
        return when (f) {
            EngineFailure.Unreachable ->
                if (overInternet) "$name isn’t answering. Make sure it’s plugged in and connected to the internet, then try again."
                else "Couldn’t reach your PlayStation. Check that it is on and on the same network."
            EngineFailure.CannotWake -> "Couldn’t wake your PlayStation. Turn it on and try again."
            EngineFailure.Busy -> "Someone else is playing $name remotely. When they stop, try again."
            EngineFailure.RemotePlayOff -> "Remote Play is turned off on $name. On your PlayStation, go to Settings ›\u00A0System ›\u00A0Remote Play and turn on Enable Remote Play."
            EngineFailure.ConnectionLost ->
                if (overInternet) "The connection to $name dropped. Over the internet, a game can’t pick up where it left off on its own. Try again to get back in."
                else "The connection to your PlayStation was lost."
            EngineFailure.SignInNeeded -> "Your PlayStation Network sign-in has run out. Sign in again in Settings, then try again."
            is EngineFailure.PsnUnavailable -> {
                Log.w(TAG, "PSN refused: ${f.detail}")
                "PlayStation Network couldn’t start this connection. Check your internet connection and try again in a moment."
            }
            EngineFailure.NoPath -> "Couldn’t find a path to $name from this network. Some networks, like hotel or office Wi-Fi, don’t let games through. Try another network or your phone’s hotspot."
            is EngineFailure.Other -> "Something went wrong: ${f.message}"
        }
    }

    @Composable
    private fun Overlay() {
        CouchjetTheme(opaque = false) {
            Box(Modifier.fillMaxSize()) {
                val live = phase is Phase.Streaming || phase is Phase.Reconnecting
                val end = {
                    stopStream()
                    finish()
                }
                // With animations removed in the system settings, screens change with a plain fade.
                val still = remember { !ValueAnimator.areAnimatorsEnabled() }
                val menuOpen = statsOpen && phase is Phase.Streaming
                if (live) {
                    if (touchOn) {
                        // The controls step aside while the menu is up: the game stays bright behind
                        // the figures, with nothing else drawn over it. Only their drawing fades:
                        // they stay as they were underneath, so a held button isn't let go.
                        val controlsAlpha by animateFloatAsState(if (menuOpen) 0f else 1f, Motion.toggle(), label = "controls")
                        Box(Modifier.fillMaxSize().graphicsLayer { alpha = controlsAlpha }) {
                            TouchControls(pad, controlsVisible, onVisibleChange = { controlsVisible = it }, onEnd = end, onStats = { openStats() })
                        }
                    } else {
                        EndOnTap(end) { openStats() }
                    }
                }
                if (menuOpen) QuickMenu(menuModel(), statsByKeys, menuActions)
                if (live) StreamNoticeHost(notice, atTop = statsOpen) { gone -> if (notice?.id == gone.id) notice = null }
                AnimatedVisibility(phase is Phase.Reconnecting && switchingTo == null, enter = fadeIn(Motion.toggle()), exit = fadeOut(Motion.toggle())) { Reconnecting() }
                AnimatedVisibility(
                    switchingTo != null && live,
                    enter = fadeIn(tween(300)),
                    // The picture is back: get out of its way quickly.
                    exit = fadeOut(tween(250)),
                ) { SwitchingPicture(lastSwitching) }
                // The connecting screen opens onto the game once the first picture is in: light
                // crosses it, then it opens from the middle out (about 1.1 s, drawn by Connecting
                // itself, which stays up that long). Leaving for anything else (a failure, which
                // covers it) it just fades. The last connecting state is kept for the way out, so
                // its words don't change as it leaves.
                (phase as? Phase.Connecting)?.let { lastConnecting = it }
                val arriving = live && !still
                AnimatedVisibility(
                    phase is Phase.Connecting,
                    enter = fadeIn(Motion.toggle()),
                    exit = if (arriving) fadeOut(snap(delayMillis = ARRIVAL_MS)) else fadeOut(Motion.leave()),
                ) {
                    Connecting(lastConnecting, active = phase is Phase.Connecting, arriving = arriving, still = still)
                }
                (phase as? Phase.Failed)?.let { f ->
                    MessageScreen(
                        mood = Mood.Offline,
                        key = consoleId,
                        title = f.title,
                        // A game that ran says how it went: the delay, the drops and the likely cause.
                        message = if (game.isWorthShowing) listOfNotNull(f.message, game.line, game.cause).joinToString("\n") else f.message,
                        primary = if (f.canRetry) "Try Again" to { retry() } else "Close" to { finish() },
                        secondary = if (f.canRetry) "Close" to { finish() } else null,
                    )
                }
                passcodeWrong?.let { wrong -> PasscodeDialog(wrong) }
            }
        }
    }

    /** With on-screen controls off, a tap on the picture shows End for a few seconds. */
    @Composable
    private fun EndOnTap(onEnd: () -> Unit, onStats: () -> Unit) {
        var shown by remember { mutableStateOf(false) }
        LaunchedEffect(shown) {
            if (shown) {
                delay(END_SHOWN_MS)
                shown = false
            }
        }
        Box(
            Modifier
                .fillMaxSize()
                .pointerInput(Unit) { detectTapGestures { shown = true } }
                // TalkBack can't tap through a gesture detector: give it the same action.
                .semantics { onClick(label = "Show End button") { shown = true; true } },
        ) {
            // Not under the quick menu, where the D-pad could reach End.
            AnimatedVisibility(
                shown && !statsOpen,
                Modifier.align(Alignment.TopEnd),
                enter = fadeIn(Motion.toggle()),
                exit = fadeOut(Motion.toggle()),
            ) {
                // The same capsules as the menu's own row.
                Row(
                    Modifier.windowInsetsPadding(Layout.safe).padding(Space.Inset),
                    horizontalArrangement = Arrangement.spacedBy(Space.Item),
                ) {
                    StreamPill("Menu", onClick = { shown = false; onStats() }, label = "Quick menu")
                    StreamPill("End", onClick = onEnd, label = "End stream")
                }
            }
        }
    }

    /**
     * The connecting screen, as on the Mac: the app's ink, a ring of light streams turning about
     * the middle, and the console's name inside it with one line for what is happening now. When
     * the first picture is in ([active] turns false) the waiting words fall away, the name swells,
     * light crosses the screen, and the dark opens from the middle onto the game ([arriving]).
     */
    @Composable
    private fun Connecting(state: Phase.Connecting, active: Boolean, arriving: Boolean, still: Boolean) {
        // Only the first picture opens it: a failure takes its place with a plain fade.
        val leaving = !active && arriving
        // Beat one: the waiting controls fall away, the name swells, light crosses the screen.
        val lift = animateFloatAsState(if (leaving) 1f else 0f, tween(350, easing = EaseOut), label = "lift")
        val cross = animateFloatAsState(if (leaving) 1f else 0f, tween(1000, easing = EaseInOut), label = "cross")
        // Beat two: the screen opens from the centre onto the game.
        val open = animateFloatAsState(if (leaving) 1f else 0f, tween(700, delayMillis = 350, easing = Strong), label = "open")
        BoxWithConstraints(
            Modifier.fillMaxSize()
                // While connecting it takes every touch, so nothing reaches the controls under it.
                // Once the picture is in, touches go through to the game, as on the Mac.
                .then(if (active) Modifier.pointerInput(Unit) { awaitPointerEventScope { while (true) awaitPointerEvent() } } else Modifier),
            contentAlignment = Alignment.Center,
        ) {
            // The ring takes most of the short side, within bounds, and the words stay inside its
            // clear middle (the chord of it at the height the name's line sits above the centre).
            val across = (minOf(maxWidth, maxHeight) * 0.8f).coerceIn(340.dp, 600.dp)
            val clear = across.value * 0.4f * 0.76f
            val room = (2f * sqrt(clear * clear - 64f * 64f)).dp
            val reach = hypot(maxWidth.value, maxHeight.value) * 1.3f

            // Only the dark is drawn here, in a layer of its own, so the hole cuts it and nothing else.
            Canvas(Modifier.fillMaxSize().graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }) {
                drawRect(Tone.ink)
                val l = lift.value
                if (l > 0f) {
                    // The arrival's light: one band entering off one edge and leaving off the other.
                    val band = size.width * 0.3f
                    val x = (size.width - band) / 2 + size.width * (2f * cross.value - 1f)
                    rotate(16f) {
                        drawRect(
                            Brush.horizontalGradient(listOf(Color.Transparent, ArrivalLight.copy(alpha = 0.5f), Color.Transparent), startX = x, endX = x + band),
                            topLeft = Offset(x, -size.height / 2), size = Size(band, size.height * 2),
                            alpha = l, blendMode = BlendMode.Plus,
                        )
                    }
                }
                val o = open.value
                if (o > 0f) {
                    // A widening hole with a soft edge: the game shows through from the middle out.
                    val r = reach.dp.toPx() / 2 * o
                    drawCircle(
                        Brush.radialGradient(0f to Color.Black, 0.8f to Color.Black, 1f to Color.Transparent, center = center, radius = r),
                        r, center, blendMode = BlendMode.DstOut,
                    )
                }
            }
            // It draws in a breath as the light crosses, then its rim rides out on the edge of the opening.
            Vortex(
                target = if (leaving) 1.35f else if (state.waking) 0.4f else 1f,
                seconds = if (state.waking && !leaving) 3.5f else 0.7f,
                still = still,
                glow = across / 40,
                modifier = Modifier.requiredSize(across).graphicsLayer {
                    val o = open.value
                    val s = if (o > 0f) 0.94f + (reach / across.value - 0.94f) * o else 1f - 0.06f * lift.value
                    scaleX = s
                    scaleY = s
                    alpha = 1f - o
                },
            )
            Column(Modifier.width(room), horizontalAlignment = Alignment.CenterHorizontally) {
                BasicText(
                    consoleName,
                    style = Type.screen.copy(color = Tone.primary, textAlign = TextAlign.Center),
                    // A name with no space shrinks to one line rather than breaking at a hyphen or mid-word.
                    maxLines = if (consoleName.any { it.isWhitespace() }) 2 else 1,
                    overflow = TextOverflow.Ellipsis,
                    autoSize = TextAutoSize.StepBased(minFontSize = 19.sp, maxFontSize = 32.sp),
                    modifier = Modifier.graphicsLayer {
                        val s = 1f + 0.12f * lift.value
                        scaleX = s
                        scaleY = s
                        alpha = 1f - open.value
                    },
                )
                Column(
                    Modifier.graphicsLayer {
                        alpha = 1f - lift.value
                        // A motion distance, not spacing.
                        translationY = 10.dp.toPx() * lift.value
                    },
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    val step = when {
                        state.waking -> "Waking up…"
                        state.reaching == Reaching.AskingPsn -> "Asking PlayStation Network…"
                        state.reaching == Reaching.FindingPath -> "Finding a path…"
                        else -> "Connecting…"
                    }
                    // One step fades into the next.
                    Crossfade(step, Modifier.padding(top = Space.Bond), animationSpec = if (still) snap() else Motion.swap(), label = "step") {
                        // Two lines at most, shrinking so a large font scale stays clear of the ring.
                        BasicText(
                            it, style = Type.title3.copy(fontWeight = FontWeight.Normal, color = Tone.secondary, textAlign = TextAlign.Center),
                            maxLines = 2, overflow = TextOverflow.Ellipsis,
                            autoSize = TextAutoSize.StepBased(minFontSize = Type.subheadline.fontSize, maxFontSize = Type.title3.fontSize),
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                    GlassButton("Cancel", enabled = active, onClick = {
                        stopStream()
                        finish()
                    // A little closer on the smallest ring, so the capsule stays clear of the streams.
                    }, modifier = Modifier.padding(top = if (across < 400.dp) Space.Inset else Space.Group))
                }
            }
        }
    }

    @Composable
    private fun Reconnecting() {
        Box(Modifier.fillMaxSize().background(Color.Black.copy(alpha = 0.55f)), contentAlignment = Alignment.Center) {
            Column(
                Modifier.glass(RoundedCornerShape(Corner.panel)).padding(Layout.sheet),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Spinner(color = Tone.primary)
                Text("Reconnecting…", style = Type.status, color = Tone.primary, modifier = Modifier.padding(top = Space.Related))
            }
        }
    }

    /**
     * The console's login passcode, asked for before the game starts: a title, what to type, one
     * field, a status line that keeps its height so the buttons don't jump, and Cancel beside the
     * one action, as the Mac's sheet. The digits live only in this dialog's state.
     */
    @Composable
    private fun PasscodeDialog(wrong: Boolean) {
        val typed = remember(wrong) { TextFieldState() }
        val code = typed.text.toString()
        val focus = remember { FocusRequester() }
        val tv = LocalContext.current.isTv
        // The field takes the keyboard at once. Not on a TV, where the remote reaches it and its
        // keyboard would cover the dialog before anyone asked for it.
        LaunchedEffect(wrong) { if (!tv) runCatching { focus.requestFocus() } }
        val send = {
            if (code.length == 4) {
                try {
                    stream?.submitPasscode(code)
                    passcodeWrong = null
                } catch (e: FfiException) {
                    Log.w(TAG, "passcode refused")
                }
            }
        }
        Dialog(onDismissRequest = {}, properties = DialogProperties(dismissOnBackPress = false, dismissOnClickOutside = false)) {
            Column(Modifier.widthIn(max = 440.dp).background(Tone.raised, RoundedCornerShape(Corner.panel)).padding(Layout.sheet)) {
                Text("Enter Passcode", style = Type.title2, color = Tone.primary)
                Text(
                    "Type the 4-digit passcode you use to log in on $consoleName.",
                    style = Type.body, color = Tone.secondary, modifier = Modifier.padding(top = Space.Item),
                )
                BasicSecureTextField(
                    state = typed,
                    inputTransformation = {
                        val kept = asCharSequence().filter { it in '0'..'9' }.take(4).toString()
                        if (kept != asCharSequence().toString()) replace(0, length, kept)
                    },
                    // Hidden as typed, never the last digit shown: the screen may be a TV in a full room.
                    textObfuscationMode = TextObfuscationMode.Hidden,
                    // Four digits in four places, set a little wider apart than the pairing code's eight.
                    textStyle = Type.code.copy(color = Tone.primary, letterSpacing = 8.sp, textAlign = TextAlign.Center),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword, imeAction = ImeAction.Done),
                    onKeyboardAction = { send() },
                    cursorBrush = SolidColor(Tone.primary),
                    modifier = Modifier
                        .padding(top = Space.Group)
                        .fillMaxWidth()
                        .focusRequester(focus)
                        .field()
                        .padding(vertical = Space.Related)
                        .semantics { contentDescription = "Passcode" },
                )
                FormStatus(if (wrong) "That passcode didn’t work." else null)
                FormActions(onCancel = { stream?.stop() }) {
                    PrimaryButton("Continue", send, enabled = code.length == 4, size = ControlSize.Large)
                }
            }
        }
    }

    companion object {
        const val EXTRA_ID = "id"
        const val EXTRA_RESTING = "resting"
        const val EXTRA_ADDRESS = "address"
        const val EXTRA_HOST_ID = "hostId"
        const val EXTRA_NAME = "name"
        /** The console's PSN id, for play over the internet. Never saved or logged. */
        const val EXTRA_INTERNET_ID = "internetId"
        const val EXTRA_PREVIEW = "preview"
        private const val IDLE_MS = 5 * 60_000L
        private const val END_SHOWN_MS = 3_000L
        /** How long the connecting screen takes to open onto the game: the lift, then the opening. */
        private const val ARRIVAL_MS = 1_100
        private const val SONY_VENDOR_ID = 0x054c
        /** DualSense and DualSense Edge. */
        private val DUALSENSE_PRODUCTS = setOf(0x0ce6, 0x0df2)
        /** The quick menu's own finger on the pad, apart from touches (0 and up) and controllers. */
        private const val MENU_POINTER = Long.MIN_VALUE
        private const val TAP_MS = 100L

        /** The pad keys that move or press in the open readout; every other pad key is swallowed. */
        private val READOUT_KEYS = setOf(
            KeyEvent.KEYCODE_BUTTON_A, KeyEvent.KEYCODE_BUTTON_B, KeyEvent.KEYCODE_BACK,
            KeyEvent.KEYCODE_DPAD_CENTER, KeyEvent.KEYCODE_ENTER,
            KeyEvent.KEYCODE_DPAD_UP, KeyEvent.KEYCODE_DPAD_DOWN, KeyEvent.KEYCODE_DPAD_LEFT, KeyEvent.KEYCODE_DPAD_RIGHT,
        )
    }
}

/** The arrival's light and the ring's brightest streams: the app's blue, lifted toward white. */
private val ArrivalLight = lerp(Tone.blue, Color.White, 0.35f)
private val Ice = Color(red = 0.84f, green = 0.92f, blue = 1f)

private fun mix(low: Float, high: Float, t: Float) = low + (high - low) * t

/** What never changes about one stream of the ring. */
private class VortexStream(index: Int) {
    /** A fixed number in 0...1 for each stream and trait, so the ring is the same every launch. */
    private fun hash(index: Int, trait: Int): Float {
        val x = sin(index * 127.1 + trait * 311.7) * 43758.5453
        return (x - floor(x)).toFloat()
    }

    private val a = hash(index, 1)
    private val b = hash(index, 2)
    private val c = hash(index, 3)
    private val d = hash(index, 4)

    /** How far off the ring's middle line it runs (-1...1, most near 0), and how fast it laps. */
    val stray = (2 * a - 1) * abs(2 * a - 1)
    val speed = 1f + 1.3f * b
    /** Where on the ring it starts, how long it is at full light, and its own slow swell. */
    val start = c * 2 * PI.toFloat()
    val length = 0.35f + 1.1f * c
    val swellRate = 0.6f + d
    val swellStart = b * 2 * PI.toFloat()
    /** Deep blue to ice, most of them blue. */
    val color = lerp(Tone.blue, Ice, d * d)
    val glow = mix(0.25f, 1f, b)
    val weight = 0.8f + 2.4f * d * d
}

private val VortexStreams = List(84) { VortexStream(it) }

/**
 * Each stream is drawn as this many pieces, fading from its head to its tail: the Mac's own ten,
 * which keeps a frame to 840 short lines (and twice that with the glow, from Android 12 on).
 */
private const val VORTEX_STEPS = 10

/**
 * The connecting screen's one moving thing, as the Mac's: a ring of light streams turning about
 * the middle on plain dark, in the app's blues. While the console wakes ([target] low) the streams
 * are few, dim and scattered, and gather slowly. Once Couchjet is reaching it they draw into a
 * bright, fast ring. Both the turn and the light are eased frame to frame over about [seconds], so
 * a change of state bends the motion and never jumps it. [still] holds the ring where it is.
 */
@Composable
private fun Vortex(target: Float, seconds: Float, still: Boolean, glow: Dp, modifier: Modifier = Modifier) {
    val flow = remember { floatArrayOf(0f, 0f) } // how far it has turned, how lit it is
    val frame = remember { mutableLongStateOf(0L) }
    val goal by rememberUpdatedState(target)
    val pace by rememberUpdatedState(seconds)
    LaunchedEffect(still) {
        if (still) return@LaunchedEffect
        var last = 0L
        while (true) {
            withFrameNanos { now ->
                if (last != 0L) {
                    val step = ((now - last) / 1e9f).coerceIn(0f, 1f / 15f)
                    flow[1] += (goal - flow[1]) * minOf(step * 3f / pace, 1f)
                    flow[0] += step * mix(0.3f, 1f, flow[1])
                }
                last = now
                frame.longValue = now
            }
        }
    }
    val draw: DrawScope.() -> Unit = {
        frame.longValue // redraw on every frame of the loop above
        // A held ring can't ease into its state, so it shows it at once.
        vortex(turn = flow[0], energy = if (still) goal else flow[1])
    }
    Box(modifier) {
        // Drawn twice: once out of focus for the light each stream throws, once sharp. Android 11
        // can't blur a layer and gets the sharp one alone.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            Canvas(Modifier.fillMaxSize().blur(glow, BlurredEdgeTreatment.Unbounded), draw)
        }
        Canvas(Modifier.fillMaxSize(), draw)
    }
}

private fun DrawScope.vortex(turn: Float, energy: Float) {
    val ring = size.width * 0.4f
    val lit = minOf(energy, 1f)
    // Most streams run near the ring's middle line and a few stray. Asleep, they scatter wider.
    val scatter = mix(0.22f, 0.10f, lit)
    val reach = mix(0.45f, 1f, lit)
    val brightness = mix(0.12f, 1f, energy)
    val thickness = size.width / 360f
    for (stream in VortexStreams) {
        val stray = stream.stray * scatter
        val head = turn * stream.speed * (1f - 1.5f * stray) + stream.start
        val length = stream.length * reach
        // Each stream is drawn inward along its length, and rides a slow swell of its own.
        val middle = 1f + stray + 0.012f * sin(turn * stream.swellRate + stream.swellStart)
        val light = (stream.glow * brightness).coerceAtMost(1f)
        var from = center + Offset(cos(head), sin(head)) * (ring * middle)
        for (i in 1..VORTEX_STEPS) {
            val back = i / VORTEX_STEPS.toFloat()
            val angle = head - back * length
            val to = center + Offset(cos(angle), sin(angle)) * (ring * (middle + 0.07f * back * back))
            // Full at the head, clear at the tail. Light adds up where streams cross, the way the
            // app's glossy folds crest to white. Only the head is capped: a cap on every piece
            // would add up to a bead at each joint.
            drawLine(
                stream.color.copy(alpha = light * (1f - (i - 0.5f) / VORTEX_STEPS)), from, to,
                strokeWidth = thickness * stream.weight,
                cap = if (i == 1) StrokeCap.Round else StrokeCap.Butt,
                blendMode = BlendMode.Plus,
            )
            from = to
        }
    }
}
