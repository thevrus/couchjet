package dev.couchjet.android

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.RuntimeShader
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.opengl.GLES20
import java.util.concurrent.atomic.AtomicReference
import android.view.TextureView
import android.os.HandlerThread
import android.os.Handler
import android.opengl.EGLConfig
import android.opengl.EGL14
import android.graphics.SurfaceTexture
import android.os.Build
import android.util.Log
import android.view.Surface
import android.view.View
import androidx.annotation.RequiresApi
import androidx.compose.animation.Crossfade
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ShaderBrush
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.delay
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.abs
import kotlin.random.Random

/** How the backdrop is lit, from the console's state: the same three tones as Apple's `Palette`. */
enum class Mood(val tint: Color, val warmth: Float, val lit: Float) {
    /** On, at the home screen: the white light-bar glow. */
    Standby(Color(0xFF8F999D), 0f, 1f),
    /** Rest mode: highlights warm toward the amber standby light. */
    Rest(Color(0xFFE88A2E), 0.45f, 0.8f),
    /** No answer: the room with the lights off. */
    Offline(Color(0xFF4E4A46), 0f, 0.2f),
}

/** Where a finger is on the backdrop, and the last press; read once a frame by the shader. */
private class Touch {
    var at = Offset.Zero
    var down = false
    var press = Offset.Zero
    var pressAt = 0L
}

/** Salt for this launch: each console opens on its own picture, a new one every launch. */
private val launchSalt = Random.nextInt()

private fun seedFor(key: String): FloatArray {
    val r = Random(key.hashCode() xor launchSalt)
    return FloatArray(4) { r.nextFloat() }
}

/**
 * The full-screen glossy blue surface behind the library and the connecting screen: one of two
 * looks (thick liquid or a fan of soft-lit blades behind reeded glass) drawn from a seed per
 * [key]. It moves as the device is tilted: the folds and the light answer the way it leans and
 * hold still when it does, when nothing is drawn at all (a device with no gravity sensor, a TV
 * among them, drifts slowly instead, as the Mac does). A finger on it brings the light to it and
 * a tap sends a slow ring through it. Animations off (or Battery Saver) holds it still.
 * Android 13 and newer draw it as a runtime shader. Older ones (the Shield's Android TV 11) run
 * the same source on OpenGL ES, so every device shows the Mac's picture.
 */
@Composable
fun Backdrop(
    mood: Mood,
    key: String,
    modifier: Modifier = Modifier,
    quiet: Boolean = false,
    content: @Composable BoxScope.() -> Unit = {},
) {
    val touch = remember { Touch() }
    Box(
        modifier
            .fillMaxSize()
            .background(Tone.ink)
            // Watches every touch on the screen without taking it, so buttons above still get theirs.
            .pointerInput(Unit) {
                awaitPointerEventScope {
                    while (true) {
                        val e = awaitPointerEvent(PointerEventPass.Initial)
                        val c = e.changes.firstOrNull() ?: continue
                        touch.at = c.position
                        when (e.type) {
                            PointerEventType.Press -> {
                                touch.down = true
                                touch.press = c.position
                                touch.pressAt = System.nanoTime()
                            }
                            PointerEventType.Release -> touch.down = e.changes.any { it.pressed }
                        }
                    }
                }
            },
    ) {
        // A shader's colours don't interpolate, so a new console or state fades in over the old one.
        Crossfade(targetState = mood to key, animationSpec = tween(600, easing = LinearEasing), label = "backdrop") { (m, k) ->
            val lit = if (quiet) m.lit * 0.5f else m.lit
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                GlossLayer(m, seedFor(k), lit, touch)
            } else {
                GlGlossLayer(m, remember(k) { seedFor(k) }, lit, touch)
            }
        }
        content()
    }
}

/**
 * Where the picture is in its slow movement: the drift clock, the eased tilt and the light that
 * follows a finger. [frame] changes whenever there is something new to draw.
 */
