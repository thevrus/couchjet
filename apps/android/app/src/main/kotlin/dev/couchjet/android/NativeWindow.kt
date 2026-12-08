package dev.couchjet.android

import android.content.Context

object NativeWindow {
    init { System.loadLibrary("rp_ffi") }
    /** ANativeWindow* for the surface (0 if invalid); EngineStream.start takes it over. */
    external fun fromSurface(surface: android.view.Surface): Long
    /** Hands the engine the application context (haptics lookup, PSN certificate checks). Call before any engine call. */
    external fun init(context: Context)
    /** Smoother motion for streams started after this call: a made-up frame between real ones while the game runs at 30. */
    external fun smootherMotion(on: Boolean)
    /** Sharper picture for streams started after this call: the picture enlarged to the screen by the GPU instead of the compositor. */
    external fun sharperPicture(on: Boolean)
    /** How the playing stream's upscaling is doing, packed (see [UpscaleStatus.of]). */
    external fun upscaleStatus(): Long
    /** Releases a window that never reached EngineStream.start. */
    external fun release(window: Long)
}
