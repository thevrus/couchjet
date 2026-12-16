package dev.couchjet.android

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.setValue
import kotlin.math.abs
import kotlin.math.atan2
import kotlin.math.hypot
import kotlin.math.roundToInt
import uniffi.rp_ffi.EngineButton
import uniffi.rp_ffi.EngineController
import uniffi.rp_ffi.buttonBit

/**
 * Button bits of `EngineController.buttons`: rp-proto's wire bits, in `Button::ALL` order.
 * The generated `EngineButton` enum is declared in that same order, so a bit is its ordinal;
 * `buttonBit` in rp-ffi is the same rule on the Rust side. Not the FFI call itself: these are
 * read by JVM unit tests, which have no native library to call it in.
 */
object Btn {
    val CROSS = bit(EngineButton.CROSS)
    val CIRCLE = bit(EngineButton.CIRCLE)
    val SQUARE = bit(EngineButton.SQUARE)
    val TRIANGLE = bit(EngineButton.TRIANGLE)
    val LEFT = bit(EngineButton.LEFT)
    val RIGHT = bit(EngineButton.RIGHT)
    val UP = bit(EngineButton.UP)
    val DOWN = bit(EngineButton.DOWN)
    val L1 = bit(EngineButton.L1)
    val R1 = bit(EngineButton.R1)
    val L3 = bit(EngineButton.L3)
    val R3 = bit(EngineButton.R3)
    val OPTIONS = bit(EngineButton.OPTIONS)
    val CREATE = bit(EngineButton.CREATE)
    val TOUCHPAD = bit(EngineButton.TOUCHPAD)
    val PS = bit(EngineButton.PS)

    private fun bit(button: EngineButton): UInt = 1u shl button.ordinal
}

/** A stick position, -1..1 per axis, with +y down as on screen. */
data class StickValue(val x: Float, val y: Float) {
    companion object {
        val Centre = StickValue(0f, 0f)
    }
}

/** The part of a stick's travel, from the centre, that reads as "not touched". */
const val STICK_DEAD_ZONE = 0.08f

/**
 * Turns a thumb offset from the stick's centre into a stick value. [travel] is the offset that
 * means full deflection, in the same unit as [dx] and [dy]. Inside the dead zone the stick is
 * centred; from its edge the value grows from 0, so there is no jump; past [travel] it stays at 1.
 */
fun stickValue(dx: Float, dy: Float, travel: Float, deadZone: Float = STICK_DEAD_ZONE): StickValue {
    val length = hypot(dx, dy)
    if (travel <= 0f || length <= travel * deadZone) return StickValue.Centre
    val pushed = ((length / travel).coerceAtMost(1f) - deadZone) / (1f - deadZone)
    return StickValue(dx / length * pushed, dy / length * pushed)
}

/**
 * The D-pad buttons for a finger at ([dx], [dy]) from the pad's centre, +y down. Nothing inside
 * [dead]. A straight direction owns 60 degrees and a diagonal 30, so a thumb that is a little off
 * still gets the one direction it meant.
 */
fun dpadButtons(dx: Float, dy: Float, dead: Float): UInt {
    if (hypot(dx, dy) < dead) return 0u
    val degrees = Math.toDegrees(atan2(dy, dx).toDouble())
    val quarter = (degrees / 90).roundToInt()
    val off = degrees - quarter * 90
    val main = DPAD_CLOCKWISE[Math.floorMod(quarter, 4)]
    if (abs(off) <= 30) return main
    return main or DPAD_CLOCKWISE[Math.floorMod(quarter + if (off > 0) 1 else -1, 4)]
}

/** From "right", clockwise on screen. */
private val DPAD_CLOCKWISE = listOf(Btn.RIGHT, Btn.DOWN, Btn.LEFT, Btn.UP)

/**
 * The whole pad. It keeps what each finger holds, and the pad is everything the fingers on the
 * glass hold together. So when a finger goes away, by lifting or because the system took it,
 * [release] is all it takes and nothing can stay pressed.
 *
 * A physical controller is one more holder, under a negative key ([controllerKey]); touch pointer
 * ids start at 0. So touch and controller work at once and each lets go of only its own buttons.
 *
 * Main thread only. [onChange] runs after every real change so the owner can send the full state.
 */
class PadState(private val onChange: () -> Unit) {
    private data class Hold(val buttons: UInt, val l2: Int, val r2: Int, val left: StickValue?, val right: StickValue?)

    /** What the console sees: all the holds together. */
    private data class Pad(val buttons: UInt, val l2: Int, val r2: Int, val left: StickValue, val right: StickValue)

    private val holds = LinkedHashMap<Long, Hold>()
    private var pad = Released

    /**
     * Goes up on every [reset]. The controls restart their touch tracking when it changes, so a
     * control never keeps drawing a press that the pad has let go of.
     */
    var epoch by mutableIntStateOf(0)
        private set

    /**
     * Goes up on every [reset] and nothing else, so a holder that keeps state of its own (a
     * controller's waiting press) can tell the pad let go of it.
     */
    var resets = 0
        private set

    /** True while anything is held, so the owner keeps resending. */
    val active: Boolean
        get() = pad != Released

    /** Sets everything the finger [pointer] holds from now on, replacing what it held before. */
    fun hold(
        pointer: Long,
        buttons: UInt = 0u,
        l2: Int = 0,
        r2: Int = 0,
        left: StickValue? = null,
        right: StickValue? = null,
    ) {
        holds[pointer] = Hold(buttons, l2.coerceIn(0, 255), r2.coerceIn(0, 255), left, right)
        update()
    }

    /** The finger is gone: its buttons come up and its stick goes back to the centre. */
    fun release(pointer: Long) {
        if (holds.remove(pointer) != null) update()
    }

    /** Lets go of everything, e.g. when the app pauses, the window loses focus or the stream ends. */
    fun reset() {
        epoch++
        resets++
        if (holds.isNotEmpty()) {
            holds.clear()
            update()
        }
    }

    /** Lets go of what the fingers hold and keeps the controllers' holds, e.g. when the touch controls hide. */
    fun releaseTouches() {
        epoch++
        if (holds.keys.removeAll { it >= 0 }) update()
    }

    /** True while [pointer] holds something; false after its release or a [reset]. */
    fun isHeld(pointer: Long) = pointer in holds

    private fun update() {
        var buttons = 0u
        var l2 = 0
        var r2 = 0
        var left = StickValue.Centre
        var right = StickValue.Centre
        for (h in holds.values) {
            buttons = buttons or h.buttons
            l2 = maxOf(l2, h.l2)
            r2 = maxOf(r2, h.r2)
            h.left?.let { left = it }
            h.right?.let { right = it }
        }
        val next = Pad(buttons, l2, r2, left, right)
        if (next != pad) {
            pad = next
            onChange()
        }
    }

    fun toController() = EngineController(
        buttons = pad.buttons,
        leftX = axis(pad.left.x),
        // The engine has +y up; the screen has +y down.
        leftY = axis(-pad.left.y),
        rightX = axis(pad.right.x),
        rightY = axis(-pad.right.y),
        l2 = pad.l2.toUByte(),
        r2 = pad.r2.toUByte(),
        gyro = emptyList(),
        accel = emptyList(),
        touches = emptyList(),
    )

    private fun axis(v: Float): Short = (v.coerceIn(-1f, 1f) * 32767f).toInt().toShort()

    private companion object {
        val Released = Pad(0u, 0, 0, StickValue.Centre, StickValue.Centre)
    }
}