private class Drift(val still: Boolean) {
    val time = mutableFloatStateOf(0f)
    val frame = mutableLongStateOf(0L)
    /** x, y, hold. */
    val pointer = floatArrayOf(0f, 0f, 0f)
    /** Which way is down across the screen as it is turned now (x right, y down), eased. */
    val tilt = floatArrayOf(0f, 0f)
}

/** Runs the picture's movement while the app is in front, so it resumes where it paused. */
@Composable
private fun rememberDrift(touch: Touch): Drift {
    // Still with animations removed (Developer options or Accessibility) and under Battery Saver.
    val motion = remember { Drift(still = !ValueAnimator.areAnimatorsEnabled()) }
    val view = LocalView.current
    val sensors = LocalContext.current.getSystemService(SensorManager::class.java)
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val pointer = motion.pointer
    val tilt = motion.tilt

    // The sensor rests with the picture.
    LaunchedEffect(motion) {
        if (motion.still) return@LaunchedEffect
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            // Which way is down in the device's own frame (x right, y up), once the sensor has
            // spoken. Fused gravity (gyroscope and accelerometer) reports the push that holds the
            // device up, so down is its opposite.
            val down = FloatArray(2)
            var spoken = false
            val listener = object : SensorEventListener {
                override fun onSensorChanged(e: SensorEvent) {
                    down[0] = -e.values[0] / SensorManager.GRAVITY_EARTH
                    down[1] = -e.values[1] / SensorManager.GRAVITY_EARTH
                    spoken = true
                }
                override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) {}
            }
            // One reading a frame (the period is in microseconds).
            sensors?.getDefaultSensor(Sensor.TYPE_GRAVITY)?.let { sensors.registerListener(listener, it, 33_000) }
            var last = 0L
            var leaning = false
            // The tilt last put on screen: a device at rest would only draw the same picture again.
            var shownX = 0f
            var shownY = 0f
            try {
                while (true) {
                    withFrameNanos { now ->
                        // About 30 frames a second is plenty for something this slow.
                        if (last == 0L || now - last >= 30_000_000L) {
                            val dt = if (last == 0L) 0f else ((now - last) / 1e9f).coerceAtMost(1f / 15f)
                            last = now
                            val moved: Boolean
                            if (spoken) {
                                val (x, y) = when (view.display?.rotation) {
                                    Surface.ROTATION_90 -> -down[1] to -down[0]
                                    Surface.ROTATION_180 -> -down[0] to down[1]
                                    Surface.ROTATION_270 -> down[1] to down[0]
                                    else -> down[0] to -down[1]
                                }
                                // The first reading lands at once, so the picture doesn't swing in from flat.
                                val k = if (leaning) 0.06f else 1f
                                tilt[0] += (x - tilt[0]) * k
                                tilt[1] += (y - tilt[1]) * k
                                moved = !leaning || abs(tilt[0] - shownX) + abs(tilt[1] - shownY) > 0.001f
                                leaning = true
                            } else {
                                // No reading: drift slowly instead.
                                motion.time.floatValue += dt * 0.7f
                                moved = true
                            }
                            // The light eases after the finger, and lets go when it lifts.
                            val hold = pointer[2]
                            val ease = if (hold < 0.02f) 1f else 0.10f
                            pointer[0] += (touch.at.x - pointer[0]) * ease
                            pointer[1] += (touch.at.y - pointer[1]) * ease
                            pointer[2] += ((if (touch.down) 1f else 0f) - hold) * 0.05f
                            val rippling = touch.pressAt != 0L && System.nanoTime() - touch.pressAt < 1_700_000_000L
                            if (moved || touch.down || pointer[2] > 0.002f || rippling) {
                                shownX = tilt[0]
                                shownY = tilt[1]
                                motion.frame.longValue = now
                            }
                        }
                    }
                    // Sleep between frames rather than wake on every refresh only to skip it.
                    delay(20)
                }
            } finally {
                sensors?.unregisterListener(listener)
            }
        }
    }
    return motion
}

