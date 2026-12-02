package dev.couchjet.android

import android.content.Context
import android.content.pm.ApplicationInfo
import android.hardware.BatteryState
import android.hardware.input.InputManager
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.CombinedVibration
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
import androidx.compose.animation.scaleOut
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material3.CircularProgressIndicator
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
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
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
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import uniffi.rp_ffi.EngineConfig
import uniffi.rp_ffi.EngineEvent
import uniffi.rp_ffi.EngineEvents
import uniffi.rp_ffi.EngineFailure
import uniffi.rp_ffi.EngineRemoteConfig
import uniffi.rp_ffi.EngineStream
import uniffi.rp_ffi.FfiException
import uniffi.rp_ffi.consoleKeys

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

    /** The stream readout is up. While it is, nothing reaches the console: the pad's keys and sticks drive the readout instead. */
    private var statsOpen by mutableStateOf(false)
    private var statsByKeys = false
    /** The pad's charge, read when the readout opens. */
    private var controllerCharge by mutableStateOf<String?>(null)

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

    /** The On-screen controls setting, read when the screen opens. */
    private var touchOn = true

    private val deviceListener = object : InputManager.InputDeviceListener {
        override fun onInputDeviceAdded(deviceId: Int) {
            if (isController(InputDevice.getDevice(deviceId)) && controllers.add(deviceId)) controlsVisible = false
        }

        override fun onInputDeviceRemoved(deviceId: Int) {
            gamepads.remove(deviceId)
            if (rumbleDevice == deviceId) rumbleDevice = null
            if (rumbling == deviceId) rumbling = null
            if (controllers.remove(deviceId) && controllers.isEmpty()) controlsVisible = true
        }

        override fun onInputDeviceChanged(deviceId: Int) {}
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
        }
        if (controllers.isNotEmpty()) controlsVisible = false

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
                    statsOpen = false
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

    /** Shows the readout over the game and lets go of the console's controls. */
    private fun openStats(byKeys: Boolean = false) {
        if (phase !is Phase.Streaming) return
        statsByKeys = byKeys
        pad.reset()
        controllerCharge = controllers.firstNotNullOfOrNull { InputDevice.getDevice(it)?.chargeText() }
        statsOpen = true
    }

    /** The connected pad's charge as the readout words it; null when it can't say (Android 11, or no reading). */
    private fun InputDevice.chargeText(): String? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S || !batteryState.isPresent) return null
        val level = batteryState.capacity.takeIf { !it.isNaN() && it >= 0f }
        return when {
            batteryState.status == BatteryState.STATUS_CHARGING -> "Charging"
            level == null -> null
            else -> "Battery ${(level * 100).toInt()}%"
        }
    }

    private fun send() {
        stream?.setController(pad.toController())
    }

    private fun startStream(holder: SurfaceHolder, address: String, hostId: String?, name: String, keysDir: String) {
        stopStream()
        stats = StreamStats()
        val remote = internetId
        // Over the internet needs no keys of this device's: the console hands them out in the session.
        val keys = if (remote != null) null else consoleKeys(keysDir, hostId, name)
        if (remote == null && keys == null) {
            phase = Phase.Failed("Needs setup", "Set up $consoleName first: go back and choose Set Up on its page.", canRetry = false)
            return
        }
        val ptr = NativeWindow.fromSurface(holder.surface)
        if (ptr == 0L) {
            phase = Phase.Failed("Couldn’t connect", "Couldn't open the screen for the picture.")
            return
        }
        lastInput = SystemClock.elapsedRealtime()
        val gen = ++generation
        // Settings are read once per stream; a change in Settings applies to the next one.
        val settings = AppSettings.of(this)
        val metrics = resources.displayMetrics
        val picture = settings.picture(
            fitRows(metrics.widthPixels, metrics.heightPixels),
            displayHdr = runCatching { display?.isHdr == true }.getOrDefault(false),
        )
        rumbleOn = settings.haptics
        gamepads.setMap(settings.buttonMap)
        NativeWindow.smootherMotion(settings.smootherMotion)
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
        try {
            // start() owns the window reference from here on, also when it throws.
            val started = if (remoteConfig != null) EngineStream.startRemote(remoteConfig, events, ptr.toULong())
            else EngineStream.start(lanConfig!!, events, ptr.toULong())
            stream = started.also {
                it.setAudioMuted(settings.muted)
                it.setAudioVolume(settings.volume)
                // Off: the engine sends haptics as Rumble events (zeroed by rumble()) instead of
                // playing them on a USB DualSense's actuators itself.
                it.setHapticsEnabled(settings.haptics)
            }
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
            phase = Phase.Failed("Couldn’t connect", "Couldn't start the stream.")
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
        pad.reset()
        rumble(0f, 0f)
        s.stop()
        s.destroy()
        holdWifi(false)
    }

    private fun handle(event: EngineEvent) {
        when (event) {
            EngineEvent.Waking -> phase = Phase.Connecting(waking = true, resting = resting)
            // After Waking, Connecting means the console is up: the screen stops saying "Waking up…".
            EngineEvent.Connecting -> {
                // From any other phase (a reconnect, waking, the internet steps), not over itself.
                val now = phase as? Phase.Connecting
                if (now == null || now.waking || now.reaching != null) phase = Phase.Connecting(waking = false, resting = resting)
            }
            EngineEvent.Reconnecting -> {
                phase = Phase.Reconnecting
                statsOpen = false
                stats = StreamStats()
                rumble(0f, 0f) // the console may not get to send a stop
            }
            is EngineEvent.Streaming -> {
                if (phase !is Phase.Streaming) Library.markPlayed(this, consoleId)
                phase = Phase.Streaming
                resting = false
                passcodeWrong = null
            }
            is EngineEvent.PasscodeNeeded -> passcodeWrong = event.wrong
            is EngineEvent.Diagnostics -> {} // logged in onEvent
            is EngineEvent.Ended -> {
                passcodeWrong = null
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
            is EngineEvent.Stats -> stats = StreamStats.of(event.stats)
            is EngineEvent.NetCheck, is EngineEvent.Triggers -> {}
            // Over the internet: PSN is asked for the console, then a way to it is found.
            EngineEvent.AskingPsn -> phase = Phase.Connecting(waking = false, resting = false, reaching = Reaching.AskingPsn)
            EngineEvent.FindingPath -> phase = Phase.Connecting(waking = false, resting = false, reaching = Reaching.FindingPath)
            // The route isn't shown on Android yet; the report keeps it.
            is EngineEvent.PathFound -> {}
        }
    }

    /** Runs the controller's motors at these levels, 0..1, until the next call. */
    private fun rumble(requestedLow: Float, requestedHigh: Float) {
        // Vibration off in Settings: the motors stay still.
        val low = if (rumbleOn) requestedLow else 0f
        val high = if (rumbleOn) requestedHigh else 0f
        val target = rumbleDevice
        rumbling?.takeIf { it != target }?.let { motors(it, 0f, 0f) }
        rumbling = null
        if (target != null && motors(target, low, high) && (low > 0f || high > 0f)) rumbling = target
    }

    /** [low] is the large motor, [high] the small one. False if the device has no vibrator. */
    private fun motors(deviceId: Int, low: Float, high: Float): Boolean {
        val device = InputDevice.getDevice(deviceId) ?: return false
        val on = low > 0f || high > 0f
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val manager = device.vibratorManager
                val ids = manager.vibratorIds.sorted()
                when {
                    ids.isEmpty() -> return false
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
                if (!vibrator.hasVibrator()) return false
                if (on) vibrator.vibrate(steady(maxOf(low, high))) else vibrator.cancel()
            }
        } catch (e: RuntimeException) {
            // A controller that drops out mid-call must not take the stream with it.
            Log.w(TAG, "rumble failed", e)
            return false
        }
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
                else "Couldn't reach your PlayStation. Check that it is on and on the same network."
            EngineFailure.CannotWake -> "Couldn't wake your PlayStation. Turn it on and try again."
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
                if (live) {
                    if (touchOn) {
                        TouchControls(pad, controlsVisible, onVisibleChange = { controlsVisible = it }, onEnd = end, onStats = { openStats() })
                    } else {
                        EndOnTap(end) { openStats() }
                    }
                }
                if (statsOpen && phase is Phase.Streaming) StreamReadout(consoleName, stats, controllerCharge, statsByKeys, onClose = { statsOpen = false })
                AnimatedVisibility(phase is Phase.Reconnecting, enter = fadeIn(), exit = fadeOut()) { Reconnecting() }
                // The connecting screen opens onto the game: it swells a little and fades out.
                // The last connecting state is kept for the fade, so its words and light don't change mid-exit.
                (phase as? Phase.Connecting)?.let { lastConnecting = it }
                AnimatedVisibility(
                    phase is Phase.Connecting,
                    enter = fadeIn(),
                    exit = fadeOut(tween(450, easing = Strong)) + scaleOut(tween(450, easing = Strong), targetScale = 1.08f),
                ) {
                    Connecting(lastConnecting, active = phase is Phase.Connecting)
                }
                (phase as? Phase.Failed)?.let { f ->
                    MessageScreen(
                        mood = Mood.Offline,
                        key = consoleId,
                        title = f.title,
                        message = f.message,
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
            if (shown) {
                Row(
                    Modifier.align(Alignment.TopEnd).windowInsetsPadding(Layout.safe).padding(16.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    GlassButton("Stats", onClick = { shown = false; onStats() }, modifier = Modifier.semantics { contentDescription = "Stream stats" })
                    GlassButton("End", onClick = onEnd, modifier = Modifier.semantics { contentDescription = "End stream" })
                }
            }
        }
    }

    @Composable
    private fun Connecting(state: Phase.Connecting, active: Boolean) {
        Backdrop(if (state.resting) Mood.Rest else Mood.Standby, consoleId, quiet = true) {
            // While connecting it takes every touch, so nothing reaches the controls under it;
            // while it fades onto the game, touches go through.
            Column(
                Modifier.fillMaxSize()
                    .then(if (active) Modifier.pointerInput(Unit) { awaitPointerEventScope { while (true) awaitPointerEvent() } } else Modifier)
                    .padding(Layout.gutter),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.Center,
            ) {
                Text(consoleName, style = Type.screen, color = Tone.primary, maxLines = 1)
                Text(
                    when {
                        state.waking -> "Waking up…"
                        state.reaching == Reaching.AskingPsn -> "Asking PlayStation Network…"
                        state.reaching == Reaching.FindingPath -> "Finding a path…"
                        else -> "Connecting…"
                    },
                    style = Type.status, color = Tone.secondary, modifier = Modifier.padding(top = 4.dp),
                )
                CircularProgressIndicator(Modifier.padding(top = 24.dp).size(20.dp), color = Tone.primary, strokeWidth = 2.dp)
                GlassButton("Cancel", enabled = active, onClick = {
                    stopStream()
                    finish()
                }, modifier = Modifier.padding(top = 28.dp))
            }
        }
    }

    @Composable
    private fun Reconnecting() {
        Box(Modifier.fillMaxSize().background(Color.Black.copy(alpha = 0.55f)), contentAlignment = Alignment.Center) {
            Column(
                Modifier.glass(RoundedCornerShape(20.dp)).padding(horizontal = 28.dp, vertical = 20.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                CircularProgressIndicator(Modifier.size(20.dp), color = Tone.primary, strokeWidth = 2.dp)
                Text("Reconnecting…", style = Type.status, color = Tone.primary, modifier = Modifier.padding(top = 14.dp))
            }
        }
    }

    @Composable
    private fun PasscodeDialog(wrong: Boolean) {
        var code by remember(wrong) { mutableStateOf("") }
        AlertDialog(
            onDismissRequest = {},
            containerColor = Tone.raised,
            shape = RoundedCornerShape(24.dp),
            title = { Text("Enter your PlayStation passcode") },
            text = {
                OutlinedTextField(
                    value = code,
                    onValueChange = { v -> code = v.filter { it in '0'..'9' }.take(4) },
                    singleLine = true,
                    isError = wrong,
                    supportingText = if (wrong) ({ Text("Wrong passcode") }) else null,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword),
                )
            },
            confirmButton = {
                TextButton(
                    enabled = code.length == 4,
                    onClick = {
                        try {
                            stream?.submitPasscode(code)
                            passcodeWrong = null
                        } catch (e: FfiException) {
                            Log.w(TAG, "passcode refused")
                        }
                    },
                ) { Text("OK", color = if (code.length == 4) Tone.primary else Tone.secondary) }
            },
            dismissButton = { TextButton(onClick = { stream?.stop() }) { Text("Cancel", color = Tone.secondary) } },
        )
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
        private const val SONY_VENDOR_ID = 0x054c

        /** The pad keys that move or press in the open readout; every other pad key is swallowed. */
        private val READOUT_KEYS = setOf(
            KeyEvent.KEYCODE_BUTTON_A, KeyEvent.KEYCODE_BUTTON_B, KeyEvent.KEYCODE_BACK,
            KeyEvent.KEYCODE_DPAD_CENTER, KeyEvent.KEYCODE_ENTER,
            KeyEvent.KEYCODE_DPAD_UP, KeyEvent.KEYCODE_DPAD_DOWN, KeyEvent.KEYCODE_DPAD_LEFT, KeyEvent.KEYCODE_DPAD_RIGHT,
        )
    }
}
