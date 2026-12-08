package dev.couchjet.android

import android.content.SharedPreferences

/**
 * A physical controller button that can be remapped, by where it sits on the pad. [bit] is what
 * [gamepadButton] (or [hatButtons]) reports for it, which is also what it sends with no remap.
 * The saved names match the Apple apps' ("pad.a", "pad.menu"): [Menu] is Options on a DualSense
 * (Android's BUTTON_START), [View] is Create (BUTTON_SELECT).
 *
 * PS (BUTTON_MODE) is left out, as on the Mac: it stays the way home. So are L2 and R2, which
 * are analog and reach the console as they are.
 */
enum class PadButton(val saved: String, val bit: UInt, val title: String) {
    A("a", Btn.CROSS, "Cross (bottom)"),
    B("b", Btn.CIRCLE, "Circle (right)"),
    X("x", Btn.SQUARE, "Square (left)"),
    Y("y", Btn.TRIANGLE, "Triangle (top)"),
    Up("up", Btn.UP, "D-pad up"),
    Down("down", Btn.DOWN, "D-pad down"),
    Left("left", Btn.LEFT, "D-pad left"),
    Right("right", Btn.RIGHT, "D-pad right"),
    L1("l1", Btn.L1, "L1 (LB)"),
    R1("r1", Btn.R1, "R1 (RB)"),
    L3("l3", Btn.L3, "L3 (press left stick)"),
    R3("r3", Btn.R3, "R3 (press right stick)"),
    Menu("menu", Btn.OPTIONS, "Options (Menu)"),
    View("options", Btn.CREATE, "Create (View)"),
    Touchpad("touchpad", Btn.TOUCHPAD, "Touchpad press");

    companion object {
        /** Every remappable bit; anything else a pad reports (PS) passes through as it is. */
        val mask: UInt = entries.fold(0u) { m, b -> m or b.bit }

        fun of(saved: String) = entries.firstOrNull { it.saved == saved }
    }
}

/** What a button can send to the console: a button, a trigger pulled all the way, or nothing. */
enum class PSButton(val saved: String, val bit: UInt, val title: String) {
    Cross("cross", Btn.CROSS, "Cross"),
    Circle("circle", Btn.CIRCLE, "Circle"),
    Square("square", Btn.SQUARE, "Square"),
    Triangle("triangle", Btn.TRIANGLE, "Triangle"),
    Up("up", Btn.UP, "D-pad up"),
    Down("down", Btn.DOWN, "D-pad down"),
    Left("left", Btn.LEFT, "D-pad left"),
    Right("right", Btn.RIGHT, "D-pad right"),
    L1("l1", Btn.L1, "L1"),
    R1("r1", Btn.R1, "R1"),
    L2("l2", 0u, "L2"),
    R2("r2", 0u, "R2"),
    L3("l3", Btn.L3, "L3 (press left stick)"),
    R3("r3", Btn.R3, "R3 (press right stick)"),
    Options("options", Btn.OPTIONS, "Options"),
    Create("create", Btn.CREATE, "Create"),
    Touchpad("touchpad", Btn.TOUCHPAD, "Touchpad press"),
    PS("ps", Btn.PS, "PS button"),
    Off("off", 0u, "Nothing");

    companion object {
        fun of(saved: String) = entries.firstOrNull { it.saved == saved }

        private val standards = PadButton.entries.map { b -> entries.first { it.bit == b.bit } }

        /** What [button] sends with no remap. */
        fun standard(button: PadButton) = standards[button.ordinal]
    }
}

/** What a set of held buttons sends: the console's button bits, and each trigger pulled all the way or not. */
data class Mapped(val buttons: UInt, val l2: Boolean = false, val r2: Boolean = false)

/**
 * What each physical button sends to the console in a game: the layer between the controller
 * and the console. A plain value; [Gamepads] applies it in one place, and only for what reaches
 * the console, so the stream readout, Create+Options held ([MenuButtons]) and Couchjet's own
 * screens always see the physical buttons.
 *
 * It keeps only what differs from the standard layout, so the empty map changes nothing.
 */
class ButtonMap private constructor(private val changes: Map<PadButton, PSButton>) {
    /** Each button's target by [PadButton.ordinal]: [apply] runs on every controller event. */
    private val targets = PadButton.entries.map { changes[it] ?: PSButton.standard(it) }

    operator fun get(button: PadButton): PSButton = targets[button.ordinal]

    /** This map with [button] sending [target]; picking its standard target drops the change. */
    fun with(button: PadButton, target: PSButton): ButtonMap {
        val next = changes.toMutableMap()
        if (target == PSButton.standard(button)) next.remove(button) else next[button] = target
        return ButtonMap(next)
    }

    val isStandard: Boolean get() = changes.isEmpty()

    /** True when A, B, X and Y send Circle, Cross, Triangle and Square: A on the right, as on Nintendo pads. */
    val isNintendoSwapped: Boolean get() = NINTENDO.all { (button, target) -> this[button] == target }

    /** This map with the Nintendo swap on or off (the four buttons back to standard). Other remaps stay. */
    fun nintendoSwapped(on: Boolean): ButtonMap =
        NINTENDO.entries.fold(this) { map, (button, target) -> map.with(button, if (on) target else PSButton.standard(button)) }

    /** What the physical [held] bits send. Bits that aren't a [PadButton] (PS) pass through. */
    fun apply(held: UInt): Mapped {
        if (isStandard) return Mapped(held)
        var buttons = held and PadButton.mask.inv()
        var l2 = false
        var r2 = false
        for (b in PadButton.entries) {
            if (held and b.bit == 0u) continue
            when (val target = this[b]) {
                PSButton.L2 -> l2 = true
                PSButton.R2 -> r2 = true
                else -> buttons = buttons or target.bit
            }
        }
        return Mapped(buttons, l2, r2)
    }

    /**
     * Writes the map as one preference per changed button, [PREFIX] + "pad.a" = "circle",
     * replacing what was saved for the buttons this version knows. Entries [load] skips (a newer
     * button or source) are kept for the version that reads them. The standard map saves as nothing.
     */
    fun save(prefs: SharedPreferences) {
        val edit = prefs.edit()
        for (button in PadButton.entries) {
            val target = changes[button]
            if (target == null) edit.remove(key(button)) else edit.putString(key(button), target.saved)
        }
        edit.apply()
    }

    override fun equals(other: Any?) = other is ButtonMap && other.changes == changes
    override fun hashCode() = changes.hashCode()
    override fun toString() = "ButtonMap($changes)"

    companion object {
        const val PREFIX = "controls.buttons."

        private val NINTENDO = mapOf(
            PadButton.A to PSButton.Circle,
            PadButton.B to PSButton.Cross,
            PadButton.X to PSButton.Triangle,
            PadButton.Y to PSButton.Square,
        )

        val Standard = ButtonMap(emptyMap())

        /**
         * The saved map. An entry this version can't read (another source, a newer button, a
         * value that isn't a string) is skipped; the rest still loads.
         */
        fun load(prefs: SharedPreferences): ButtonMap {
            val all = prefs.all
            val changes = PadButton.entries.mapNotNull { button ->
                val target = (all[key(button)] as? String)?.let(PSButton::of)
                if (target == null || target == PSButton.standard(button)) null else button to target
            }
            return ButtonMap(changes.toMap())
        }

        private fun key(button: PadButton) = "${PREFIX}pad.${button.saved}"
    }
}