/** Seconds since the last press, for the ring; long past when there was none or motion is off. */
private fun pressAge(touch: Touch, still: Boolean): Float =
    if (touch.pressAt == 0L || still) 9f else (System.nanoTime() - touch.pressAt) / 1e9f

@RequiresApi(Build.VERSION_CODES.TIRAMISU)
@Composable
private fun GlossLayer(mood: Mood, seed: FloatArray, lit: Float, touch: Touch) {
    val density = LocalDensity.current.density
    val shader = remember { RuntimeShader(AGSL_SOURCE) }
    val brush = remember(shader) { ShaderBrush(shader) }
    val motion = rememberDrift(touch)

    Box(
        Modifier.fillMaxSize().drawBehind {
            motion.frame.longValue // redraw whenever the motion says the picture changed
            shader.setFloatUniform("size", size.width, size.height)
            shader.setFloatUniform("time", motion.time.floatValue)
            shader.setFloatUniform("lit", lit)
            shader.setFloatUniform("tint", mood.tint.red, mood.tint.green, mood.tint.blue, mood.warmth)
            shader.setFloatUniform("seed", seed[0], seed[1], seed[2], seed[3])
            shader.setFloatUniform("pointer", motion.pointer[0], motion.pointer[1])
            shader.setFloatUniform("hold", motion.pointer[2])
            shader.setFloatUniform("scale", density)
            shader.setFloatUniform("press", touch.press.x, touch.press.y)
            shader.setFloatUniform("pressAge", pressAge(touch, motion.still))
            shader.setFloatUniform("tilt", motion.tilt[0], motion.tilt[1])
            drawRect(brush)
        },
    )
}

/** One frame of the picture, handed from the main thread to the GL thread whole. */
private class Frame(
    val mood: Mood,
    val seed: FloatArray,
    val lit: Float,
    val time: Float,
    val pointer: FloatArray,
    val press: FloatArray,
    val pressAge: Float,
    val tilt: FloatArray,
    val scale: Float,
)

/**
 * The backdrop on OpenGL ES 2, for Android 12 and older, which have no runtime shaders. A
 * TextureView, not a SurfaceView: it draws in the window like any other view, so the
 * crossfade, a screen's fade-out and the video surface under the connecting screen all
 * stack the way they do with the runtime shader.
 */
@Composable
private fun GlGlossLayer(mood: Mood, seed: FloatArray, lit: Float, touch: Touch) {
    val density = LocalDensity.current.density
    val motion = rememberDrift(touch)
    AndroidView(
        factory = ::GlossView,
        modifier = Modifier.fillMaxSize(),
        onRelease = GlossView::release,
        update = { view ->
            motion.frame.longValue // runs again whenever the motion says the picture changed
            view.draw(
                Frame(
                    mood = mood,
                    seed = seed,
                    lit = lit,
                    time = motion.time.floatValue,
                    pointer = motion.pointer.copyOf(),
                    press = floatArrayOf(touch.press.x, touch.press.y),
                    pressAge = pressAge(touch, motion.still),
                    tilt = motion.tilt.copyOf(),
                    scale = density,
                ),
            )
        },
    )
}

/**
 * Draws [Frame]s on its own GL thread whenever it is handed one. It is a picture, never a
 * control, so the remote's focus and TalkBack pass over it.
 */
private class GlossView(context: Context) : TextureView(context), TextureView.SurfaceTextureListener {
    private val thread = HandlerThread("backdrop").apply { start() }
    private val handler = Handler(thread.looper)
    private val renderer = GlossRenderer()
    /** The newest frame not yet drawn; frames that pile up are skipped, not queued. */
    private val pending = AtomicReference<Frame?>(null)
    private var latest: Frame? = null

