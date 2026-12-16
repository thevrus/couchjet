package dev.couchjet.android

import android.content.Context

object NativeWindow {
    init { System.loadLibrary("rp_ffi") }
    /** ANativeWindow* for the surface (0 if invalid); EngineStream.start takes it over. */
    external fun fromSurface(surface: android.view.Surface): Long
    /** Hands the engine the application context (haptics lookup, PSN certificate checks). Call before any engine call. */
    external fun init(context: Context)
    // Smoother motion and sharper picture are EngineConfig fields now, and the upscale pass
    // reports through EngineStats.upscale: no JNI setters to keep in step.
    /** Releases a window that never reached EngineStream.start. */
    external fun release(window: Long)
}
