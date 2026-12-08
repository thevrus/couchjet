package dev.couchjet.android

import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import kotlin.math.abs
import kotlin.math.sign

/** The [PadState] key of a physical controller. Always negative, whatever the device id (it can be -1). */
fun controllerKey(deviceId: Int): Long = deviceId - (1L shl 32)

/**
 * The button bit for a controller key, or 0 if it isn't one. Android names buttons by position:
 * A is the bottom one, so cross. AOSP's DualSense and DualShock 4 layouts
 * (Vendor_054c_Product_0ce6.kl, _09cc, _05c4) send square as BUTTON_X, triangle as BUTTON_Y,
 * Create/Share as BUTTON_SELECT, Options as BUTTON_START and PS as BUTTON_MODE. The touchpad
 * click is BUTTON_1 in the layouts for older kernels (_0ce6_fallback.kl, _05c4.kl).
 * L2 and R2 are left out: see [Gamepads.key].
 */
fun gamepadButton(keyCode: Int): UInt = when (keyCode) {
    KeyEvent.KEYCODE_BUTTON_A -> Btn.CROSS
    KeyEvent.KEYCODE_BUTTON_B -> Btn.CIRCLE
    KeyEvent.KEYCODE_BUTTON_X -> Btn.SQUARE
    KeyEvent.KEYCODE_BUTTON_Y -> Btn.TRIANGLE
    KeyEvent.KEYCODE_BUTTON_L1 -> Btn.L1
    KeyEvent.KEYCODE_BUTTON_R1 -> Btn.R1
    KeyEvent.KEYCODE_BUTTON_THUMBL -> Btn.L3
    KeyEvent.KEYCODE_BUTTON_THUMBR -> Btn.R3
    KeyEvent.KEYCODE_BUTTON_START -> Btn.OPTIONS
    KeyEvent.KEYCODE_BUTTON_SELECT -> Btn.CREATE
    KeyEvent.KEYCODE_BUTTON_MODE -> Btn.PS
    KeyEvent.KEYCODE_BUTTON_1 -> Btn.TOUCHPAD
    KeyEvent.KEYCODE_DPAD_UP -> Btn.UP
    KeyEvent.KEYCODE_DPAD_DOWN -> Btn.DOWN
    KeyEvent.KEYCODE_DPAD_LEFT -> Btn.LEFT
    KeyEvent.KEYCODE_DPAD_RIGHT -> Btn.RIGHT
    else -> 0u
}

/** The D-pad buttons for hat axis values, -1..1 with -1 left and up. */
fun hatButtons(x: Float, y: Float): UInt {
    var bits = 0u
    if (x < -0.5f) bits = bits or Btn.LEFT
    if (x > 0.5f) bits = bits or Btn.RIGHT
    if (y < -0.5f) bits = bits or Btn.UP
    if (y > 0.5f) bits = bits or Btn.DOWN
    return bits
}

/** 0 inside the device's [flat] range; from its edge the value grows from 0, so there is no jump. */
fun deadZone(value: Float, flat: Float): Float {
    val v = value.coerceIn(-1f, 1f)
    if (abs(v) <= flat) return 0f
    if (flat <= 0f || flat >= 1f) return v
    return sign(v) * (abs(v) - flat) / (1f - flat)
}

/** One reading of a controller's axes, dead zones applied. Sticks -1..1 with +y down, triggers 0..1. */
data class GamepadAxes(
    val leftX: Float = 0f,
    val leftY: Float = 0f,
    val rightX: Float = 0f,
    val rightY: Float = 0f,
    val l2: Float = 0f,
    val r2: Float = 0f,
    val hatX: Float = 0f,
    val hatY: Float = 0f,
) {
    companion object {
        val Rest = GamepadAxes()

        /** Reads a joystick [event], each axis with its own MotionRange flat as the dead zone. */
        fun of(event: MotionEvent): GamepadAxes {
            val device = event.device
            fun axis(a: Int) = deadZone(event.getAxisValue(a), device?.getMotionRange(a, event.source)?.flat ?: 0f)
            // Some drivers (hid-playstation) report flat 0, and a resting stick then reads a hair
            // off centre for ever: it would hold the pad and keep the screen awake. Sticks get a floor.
            fun stick(a: Int) = deadZone(event.getAxisValue(a), maxOf(device?.getMotionRange(a, event.source)?.flat ?: 0f, STICK_DEAD_ZONE))
            return GamepadAxes(
                leftX = stick(MotionEvent.AXIS_X),
                leftY = stick(MotionEvent.AXIS_Y),
                rightX = stick(MotionEvent.AXIS_Z),
                rightY = stick(MotionEvent.AXIS_RZ),
                // Pads with LTRIGGER also report it as BRAKE; some report only BRAKE and GAS.
                l2 = maxOf(axis(MotionEvent.AXIS_LTRIGGER), axis(MotionEvent.AXIS_BRAKE)),
                r2 = maxOf(axis(MotionEvent.AXIS_RTRIGGER), axis(MotionEvent.AXIS_GAS)),
                hatX = axis(MotionEvent.AXIS_HAT_X),
                hatY = axis(MotionEvent.AXIS_HAT_Y),
            )
        }
    }
}