    init {
        surfaceTextureListener = this
        isFocusable = false
        isFocusableInTouchMode = false
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    fun draw(frame: Frame) {
        latest = frame
        if (pending.getAndSet(frame) == null) handler.post(::drawPending)
    }

    private fun drawPending() {
        pending.getAndSet(null)?.let(renderer::draw)
    }

    override fun onSurfaceTextureAvailable(texture: SurfaceTexture, width: Int, height: Int) {
        handler.post { renderer.attach(texture, width, height) }
        // The picture as it was, at once: the motion may be holding still.
        latest?.let(::draw)
    }

    override fun onSurfaceTextureSizeChanged(texture: SurfaceTexture, width: Int, height: Int) {
        handler.post { renderer.resize(width, height) }
        latest?.let(::draw)
    }

    override fun onSurfaceTextureDestroyed(texture: SurfaceTexture): Boolean {
        // The texture is released once the GL thread has let go of it, or at once when that
        // thread has already ended (the view released first).
        val queued = handler.post {
            renderer.detach()
            texture.release()
        }
        if (!queued) texture.release()
        return false
    }

    override fun onSurfaceTextureUpdated(texture: SurfaceTexture) {}

    fun release() {
        handler.post { renderer.detach() }
        thread.quitSafely()
    }
}

/** EGL and the shader program, touched only on the view's GL thread. */
private class GlossRenderer {
    private var display = EGL14.EGL_NO_DISPLAY
    private var context = EGL14.EGL_NO_CONTEXT
    private var surface = EGL14.EGL_NO_SURFACE
    private var program = 0
    private var width = 0f
    private var height = 0f
    private val uniforms = HashMap<String, Int>()
    private val corners = ByteBuffer.allocateDirect(8 * 4).order(ByteOrder.nativeOrder()).asFloatBuffer()
        .put(floatArrayOf(-1f, -1f, 1f, -1f, -1f, 1f, 1f, 1f)).also { it.position(0) }

    fun attach(texture: SurfaceTexture, w: Int, h: Int) {
        display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
        val version = IntArray(2)
        if (!EGL14.eglInitialize(display, version, 0, version, 1)) return fail("eglInitialize")
        val configs = arrayOfNulls<EGLConfig>(1)
        val count = IntArray(1)
        val wanted = intArrayOf(
            EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8, EGL14.EGL_ALPHA_SIZE, 8,
            EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT, EGL14.EGL_NONE,
        )
        if (!EGL14.eglChooseConfig(display, wanted, 0, configs, 0, 1, count, 0) || count[0] == 0) return fail("eglChooseConfig")
        val config = configs[0]
        context = EGL14.eglCreateContext(display, config, EGL14.EGL_NO_CONTEXT, intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE), 0)
        if (context == EGL14.EGL_NO_CONTEXT) return fail("eglCreateContext")
        surface = EGL14.eglCreateWindowSurface(display, config, texture, intArrayOf(EGL14.EGL_NONE), 0)
        if (surface == EGL14.EGL_NO_SURFACE) return fail("eglCreateWindowSurface")
        if (!EGL14.eglMakeCurrent(display, surface, surface, context)) return fail("eglMakeCurrent")
        uniforms.clear()
        program = link(compile(GLES20.GL_VERTEX_SHADER, GLSL_VERTEX), compile(GLES20.GL_FRAGMENT_SHADER, GLSL_FRAGMENT))
        GLES20.glClearColor(Tone.ink.red, Tone.ink.green, Tone.ink.blue, 1f)
        resize(w, h)
    }

    fun resize(w: Int, h: Int) {
        if (surface == EGL14.EGL_NO_SURFACE) return
        GLES20.glViewport(0, 0, w, h)
        width = w.toFloat()
        height = h.toFloat()
    }

