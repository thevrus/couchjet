package dev.couchjet.android

import uniffi.rp_ffi.EnginePicture
import uniffi.rp_ffi.pictureFor

import android.content.Context
import android.content.SharedPreferences

/** The most rows a console streams. A PS5 Pro refuses 1440p, so 1080 is the cap (as on the Apple apps). */
const val FULL_HD_ROWS = 1080

/** The Picture setting. Automatic fits the picture to the screen. */
enum class Quality(val title: String) {
    Auto("Automatic"),
    Sharp("Sharpest"),
    Balanced("Balanced"),
    Light("Smoothest on slow Wi-Fi");

    /** Rows to ask for. Sharpest and Balanced both ask for the most and differ only in [highQuality]. */
    fun rows(fit: Int): Int = when (this) {
        Auto -> fit
        Sharp, Balanced -> FULL_HD_ROWS
        Light -> 540
    }

    /** The engine's higher bitrate at 1080p. */
    val highQuality: Boolean get() = this == Sharp
}

/**
 * Smallest stream size that covers the 16:9 picture the screen shows, in pixels. Downscaling looks
 * better than upscaling. The picture is as large as fits, so a phone's long edge sets it.
 */
fun fitRows(widthPx: Int, heightPx: Int): Int {
    val long = maxOf(widthPx, heightPx)
    val short = minOf(widthPx, heightPx)
    val pictureWidth = minOf(long, short * 16 / 9)
    // The rows to cover; the engine's picture ladder turns this into a stream size.
    return pictureWidth * 9 / 16
}

/**
 * The app's settings, in the shared "couchjet" preferences. The button symbols live under the key
 * TouchControls already uses ([GLYPHS_KEY]), so the picker there and the one in Settings agree.
 * StreamActivity reads everything once, when a stream starts.
 */