/**
 * A game controller: buttons and two sticks, and not a virtual device. A TV's remote and its
 * voice-search and other helper devices can claim the gamepad source too, but none of them has
 * a stick. Home's controller row and the stream screen both count by this.
 */
fun isController(device: InputDevice?): Boolean =
    device != null && isController(
        virtual = device.isVirtual,
        sources = device.sources,
        stickX = device.getMotionRange(MotionEvent.AXIS_X, InputDevice.SOURCE_JOYSTICK) != null,
        stickY = device.getMotionRange(MotionEvent.AXIS_Y, InputDevice.SOURCE_JOYSTICK) != null,
    )

/** [isController] from the device's facts, so it can be checked without a device. */
fun isController(virtual: Boolean, sources: Int, stickX: Boolean, stickY: Boolean): Boolean =
    !virtual &&
        (sources and InputDevice.SOURCE_GAMEPAD == InputDevice.SOURCE_GAMEPAD ||
            sources and InputDevice.SOURCE_JOYSTICK == InputDevice.SOURCE_JOYSTICK) &&
        stickX && stickY

/** True if [device] has analog triggers, so its L2/R2 keys are left to the axes. */
fun hasAnalogTriggers(device: InputDevice?): Boolean = device != null && listOf(
    MotionEvent.AXIS_LTRIGGER, MotionEvent.AXIS_RTRIGGER, MotionEvent.AXIS_BRAKE, MotionEvent.AXIS_GAS,
).any { device.getMotionRange(it, InputDevice.SOURCE_JOYSTICK) != null }

/**
 * Physical controllers as holders of [pad], one per device. Main thread only.
 * [analogTriggers] says whether a device id has trigger axes.
 *
 * Create and Options go through [MenuButtons], which holds each press back a moment so that the
 * two together can open the stream stats without reaching the console. Call [tick] often (every
 * 50 ms or so) to let those waits run out; times are milliseconds on any steady clock.
 *
 * What reaches the console goes through the player's [ButtonMap] ([setMap]), in [push] and
 * nowhere else. [MenuButtons] sees the physical Create and Options, so their chord opens the
 * stats whatever they are remapped to.
 */
class Gamepads(private val pad: PadState, private val analogTriggers: (Int) -> Boolean) {
    /** [resets] is the pad's [PadState.resets] when this was made: a pad reset since then means start over. */
    private class Device(val resets: Int) {
        /** Every button but Create and Options, as the console is told. */
        var buttons = 0u
        var menu = MenuButtons()
        var l2Key = false
        var r2Key = false
        var axes = GamepadAxes.Rest
        /**
         * Physical buttons held when the map changed. Each stays silent until it is let go, so it
         * never fires under its new meaning, and nothing stays down under its old one.
         */
        var suppressed = 0u

        /** The physical buttons down, as [gamepadButton] bits. */
        val physical get() = buttons or menu.buttons or hatButtons(axes.hatX, axes.hatY)
    }

    private val devices = HashMap<Int, Device>()
    private var map = ButtonMap.Standard

    /**
     * From now on what each button sends in a game. Buttons held now are let go until released.
     * Create and Options start over with a fresh [MenuButtons]: one already sent, still in its
     * wait, or queued as a tap is dropped, and the new one ignores its release, so it counts
     * again only on its next press. A chord in progress is dropped the same way.
     */
    fun setMap(next: ButtonMap) {
        if (next == map) return
        map = next
        for (id in devices.keys.toList()) {
            val d = device(id)
            d.menu = MenuButtons()
            d.suppressed = d.physical
            push(id, d)
        }
    }