    fun draw(frame: Frame) {
        if (surface == EGL14.EGL_NO_SURFACE) return
        GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT)
        // Without a program (a driver that refused it) the ink shows.
        if (program != 0) {
            GLES20.glUseProgram(program)
            val corner = GLES20.glGetAttribLocation(program, "corner")
            GLES20.glEnableVertexAttribArray(corner)
            GLES20.glVertexAttribPointer(corner, 2, GLES20.GL_FLOAT, false, 0, corners)
            val tint = frame.mood.tint
            set("size", width, height)
            set("time", frame.time)
            set("lit", frame.lit)
            set("tint", tint.red, tint.green, tint.blue, frame.mood.warmth)
            set("seed", frame.seed[0], frame.seed[1], frame.seed[2], frame.seed[3])
            set("pointer", frame.pointer[0], frame.pointer[1])
            set("hold", frame.pointer[2])
            set("scale", frame.scale)
            set("press", frame.press[0], frame.press[1])
            set("pressAge", frame.pressAge)
            set("tilt", frame.tilt[0], frame.tilt[1])
            GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4)
        }
        EGL14.eglSwapBuffers(display, surface)
    }

    fun detach() {
        if (display == EGL14.EGL_NO_DISPLAY) return
        EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
        if (surface != EGL14.EGL_NO_SURFACE) EGL14.eglDestroySurface(display, surface)
        if (context != EGL14.EGL_NO_CONTEXT) EGL14.eglDestroyContext(display, context)
        EGL14.eglReleaseThread()
        // The display stays initialised: the app's own UI renderer shares it.
        surface = EGL14.EGL_NO_SURFACE
        context = EGL14.EGL_NO_CONTEXT
        display = EGL14.EGL_NO_DISPLAY
        program = 0
    }

    /** Leaves the view on ink and says why, once. */
    private fun fail(step: String) {
        Log.w(TAG, "backdrop: $step failed (0x${Integer.toHexString(EGL14.eglGetError())})")
        detach()
    }

    private fun set(name: String, vararg v: Float) {
        val at = uniforms.getOrPut(name) { GLES20.glGetUniformLocation(program, name) }
        when (v.size) {
            1 -> GLES20.glUniform1f(at, v[0])
            2 -> GLES20.glUniform2f(at, v[0], v[1])
            else -> GLES20.glUniform4f(at, v[0], v[1], v[2], v[3])
        }
    }

    private fun compile(type: Int, source: String): Int {
        val shader = GLES20.glCreateShader(type)
        GLES20.glShaderSource(shader, source)
        GLES20.glCompileShader(shader)
        val ok = IntArray(1)
        GLES20.glGetShaderiv(shader, GLES20.GL_COMPILE_STATUS, ok, 0)
        if (ok[0] == 0) {
            Log.w(TAG, "backdrop shader: ${GLES20.glGetShaderInfoLog(shader)}")
            GLES20.glDeleteShader(shader)
            return 0
        }
        return shader
    }

    private fun link(vertex: Int, fragment: Int): Int {
        if (vertex == 0 || fragment == 0) return 0
        val program = GLES20.glCreateProgram()
        GLES20.glAttachShader(program, vertex)
        GLES20.glAttachShader(program, fragment)
        GLES20.glLinkProgram(program)
        val ok = IntArray(1)
        GLES20.glGetProgramiv(program, GLES20.GL_LINK_STATUS, ok, 0)
        if (ok[0] == 0) {
            Log.w(TAG, "backdrop program: ${GLES20.glGetProgramInfoLog(program)}")
            GLES20.glDeleteProgram(program)
            return 0
        }
        return program
    }

    private companion object {
        const val TAG = "Couchjet"
    }
}

/**
 * The Mac and iPad shader (`Gloss.swift`), written once for both of Android's shader languages:
 * AGSL reads it as is, and OpenGL ES (GLSL) after [GLSL_HEADER] names AGSL's types. Both put the
 * origin top left, y down. [gloss] is the colour of one pixel.
 */