class AppSettings(
    private val prefs: SharedPreferences,
    private val tv: Boolean = false,
    /** This app build on this OS build: a GPU driver changes with either. */
    private val device: String = "",
) {
    var quality: Quality
        get() = Quality.entries.firstOrNull { it.name == prefs.getString(QUALITY, null) } ?: Quality.Auto
        set(v) = prefs.edit().putString(QUALITY, v.name).apply()

    /** 60 or 30. */
    var frameRate: Int
        get() = if (prefs.getInt(FRAME_RATE, 60) == 30) 30 else 60
        set(v) = prefs.edit().putInt(FRAME_RATE, if (v == 30) 30 else 60).apply()

    /** Only asked for when the screen shows HDR. Off until an HDR stream is proven on a phone. */
    var hdr: Boolean
        get() = prefs.getBoolean(HDR, false)
        set(v) = prefs.edit().putBoolean(HDR, v).apply()

    /**
     * Shows a 30 fps game at 60 with made-up frames in between. Off by default on phones: it adds
     * delay. On by default on a TV: frames then go through OpenGL, and the decoder's own path into
     * the window lost a quarter of a 60 fps stream on a Shield (75% shown against 99%, 2026-12-08).
     */
    var smootherMotion: Boolean
        get() = prefs.getBoolean(SMOOTHER_MOTION, tv)
        set(v) = prefs.edit().putBoolean(SMOOTHER_MOTION, v).apply()

    /** Enlarges the picture on the GPU when the screen is larger than the stream. Off by default: it is in beta. */
    var sharperPicture: Boolean
        get() = prefs.getBoolean(SHARPER_PICTURE, false)
        set(v) = prefs.edit().putBoolean(SHARPER_PICTURE, v).apply()

    /** Sharper picture ran too slowly on this app and OS build, so it stays off until either changes. */
    val sharperPictureTooSlow: Boolean
        get() = prefs.getString(SHARPER_TOO_SLOW, null) == device

    fun markSharperPictureTooSlow() = prefs.edit().putString(SHARPER_TOO_SLOW, device).apply()

    /** What the engine is told when a stream starts. */
    val sharperPictureOn: Boolean get() = sharperPicture && !sharperPictureTooSlow

    var haptics: Boolean
        get() = prefs.getBoolean(HAPTICS, true)
        set(v) = prefs.edit().putBoolean(HAPTICS, v).apply()

    /** How hard the controller shakes when [haptics] is on. Strong, the full level, until changed. */
    var vibrationStrength: VibrationStrength
        get() = VibrationStrength.entries.firstOrNull { it.name == prefs.getString(VIBRATION_STRENGTH, null) } ?: VibrationStrength.Strong
        set(v) = prefs.edit().putString(VIBRATION_STRENGTH, v.name).apply()

    /** Always off on a TV: there is no touchscreen to put them on. */
    var touchControls: Boolean
        get() = !tv && prefs.getBoolean(TOUCH_CONTROLS, true)
        set(v) = prefs.edit().putBoolean(TOUCH_CONTROLS, v).apply()

    /** What each controller button sends in a game; saved under [ButtonMap.PREFIX]. */
    var buttonMap: ButtonMap
        get() = ButtonMap.load(prefs)
        set(v) = v.save(prefs)

    var glyphs: Glyphs
        get() = if (prefs.getString(GLYPHS_KEY, null) == Glyphs.Xbox.name) Glyphs.Xbox else Glyphs.PlayStation
        set(v) = prefs.edit().putString(GLYPHS_KEY, v.name).apply()

    /** Game volume, 0..1. */
    var volume: Float
        get() = prefs.getFloat(VOLUME, 1f).takeUnless { it.isNaN() }?.coerceIn(0f, 1f) ?: 1f
        set(v) = prefs.edit().putFloat(VOLUME, v.coerceIn(0f, 1f)).apply()

    var muted: Boolean
        get() = prefs.getBoolean(MUTED, false)
        set(v) = prefs.edit().putBoolean(MUTED, v).apply()

    var updateMode: UpdateMode
        get() = UpdateMode.entries.firstOrNull { it.name == prefs.getString(UPDATE_MODE, null) } ?: UpdateMode.Ask
        set(v) = prefs.edit().putString(UPDATE_MODE, v.name).apply()

    /** When the update feed was last read, in ms since 1970. */
    var lastUpdateCheck: Long
        get() = prefs.getLong(UPDATE_CHECKED, 0)
        set(v) = prefs.edit().putLong(UPDATE_CHECKED, v).apply()

    /** The newest version code the person said Not now to; the prompt waits for a newer one. */
    var skippedUpdate: Long
        get() = prefs.getLong(UPDATE_SKIPPED, 0)
        set(v) = prefs.edit().putLong(UPDATE_SKIPPED, v).apply()


    /**
     * [fit] is [fitRows] for this screen; [displayHdr] is whether it can show HDR.
     * TODO: Apple also requires a PS5 for HDR; gate on the console model once the library
     * (b5's Library.kt) knows it.
     */
    /** What a stream asks the console for: the engine picks the size (the ladder and the
     * 1080 cap) and gates HDR on the screen and the console being a PS5. */
    fun picture(
        fit: Int,
        displayHdr: Boolean,
        isPs5: Boolean,
        // The engine's ladder by default; injectable so JVM unit tests (no native library)
        // can check the wiring without calling into it. The ladder itself is tested in Rust.
        choose: (targetRows: UInt, fps: UInt, wantHdr: Boolean, screenHdr: Boolean, isPs5: Boolean, sharpest: Boolean) -> EnginePicture = ::pictureFor,
    ) = choose(quality.rows(fit).toUInt(), frameRate.toUInt(), hdr, displayHdr, isPs5, quality.highQuality)

    companion object {
        private const val QUALITY = "picture.quality"
        private const val FRAME_RATE = "picture.frameRate"
        private const val HDR = "picture.hdr"
        private const val SMOOTHER_MOTION = "picture.smootherMotion"
        private const val SHARPER_PICTURE = "picture.sharperPicture"
        private const val SHARPER_TOO_SLOW = "picture.sharperPictureTooSlow"
        private const val HAPTICS = "controls.haptics"
        private const val VIBRATION_STRENGTH = "controls.vibrationStrength"
        private const val TOUCH_CONTROLS = "controls.touch"
        private const val VOLUME = "sound.volume"
        private const val MUTED = "sound.muted"
        private const val UPDATE_MODE = "updates.mode"
        private const val UPDATE_CHECKED = "updates.checked"
        private const val UPDATE_SKIPPED = "updates.skipped"

        fun of(context: Context) = AppSettings(
            context.getSharedPreferences(PREFS, Context.MODE_PRIVATE),
            context.isTv,
            "${BuildConfig.VERSION_CODE}/${android.os.Build.FINGERPRINT}",
        )
    }
}

/** How hard a game's rumble is played: [scale] multiplies what the game asks for. */
enum class VibrationStrength(val title: String, val scale: Float) {
    Light("Light", 0.4f),
    Medium("Medium", 0.7f),
    Strong("Strong", 1f);

    /** [level] (0..1) as this strength plays it, kept within 0..1. */
    fun apply(level: Float): Float = (level * scale).coerceIn(0f, 1f)
}