    /**
     * A controller key went down or up. Returns false for a key that isn't a pad button (Back
     * included), so the system still gets it. A [repeat] (Android repeats a held key's down) changes nothing.
     */
    fun key(deviceId: Int, keyCode: Int, down: Boolean, now: Long = nowMs(), repeat: Boolean = false): Boolean {
        val bit = gamepadButton(keyCode)
        val isTrigger = keyCode == KeyEvent.KEYCODE_BUTTON_L2 || keyCode == KeyEvent.KEYCODE_BUTTON_R2
        if (bit == 0u && !isTrigger) return false
        if (repeat) return true
        val d = device(deviceId)
        when {
            keyCode == KeyEvent.KEYCODE_BUTTON_L2 -> d.l2Key = down
            keyCode == KeyEvent.KEYCODE_BUTTON_R2 -> d.r2Key = down
            bit == Btn.CREATE || bit == Btn.OPTIONS -> if (down) d.menu.down(bit, now) else d.menu.up(bit, now)
            down -> d.buttons = d.buttons or bit
            else -> d.buttons = d.buttons and bit.inv()
        }
        push(deviceId, d)
        return true
    }

    /**
     * Sends the Create and Options presses whose wait is over and ends the quick taps. Returns true
     * when a controller has held both for [MenuButtons.HOLD_MS] without sending either: open the stats.
     */
    fun tick(now: Long = nowMs()): Boolean {
        var openStats = false
        for (id in devices.keys.toList()) {
            val d = device(id)
            val before = d.menu.buttons
            if (d.menu.tick(now)) openStats = true
            if (d.menu.buttons != before) push(id, d)
        }
        return openStats
    }

    /** Returns true when the reading differs from the last one: jitter inside the dead zones doesn't. */
    fun motion(deviceId: Int, axes: GamepadAxes): Boolean {
        val d = device(deviceId)
        if (d.axes == axes) return false
        d.axes = axes
        push(deviceId, d)
        return true
    }

    /** The controller is gone: everything it held comes up. */
    fun remove(deviceId: Int) {
        devices.remove(deviceId)
        pad.release(controllerKey(deviceId))
    }

    /**
     * The pad was reset since this controller last saw it (pause, lost focus, the stats opening,
     * stream end): a key that came up meanwhile went elsewhere, and a press still waiting must not
     * go out now. So start over rather than keep anything pressed.
     */
    private fun device(id: Int): Device {
        val d = devices[id]
        if (d != null && d.resets == pad.resets) return d
        return Device(pad.resets).also { devices[id] = it }
    }

    private fun push(id: Int, d: Device) {
        val a = d.axes
        val analog = analogTriggers(id)
        val physical = d.physical
        d.suppressed = d.suppressed and physical
        val mapped = map.apply(physical and d.suppressed.inv())
        val buttons = mapped.buttons
        // A DualSense sends L2 as a key too once pressed partway; the axis says how far.
        // A button remapped to a trigger pulls it all the way.
        val l2 = if (mapped.l2) 255 else pull(analog, a.l2, d.l2Key)
        val r2 = if (mapped.r2) 255 else pull(analog, a.r2, d.r2Key)
        // A stick at rest holds nothing, so it never pulls a touch stick back to the centre.
        val left = if (a.leftX == 0f && a.leftY == 0f) null else StickValue(a.leftX, a.leftY)
        val right = if (a.rightX == 0f && a.rightY == 0f) null else StickValue(a.rightX, a.rightY)
        val key = controllerKey(id)
        if (buttons == 0u && l2 == 0 && r2 == 0 && left == null && right == null) pad.release(key)
        else pad.hold(key, buttons, l2, r2, left, right)
    }

    /** A trigger's value: from its axis when the device has one, else all or nothing from its key. */
    private fun pull(analog: Boolean, axis: Float, key: Boolean) =
        if (analog) (axis.coerceIn(0f, 1f) * 255f).toInt() else if (key) 255 else 0

    private companion object {
        fun nowMs() = System.nanoTime() / 1_000_000
    }
}

/** Where a controller's rumble plays. */
enum class RumbleOut { Pad, Body, Nowhere }

/**
 * A pad's own motors first. A handheld's built-in controls ([external] false) often have none of
 * their own: the motors are the device's, so the rumble goes to the body. A connected pad
 * without motors stays still: the phone it's clipped to shaking would be a surprise.
 */
fun rumbleOut(padMotors: Int, external: Boolean): RumbleOut = when {
    padMotors > 0 -> RumbleOut.Pad
    !external -> RumbleOut.Body
    else -> RumbleOut.Nowhere
}

/** The controller Home names: one the player connected, before a handheld's built-in controls. */
fun <T> shownPad(pads: List<T>, external: (T) -> Boolean): T? = pads.firstOrNull(external) ?: pads.firstOrNull()