private const val GLOSS_BODY = """
uniform float2 size;
uniform float time;
uniform float lit;
uniform float4 tint;
uniform float4 seed;
uniform float2 pointer;
uniform float hold;
uniform float scale;
uniform float2 press;
uniform float pressAge;
uniform float2 tilt;

const float PI = 3.14159265;
const float HALF_PI = 1.57079633;

// Patterns are sized by the short side, so a phone held upright gets as many folds across as a window.
float unit() { return min(size.x, size.y); }

float hash(float n) { return fract(sin(n * 127.1) * 43758.5453); }
float sq(float x) { return x * x; }

// Two clocks for everything that moves. Tilting stops the drift and each axis of lean winds its
// own clock, so the picture travels the same paths, steered by hand. Kept faint, so it is felt
// more than seen: a quarter turn is 6 s of drift.
float2 clocks() { return float2(time) + 6.0 * tilt; }
// The lamp slides toward the raised edge, as a reflection does on a tilted pane.
float2 slide() { return tilt * float2(0.05, 0.035); }

// A fan of glossy blades opening from a right-hand corner, just outside the screen.
float pleats(float2 p, float aspect) {
    bool top = fract(seed.x * 7.3) > 0.5;
    float2 origin = float2(aspect + 0.05 + 0.12 * seed.y, top ? -0.06 - 0.12 * seed.z : size.y / unit() + 0.06 + 0.12 * seed.z);
    float2 q = p - origin;
    float r = length(q);
    float a = atan(q.y, q.x);
    float s = top ? (a - HALF_PI) / HALF_PI : (a + PI) / HALF_PI;
    float2 t = clocks();
    s += (seed.w - 0.5) * 0.45 * (r - 0.8) + 0.07 * sin(r * 2.6 + seed.z * 30.0 + t.x * 0.05);

    float count = floor(4.0 + 3.0 * seed.y);
    float w = s * count
        + 0.34 * sin(s * 5.0 + seed.z * 40.0)
        + 0.17 * sin(s * 11.0 + seed.w * 70.0 + t.y * 0.07)
        + 0.07 * sin(s * 3.0 + t.x * 0.11);
    float blade = floor(w);
    float f = fract(w);

    float2 hand = pointer / unit();
    float reach = 0.78 + 0.36 * sin(blade * 1.9 + seed.z * 20.0 + t.y * 0.13);
    reach = mix(reach, length(hand - origin), 0.75 * hold);
    float band = exp(-sq((r - reach) / mix(0.50, 0.30, hold)));
    float2 lamp = float2(aspect * (0.62 + 0.12 * seed.w) + 0.06 * sin(t.x * 0.05), 0.36 + 0.10 * cos(t.y * 0.04)) - slide();
    lamp = mix(lamp, hand, hold);
    float pool = exp(-dot(p - lamp, p - lamp) / 0.42);

    float soft = 0.45 + 0.45 * (1.0 - pool);
    float face = smoothstep(0.0, 0.75, f) * smoothstep(1.0, 1.0 - soft, f);
    float lip = (1.0 - f - soft * 0.5) * r * unit() / scale * HALF_PI / count;
    float rim = exp(-lip * lip / mix(6000.0, 1200.0, pool));

    return face * (0.05 + 0.80 * band) * (0.10 + 0.90 * pool) * (0.70 + 0.30 * hash(blade + seed.x * 9.0)) * 0.85
        + rim * 0.10 * (0.12 + band) * (0.12 + pool);
}

// Thick liquid: the plane folded through itself a few times, lit along one contour.
float liquid(float2 p) {
    float turn = seed.w * 6.2832;
    float2 q = float2(p.x * cos(turn) - p.y * sin(turn), p.x * sin(turn) + p.y * cos(turn));
    q = q * float2(1.25 + 0.6 * seed.y, 1.45 + 0.5 * seed.z) + seed.zw * 9.0;
    float2 t = clocks();
    q += 1.10 * float2(sin(q.y * 1.25 + t.x * 0.090), cos(q.x * 1.05 - t.y * 0.075));
    q += 0.70 * float2(sin(q.y * 1.90 - t.x * 0.060 + 1.7), cos(q.x * 1.70 + t.y * 0.050 + 4.1));
    q += 0.42 * float2(sin(q.y * 2.80 + t.x * 0.040 + 0.6), cos(q.x * 2.60 - t.y * 0.045 + 2.9));
    q += 0.20 * float2(sin(q.y * 4.30 - t.x * 0.030 + 3.3), cos(q.x * 4.10 + t.y * 0.035 + 5.2));
    float v = 0.5 + 0.5 * sin(q.x * 1.10 + q.y * 0.80);
    float body = pow(smoothstep(0.16, 0.88, v), 1.15);
    float gloss = exp(-sq((v - 0.93) / 0.06));
    float2 lamp = p - float2(size.x / unit() * 0.64, 0.30) + slide();
    return body * 0.95 + gloss * 0.22 + 0.42 * exp(-dot(lamp, lamp) / 0.30) * (0.40 + 0.60 * v);
}

// The lower left stays dark for the title and the status rows.
float shade(float2 uv) {
    return 1.0 - 0.88 * smoothstep(0.34, 0.70, uv.y) * smoothstep(0.90, 0.38, uv.x);
}

float3 ramp(float lum) {
    float3 navy = float3(0.008, 0.016, 0.045);
    float3 deep = float3(0.000, 0.216, 0.569);
    float3 blue = float3(0.000, 0.439, 0.820);
    float3 ice = mix(float3(0.84, 0.92, 1.00), tint.rgb, tint.a);
    float3 color = mix(navy, deep, smoothstep(0.0, 0.40, lum));
    color = mix(color, blue, smoothstep(0.26, 0.72, lum));
    return mix(color, ice, smoothstep(0.62, 1.15, lum));
}

float3 gloss(float2 position) {
    float aspect = size.x / unit();
    float2 uv = position / size;

    // Reeded glass: each rib squeezes a wider slice of what is behind it into its own width.
    float rib = 30.0 * scale;
    float f = fract(position.x / rib);
    float2 behind = float2((floor(position.x / rib) + 0.5 + (f - 0.5) * 3.2) * rib, position.y);
    // A press sends one slow ring through the surface under the glass; it bends, adds no light.
    if (pressAge < 1.6) {
        float2 d = behind - press;
        float dist = length(d);
        float front = 300.0 * scale * (1.0 - exp(-pressAge * 2.4));
        float fade = 1.0 - pressAge / 1.6;
        float wave = sin((dist - front) / (26.0 * scale)) * exp(-sq((dist - front) / (60.0 * scale)));
        behind += d / max(dist, 1.0) * wave * fade * fade * 14.0 * scale;
    }
    float lum;
    if (seed.x < 0.8) {
        float2 off = (behind - pointer) / unit();
        lum = liquid(behind / unit()) * (0.50 + 0.20 * hold * exp(-dot(off, off) / 0.06));
    } else {
        lum = pleats(behind / unit(), aspect);
    }
    float seam = exp(-sq(f * rib / scale / 1.1));
    lum = lum * (0.88 + 0.20 * f) + 0.012 * f;
    return ramp(lum * shade(uv) * lit) * (1.0 - 0.30 * seam);
}
"""

private const val AGSL_SOURCE = GLOSS_BODY + """
half4 main(float2 position) { return half4(half3(gloss(position)), 1.0); }
"""

/**
 * GLSL ES 1.00 has no float2 and friends, and the hash behind the blades needs
 * full precision, which every GPU this app runs on has in fragment shaders.
 */
private const val GLSL_HEADER = """
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#define float2 vec2
#define float3 vec3
#define float4 vec4
"""

/** GL counts rows from the bottom, [GLOSS_BODY] from the top. */
private const val GLSL_FRAGMENT = GLSL_HEADER + GLOSS_BODY + """
void main() { gl_FragColor = vec4(gloss(vec2(gl_FragCoord.x, size.y - gl_FragCoord.y)), 1.0); }
"""

/** Two triangles over the whole view. */
private const val GLSL_VERTEX = """
attribute vec2 corner;
void main() { gl_Position = vec4(corner, 0.0, 1.0); }
"""
