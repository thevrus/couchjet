package dev.couchjet.android

import android.content.SharedPreferences
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** In-memory preferences: the JVM has no Android framework to give a real one. */
internal class MemoryPrefs : SharedPreferences {
    val map = mutableMapOf<String, Any?>()

    override fun getAll(): MutableMap<String, *> = map
    override fun getString(key: String, defValue: String?) = map[key] as String? ?: defValue
    override fun getStringSet(key: String, defValues: MutableSet<String>?) = defValues
    override fun getInt(key: String, defValue: Int) = map[key] as Int? ?: defValue
    override fun getLong(key: String, defValue: Long) = map[key] as Long? ?: defValue
    override fun getFloat(key: String, defValue: Float) = map[key] as Float? ?: defValue
    override fun getBoolean(key: String, defValue: Boolean) = map[key] as Boolean? ?: defValue
    override fun contains(key: String) = key in map
    override fun registerOnSharedPreferenceChangeListener(l: SharedPreferences.OnSharedPreferenceChangeListener?) {}
    override fun unregisterOnSharedPreferenceChangeListener(l: SharedPreferences.OnSharedPreferenceChangeListener?) {}

    override fun edit() = object : SharedPreferences.Editor {
        fun put(key: String, v: Any?) = apply { map[key] = v }
        override fun putString(key: String, value: String?) = put(key, value)
        override fun putStringSet(key: String, values: MutableSet<String>?) = put(key, values)
        override fun putInt(key: String, value: Int) = put(key, value)
        override fun putLong(key: String, value: Long) = put(key, value)
        override fun putFloat(key: String, value: Float) = put(key, value)
        override fun putBoolean(key: String, value: Boolean) = put(key, value)
        override fun remove(key: String) = apply { map.remove(key) }
        override fun clear() = apply { map.clear() }
        override fun commit() = true
        override fun apply() {}
    }
}

class SettingsTest {
    private val prefs = MemoryPrefs()
    private val settings = AppSettings(prefs)

    @Test
    fun `a fresh install streams as before the settings existed, fitted to the screen`() {
        assertEquals(Quality.Auto, settings.quality)
        assertEquals(60, settings.frameRate)
        assertFalse(settings.hdr)
        assertTrue(settings.haptics)
        assertTrue(settings.touchControls)
        assertEquals(Glyphs.PlayStation, settings.glyphs)
        assertEquals(1f, settings.volume, 0f)
        assertFalse(settings.muted)
        // A 1080p phone in landscape: 1080 rows, 60 fps, SDR, normal bitrate.
        assertEquals(Picture(1080, 60, hdr = false, highQuality = false), settings.picture(fitRows(2400, 1080), true))
    }

    @Test
    fun `sharper picture stays off on a build it was too slow on, and tries again on the next`() {
        val here = AppSettings(prefs, device = "41/phone:15/a")
        assertFalse(here.sharperPicture)
        here.sharperPicture = true
        assertTrue(here.sharperPictureOn)
        here.markSharperPictureTooSlow()
        assertTrue(here.sharperPictureTooSlow)
        assertFalse(here.sharperPictureOn)
        // The setting itself is kept: an update brings it back.
        assertTrue(here.sharperPicture)
        assertTrue(AppSettings(prefs, device = "42/phone:15/a").sharperPictureOn)
        assertTrue(AppSettings(prefs, device = "41/phone:16/b").sharperPictureOn)
    }

    @Test
    fun `each quality asks for its rows and bitrate`() {
        // Sharpest and Balanced both ask for 1080; only Sharpest asks for more bitrate.
        assertEquals(1080, Quality.Sharp.rows(fit = 720))
        assertEquals(1080, Quality.Balanced.rows(fit = 720))
        assertTrue(Quality.Sharp.highQuality)
        assertFalse(Quality.Balanced.highQuality)
        assertEquals(540, Quality.Light.rows(fit = 1080))
        assertFalse(Quality.Light.highQuality)
        // Automatic follows the screen and never asks for more bitrate.
        assertEquals(720, Quality.Auto.rows(fit = 720))
        assertFalse(Quality.Auto.highQuality)
    }

    @Test
    fun `the picture setting reaches the config`() {
        settings.quality = Quality.Sharp
        settings.frameRate = 30
        assertEquals(Picture(1080, 30, hdr = false, highQuality = true), settings.picture(540, false))
        settings.quality = Quality.Light
        assertEquals(Picture(540, 30, hdr = false, highQuality = false), settings.picture(1080, false))
    }

    @Test
    fun `automatic picks the smallest size that covers the screen's picture`() {
        // The 16:9 picture is as large as fits, so the long edge sets it.
        assertEquals(540, fitRows(960, 540))
        assertEquals(720, fitRows(1280, 720))
        assertEquals(1080, fitRows(1920, 1080))
        assertEquals(1080, fitRows(2400, 1080)) // 20:9 phone: 1080-row picture
        assertEquals(720, fitRows(1600, 720))   // 1600x720 phone: the picture is 1280x720
        assertEquals(1080, fitRows(3200, 1440)) // never past what a console streams
        assertEquals(720, fitRows(720, 1600))   // portrait reads the same
    }

    @Test
    fun `HDR is asked for only when it is on and the screen shows it`() {
        settings.hdr = true
        assertTrue(settings.picture(1080, displayHdr = true).hdr)
        assertFalse(settings.picture(1080, displayHdr = false).hdr)
        settings.hdr = false
        assertFalse(settings.picture(1080, displayHdr = true).hdr)
    }

    @Test
    fun `vibration strength defaults to Strong and round trips`() {
        assertEquals(VibrationStrength.Strong, settings.vibrationStrength)
        settings.vibrationStrength = VibrationStrength.Light
        assertEquals(VibrationStrength.Light, AppSettings(prefs).vibrationStrength)
        settings.vibrationStrength = VibrationStrength.Medium
        assertEquals(VibrationStrength.Medium, AppSettings(prefs).vibrationStrength)
    }

    @Test
    fun `vibration strength scales levels and stays within 0 to 1`() {
        assertEquals(0.4f, VibrationStrength.Light.apply(1f), 0.0001f)
        assertEquals(0.35f, VibrationStrength.Medium.apply(0.5f), 0.0001f)
        assertEquals(1f, VibrationStrength.Strong.apply(1f), 0f)
        assertEquals(1f, VibrationStrength.Strong.apply(3f), 0f)
        assertEquals(0f, VibrationStrength.Light.apply(-1f), 0f)
    }

    @Test
    fun `values persist and nonsense falls back to the default`() {
        settings.haptics = false
        settings.touchControls = false
        settings.muted = true
        settings.volume = 0.4f
        settings.quality = Quality.Balanced
        val again = AppSettings(prefs)
        assertFalse(again.haptics)
        assertFalse(again.touchControls)
        assertTrue(again.muted)
        assertEquals(0.4f, again.volume, 0f)
        assertEquals(Quality.Balanced, again.quality)

        prefs.map["picture.quality"] = "Ultra"
        prefs.map["picture.frameRate"] = 144
        prefs.map["sound.volume"] = 7f
        assertEquals(Quality.Auto, again.quality)
        assertEquals(60, again.frameRate)
        assertEquals(1f, again.volume, 0f)
        settings.volume = -3f
        assertEquals(0f, again.volume, 0f)
    }

    @Test
    fun `button symbols use the key the touch controls already store`() {
        settings.glyphs = Glyphs.Xbox
        assertEquals("Xbox", prefs.map[GLYPHS_KEY])
        prefs.map[GLYPHS_KEY] = "PlayStation"
        assertEquals(Glyphs.PlayStation, settings.glyphs)
    }
}
