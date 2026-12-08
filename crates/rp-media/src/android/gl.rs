//! EGL and OpenGL ES 3.0, as far as the frame generator ([`super::framegen`]) needs them: the
//! bindings, a context on the app's window, decoded frames as textures, and the passes that
//! [`crate::motion`] describes.
//!
//! Everything here belongs to one thread, the one that called [`Gl::new`]: the context is
//! current on it from then until the [`Gl`] is dropped, and a [`Held`] frame is made, drawn
//! and dropped there.
//!
//! The bindings are written out by hand: about fifty functions, all of them exported by the
//! NDK's `libEGL` and `libGLESv3` at API 30 (checked with `llvm-nm`), except the three of
//! `EGL_ANDROID_get_frame_timestamps`, which are looked up at run time and done without when
//! missing.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;

use ndk::media::image_reader::Image;
use ndk::native_window::NativeWindow;

use super::framegen::log;
use crate::dedup::{self, Detector, Seen};
use crate::motion::{self, LEVELS};
use crate::upscale;

type EGLint = i32;
type EGLBoolean = u32;
type Handle = *mut c_void;

const EGL_NONE: EGLint = 0x3038;
const EGL_TRUE: EGLint = 1;
const EGL_RED_SIZE: EGLint = 0x3024;
const EGL_GREEN_SIZE: EGLint = 0x3023;
const EGL_BLUE_SIZE: EGLint = 0x3022;
const EGL_SURFACE_TYPE: EGLint = 0x3033;
const EGL_WINDOW_BIT: EGLint = 0x0004;
const EGL_RENDERABLE_TYPE: EGLint = 0x3040;
const EGL_OPENGL_ES3_BIT: EGLint = 0x0040;
const EGL_NATIVE_VISUAL_ID: EGLint = 0x302E;
const EGL_EXTENSIONS: EGLint = 0x3055;
const EGL_CONTEXT_CLIENT_VERSION: EGLint = 0x3098;
/// `EGL_KHR_image_base`.
const EGL_IMAGE_PRESERVED_KHR: EGLint = 0x30D2;
/// `EGL_ANDROID_image_native_buffer`.
const EGL_NATIVE_BUFFER_ANDROID: u32 = 0x3140;
/// `EGL_ANDROID_get_frame_timestamps` (values from the extension's text in the Khronos
/// registry).
const EGL_TIMESTAMPS_ANDROID: EGLint = 0x3430;
const EGL_COMPOSITE_INTERVAL_ANDROID: EGLint = 0x3432;
const EGL_DISPLAY_PRESENT_TIME_ANDROID: EGLint = 0x343A;

const GL_TRIANGLES: u32 = 0x0004;
const GL_BLEND: u32 = 0x0BE2;
const GL_DEPTH_TEST: u32 = 0x0B71;
const GL_DITHER: u32 = 0x0BD0;
const GL_PACK_ALIGNMENT: u32 = 0x0D05;
const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_TEXTURE_EXTERNAL_OES: u32 = 0x8D65;
const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
const GL_TEXTURE_WRAP_S: u32 = 0x2802;
const GL_TEXTURE_WRAP_T: u32 = 0x2803;
const GL_NEAREST: i32 = 0x2600;
const GL_LINEAR: i32 = 0x2601;
const GL_CLAMP_TO_EDGE: i32 = 0x812F;
const GL_R8: u32 = 0x8229;
const GL_RGBA8: u32 = 0x8058;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_TEXTURE0: u32 = 0x84C0;
const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
const GL_FRAGMENT_SHADER: u32 = 0x8B30;
const GL_VERTEX_SHADER: u32 = 0x8B31;
const GL_COMPILE_STATUS: u32 = 0x8B81;
const GL_LINK_STATUS: u32 = 0x8B82;
const GL_VERSION: u32 = 0x1F02;
const GL_EXTENSIONS: u32 = 0x1F03;
const GL_MAJOR_VERSION: u32 = 0x821B;
const GL_MINOR_VERSION: u32 = 0x821C;
/// `GL_EXT_disjoint_timer_query` (values from the extension's text in the Khronos registry).
/// On OpenGL ES 3 its queries go through the core query functions (the extension's issue 17).
const GL_TIME_ELAPSED_EXT: u32 = 0x88BF;
const GL_GPU_DISJOINT_EXT: u32 = 0x8FBB;
const GL_QUERY_RESULT: u32 = 0x8866;
const GL_QUERY_RESULT_AVAILABLE: u32 = 0x8867;

#[link(name = "EGL")]
unsafe extern "C" {
    fn eglGetDisplay(native: *mut c_void) -> Handle;
    fn eglInitialize(display: Handle, major: *mut EGLint, minor: *mut EGLint) -> EGLBoolean;
    fn eglQueryString(display: Handle, name: EGLint) -> *const c_char;
    fn eglChooseConfig(
        display: Handle,
        attributes: *const EGLint,
        configs: *mut Handle,
        size: EGLint,
        count: *mut EGLint,
    ) -> EGLBoolean;
    fn eglGetConfigAttrib(display: Handle, config: Handle, attribute: EGLint, value: *mut EGLint) -> EGLBoolean;
    fn eglCreateWindowSurface(display: Handle, config: Handle, window: *mut c_void, attributes: *const EGLint) -> Handle;
    fn eglCreateContext(display: Handle, config: Handle, share: Handle, attributes: *const EGLint) -> Handle;
    fn eglMakeCurrent(display: Handle, draw: Handle, read: Handle, context: Handle) -> EGLBoolean;
    fn eglSwapBuffers(display: Handle, surface: Handle) -> EGLBoolean;
    fn eglSwapInterval(display: Handle, interval: EGLint) -> EGLBoolean;
    fn eglSurfaceAttrib(display: Handle, surface: Handle, attribute: EGLint, value: EGLint) -> EGLBoolean;
    fn eglDestroySurface(display: Handle, surface: Handle) -> EGLBoolean;
    fn eglDestroyContext(display: Handle, context: Handle) -> EGLBoolean;
    fn eglReleaseThread() -> EGLBoolean;
    fn eglGetError() -> EGLint;
    fn eglGetProcAddress(name: *const c_char) -> *mut c_void;
    /// `EGL_KHR_image_base`.
    fn eglCreateImageKHR(display: Handle, context: Handle, target: u32, buffer: Handle, attributes: *const EGLint) -> Handle;
    fn eglDestroyImageKHR(display: Handle, image: Handle) -> EGLBoolean;
    /// `EGL_ANDROID_get_native_client_buffer`: takes an `AHardwareBuffer*`.
    fn eglGetNativeClientBufferANDROID(buffer: *const c_void) -> Handle;
    /// `EGL_ANDROID_presentation_time`: nanoseconds on `CLOCK_MONOTONIC`.
    fn eglPresentationTimeANDROID(display: Handle, surface: Handle, time: i64) -> EGLBoolean;
}

#[link(name = "GLESv3")]
unsafe extern "C" {
    fn glGetError() -> u32;
    fn glDisable(capability: u32);
    fn glPixelStorei(name: u32, value: i32);
    fn glViewport(x: i32, y: i32, width: i32, height: i32);
    fn glFinish();
    fn glGenVertexArrays(count: i32, arrays: *mut u32);
    fn glBindVertexArray(array: u32);
    fn glDrawArrays(mode: u32, first: i32, count: i32);
    fn glGenTextures(count: i32, textures: *mut u32);
    fn glDeleteTextures(count: i32, textures: *const u32);
    fn glActiveTexture(unit: u32);
    fn glBindTexture(target: u32, texture: u32);
    fn glTexParameteri(target: u32, name: u32, value: i32);
    fn glTexStorage2D(target: u32, levels: i32, format: u32, width: i32, height: i32);
    fn glGenFramebuffers(count: i32, framebuffers: *mut u32);
    fn glBindFramebuffer(target: u32, framebuffer: u32);
    fn glFramebufferTexture2D(target: u32, attachment: u32, texture_target: u32, texture: u32, level: i32);
    fn glCheckFramebufferStatus(target: u32) -> u32;
    fn glReadPixels(x: i32, y: i32, width: i32, height: i32, format: u32, kind: u32, pixels: *mut c_void);
    fn glCreateShader(kind: u32) -> u32;
    fn glShaderSource(shader: u32, count: i32, strings: *const *const c_char, lengths: *const i32);
    fn glCompileShader(shader: u32);
    fn glGetShaderiv(shader: u32, name: u32, value: *mut i32);
    fn glGetShaderInfoLog(shader: u32, size: i32, length: *mut i32, log: *mut c_char);
    fn glDeleteShader(shader: u32);
    fn glCreateProgram() -> u32;
    fn glAttachShader(program: u32, shader: u32);
    fn glLinkProgram(program: u32);
    fn glGetProgramiv(program: u32, name: u32, value: *mut i32);
    fn glGetProgramInfoLog(program: u32, size: i32, length: *mut i32, log: *mut c_char);
    fn glUseProgram(program: u32);
    fn glGetUniformLocation(program: u32, name: *const c_char) -> i32;
    fn glUniform1i(location: i32, value: i32);
    fn glUniform1f(location: i32, value: f32);
    fn glUniform2f(location: i32, x: f32, y: f32);
    fn glUniform4f(location: i32, x: f32, y: f32, z: f32, w: f32);
    /// `GL_OES_EGL_image_external`.
    fn glEGLImageTargetTexture2DOES(target: u32, image: Handle);
    fn glGetString(name: u32) -> *const u8;
    fn glGetIntegerv(name: u32, value: *mut i32);
    fn glGenQueries(count: i32, queries: *mut u32);
    fn glDeleteQueries(count: i32, queries: *const u32);
    fn glBeginQuery(target: u32, query: u32);
    fn glEndQuery(target: u32);
    fn glGetQueryObjectuiv(query: u32, name: u32, value: *mut u32);
}

/// `EGL_ANDROID_get_frame_timestamps`, when the device has it.
#[derive(Clone, Copy)]
struct FrameTimes {
    next_frame_id: unsafe extern "C" fn(Handle, Handle, *mut u64) -> EGLBoolean,
    frame_timestamps: unsafe extern "C" fn(Handle, Handle, u64, EGLint, *const EGLint, *mut i64) -> EGLBoolean,
    compositor_timing: unsafe extern "C" fn(Handle, Handle, EGLint, *const EGLint, *mut i64) -> EGLBoolean,
}

/// Swapped frames whose time on screen may still be asked for.
const FRAME_IDS: usize = 8;

/// The display's refresh rate when the compositor does not say.
const REFRESH_HZ: f64 = 60.0;

/// Frames between two questions about the refresh rate.
const REFRESH_POLL: u32 = 120;

/// Failures written to logcat before going quiet: one that repeats does so every frame.
const COMPLAINTS: u32 = 8;

/// This many frames in a row that the driver would not take as textures, and it never will.
const REFUSALS: u32 = 30;

const VERTEX: &str = include_str!("shaders/quad.vert");
const BLIT: &str = include_str!("shaders/blit.frag");
const SAMPLE: &str = include_str!("shaders/sample.frag");
const LUMA: &str = include_str!("shaders/luma.frag");
const HALF: &str = include_str!("shaders/half.frag");
const MATCH: &str = include_str!("shaders/match.frag");
const MEDIAN: &str = include_str!("shaders/median.frag");
const WARP: &str = include_str!("shaders/warp.frag");
const SGSR: &str = include_str!("shaders/sgsr1.frag");

/// Timer queries in flight: one per upscale pass, read a frame or more later.
const QUERIES: usize = 4;

/// The display connection, the context and the window surface. Dropping it lets go of the
/// window, so that a decoder or another context can take it.
struct Egl {
    display: Handle,
    surface: Handle,
    context: Handle,
    window: NativeWindow,
}

impl Drop for Egl {
    fn drop(&mut self) {
        // SAFETY: handles this object made on this display, each destroyed once. The display
        // itself is the process's, shared with the app's own drawing, and stays initialised.
        unsafe {
            eglMakeCurrent(self.display, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            if !self.surface.is_null() {
                eglDestroySurface(self.display, self.surface);
            }
            if !self.context.is_null() {
                eglDestroyContext(self.display, self.context);
            }
            eglReleaseThread();
        }
        // Back to the window's own size and format for whoever draws into it next.
        let _ = self.window.set_buffers_geometry(0, 0, None);
    }
}

impl Egl {
    /// Gives the window buffers of `size` and draws into them through a new surface, keeping
    /// the context and everything made in it.
    fn remake_surface(&mut self, config: Handle, size: (u32, u32), visual: EGLint) -> Result<(), String> {
        // SAFETY: this object's display, surface and context; the context is let go of before
        // its surface is destroyed and made current again on the new one. A null surface left
        // by a failure is skipped by `Egl::drop`.
        unsafe {
            eglMakeCurrent(self.display, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            eglDestroySurface(self.display, self.surface);
            self.surface = ptr::null_mut();
            self.window
                .set_buffers_geometry(size.0 as i32, size.1 as i32, Some(visual.into()))
                .map_err(|e| format!("ANativeWindow_setBuffersGeometry: {e}"))?;
            self.surface = eglCreateWindowSurface(self.display, config, self.window.ptr().as_ptr().cast(), ptr::null());
            if self.surface.is_null() {
                return Err(format!("eglCreateWindowSurface: {:#x}", eglGetError()));
            }
            if eglMakeCurrent(self.display, self.surface, self.surface, self.context) == 0 {
                return Err(format!("eglMakeCurrent: {:#x}", eglGetError()));
            }
            // The swap interval belongs to the surface.
            eglSwapInterval(self.display, 0);
        }
        Ok(())
    }
}

/// A texture the passes draw into.
struct Target {
    texture: u32,
    framebuffer: u32,
    size: (u32, u32),
}

impl Target {
    /// `filter`: how the texture is read by the pass after.
    fn new(size: (u32, u32), format: u32, filter: i32) -> Result<Self, String> {
        let (mut texture, mut framebuffer) = (0, 0);
        // SAFETY: the context is current on this thread (the caller is `Gl::new`); the
        // out-pointers are to locals.
        let status = unsafe {
            glGenTextures(1, &mut texture);
            glBindTexture(GL_TEXTURE_2D, texture);
            glTexStorage2D(GL_TEXTURE_2D, 1, format, size.0 as i32, size.1 as i32);
            parameters(GL_TEXTURE_2D, filter);
            glGenFramebuffers(1, &mut framebuffer);
            glBindFramebuffer(GL_FRAMEBUFFER, framebuffer);
            glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
            glCheckFramebufferStatus(GL_FRAMEBUFFER)
        };
        if status != GL_FRAMEBUFFER_COMPLETE {
            return Err(format!("a {}x{} target is incomplete ({status:#x})", size.0, size.1));
        }
        Ok(Self { texture, framebuffer, size })
    }
}

/// Filtering and edge handling for the texture bound to `target`.
///
/// # Safety
///
/// The context is current on this thread.
unsafe fn parameters(target: u32, filter: i32) {
    // SAFETY: plain state changes on the bound texture.
    unsafe {
        glTexParameteri(target, GL_TEXTURE_MIN_FILTER, filter);
        glTexParameteri(target, GL_TEXTURE_MAG_FILTER, filter);
        glTexParameteri(target, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        glTexParameteri(target, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    }
}

/// A linked program. Its samplers are bound to texture units in the order given to
/// [`Program::new`].
struct Program(u32);

impl Program {
    /// `defines`: extra lines for this build of `fragment`.
    fn new(name: &str, defines: &str, fragment: &str, samplers: &[&CStr]) -> Result<Self, String> {
        Self::versioned(name, "#version 300 es", defines, fragment, samplers)
    }

    /// As [`Program::new`], for both stages at another GLSL `version` (linked stages share one).
    fn versioned(name: &str, version: &str, defines: &str, fragment: &str, samplers: &[&CStr]) -> Result<Self, String> {
        let header = motion::glsl_defines().replacen("#version 300 es", version, 1);
        let vertex = compile(GL_VERTEX_SHADER, &format!("{header}{VERTEX}")).map_err(|log| format!("quad.vert: {log}"))?;
        let fragment = compile(GL_FRAGMENT_SHADER, &format!("{header}{defines}{fragment}"))
            .map_err(|log| format!("{name}: {log}"))?;
        // SAFETY: the context is current; the shaders are the two just compiled. Deleting them
        // after attaching leaves them alive for as long as the program is.
        unsafe {
            let program = glCreateProgram();
            glAttachShader(program, vertex);
            glAttachShader(program, fragment);
            glLinkProgram(program);
            glDeleteShader(vertex);
            glDeleteShader(fragment);
            let mut linked = 0;
            glGetProgramiv(program, GL_LINK_STATUS, &mut linked);
            if linked == 0 {
                let mut log = [0 as c_char; 1024];
                glGetProgramInfoLog(program, log.len() as i32, ptr::null_mut(), log.as_mut_ptr());
                return Err(format!("{name}: {}", CStr::from_ptr(log.as_ptr()).to_string_lossy()));
            }
            glUseProgram(program);
            for (unit, sampler) in samplers.iter().enumerate() {
                glUniform1i(glGetUniformLocation(program, sampler.as_ptr()), unit as i32);
            }
            Ok(Self(program))
        }
    }

    /// Makes the program the one drawn with.
    fn select(&self) {
        // SAFETY: a program this context linked; the context is current.
        unsafe { glUseProgram(self.0) }
    }

    /// Sets a uniform of the selected program. A name the compiler removed is ignored.
    fn set(&self, name: &CStr, value: &[f32]) {
        // SAFETY: `name` is NUL-terminated; location -1 (no such uniform) is ignored by GL.
        unsafe {
            let location = glGetUniformLocation(self.0, name.as_ptr());
            match *value {
                [x] => glUniform1f(location, x),
                [x, y] => glUniform2f(location, x, y),
                [x, y, z, w] => glUniform4f(location, x, y, z, w),
                _ => {}
            }
        }
    }
}

fn compile(kind: u32, source: &str) -> Result<u32, String> {
    let source = CString::new(source).map_err(|_| "NUL in the source".to_string())?;
    // SAFETY: the context is current; one NUL-terminated string, so no lengths are needed.
    unsafe {
        let shader = glCreateShader(kind);
        glShaderSource(shader, 1, &source.as_ptr(), ptr::null());
        glCompileShader(shader);
        let mut compiled = 0;
        glGetShaderiv(shader, GL_COMPILE_STATUS, &mut compiled);
        if compiled == 0 {
            let mut log = [0 as c_char; 1024];
            glGetShaderInfoLog(shader, log.len() as i32, ptr::null_mut(), log.as_mut_ptr());
            glDeleteShader(shader);
            return Err(CStr::from_ptr(log.as_ptr()).to_string_lossy().into_owned());
        }
        Ok(shader)
    }
}

/// Binds `texture` to texture unit `unit`.
fn bind(unit: u32, target: u32, texture: u32) {
    // SAFETY: the context is current; a texture of this context, or one made for `target`.
    unsafe {
        glActiveTexture(GL_TEXTURE0 + unit);
        glBindTexture(target, texture);
    }
}

/// A decoded frame as a texture. The decoder's buffer stays out of circulation for as long as
/// this lives, so few are kept (see `framegen::MAX_IMAGES`).
pub(super) struct Held {
    texture: u32,
    egl_image: Handle,
    display: Handle,
    /// Where the picture lies in the buffer, as the shaders' `crop` and `bounds`.
    crop: [f32; 4],
    bounds: [f32; 4],
    /// The picture's size, and the buffer's: frames with the same ones can be compared.
    layout: [u32; 4],
    /// The presentation time the frame was queued with: `Shared::us` at `submit`.
    pub pts_us: u64,
    /// Tells this frame from every other, for the luma levels made from it.
    serial: u64,
    /// Declared last: the texture and the EGL image go first (in `drop`), the buffer after.
    _image: Image,
}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: on the thread whose context made the texture (a `Held` is not `Send`).
        // Whatever was drawn from the buffer is finished before it goes back to the decoder;
        // the image is destroyed before the `AImage` it was made from.
        unsafe {
            glFinish();
            glDeleteTextures(1, &self.texture);
            eglDestroyImageKHR(self.display, self.egl_image);
        }
    }
}

/// The SGSR pass (`docs/android-upscaling.md`): the picture drawn into `rgb` at the stream's
/// size, then enlarged and sharpened into the window at its own size, timed on the GPU.
struct Upscaler {
    program: Program,
    rgb: Target,
    /// Queries not in use, and those waiting for their result, oldest first.
    idle: Vec<u32>,
    waiting: VecDeque<u32>,
    budget: upscale::Budget,
    /// The last window was over budget (or measured nothing).
    failed: bool,
    /// Runs whatever the budget says, for measuring.
    forced: bool,
}

impl Upscaler {
    /// The pass for pictures of `size`, or why this context cannot run it: SGSR gathers four
    /// texels at once (`textureGather`, OpenGL ES 3.1), and its cost has to be measurable
    /// (`GL_EXT_disjoint_timer_query`) unless `forced`.
    fn new(size: (u32, u32), forced: bool) -> Result<Self, String> {
        let (mut major, mut minor) = (0, 0);
        // SAFETY: the context is current; two integer out-pointers.
        unsafe {
            glGetIntegerv(GL_MAJOR_VERSION, &mut major);
            glGetIntegerv(GL_MINOR_VERSION, &mut minor);
        }
        if (major, minor) < (3, 1) {
            return Err(format!("OpenGL ES {major}.{minor}, not 3.1 ({})", gl_string(GL_VERSION)));
        }
        let timed = gl_string(GL_EXTENSIONS).split_ascii_whitespace().any(|e| e == "GL_EXT_disjoint_timer_query");
        if !timed && !forced {
            return Err("no GL_EXT_disjoint_timer_query, so its cost cannot be measured".into());
        }
        let program = Program::versioned("sgsr1.frag", "#version 310 es", "", SGSR, &[c"ps0"])?;
        let rgb = Target::new(size, GL_RGBA8, GL_LINEAR)?;
        let idle = if timed {
            let mut idle = vec![0; QUERIES];
            // SAFETY: the context is current; room for as many names as asked for. Reading the
            // disjoint flag clears whatever it held from before.
            unsafe {
                glGenQueries(QUERIES as i32, idle.as_mut_ptr());
                glGetIntegerv(GL_GPU_DISJOINT_EXT, &mut 0);
            }
            idle
        } else {
            Vec::new()
        };
        // Neither changes for the context's life, and the program keeps them.
        let (w, h) = (size.0 as f32, size.1 as f32);
        program.select();
        program.set(c"flip", &[1.0]);
        // Texel size, then size in texels (the shader's `ViewportInfo`).
        program.set(c"ViewportInfo[0]", &[1.0 / w, 1.0 / h, w, h]);
        Ok(Self {
            program,
            rgb,
            idle,
            waiting: VecDeque::new(),
            budget: upscale::Budget::default(),
            failed: false,
            forced,
        })
    }

    /// Reads the results that are in, oldest first, into the budget.
    fn collect(&mut self) {
        let mut disjoint = None;
        while let Some(&query) = self.waiting.front() {
            let (mut available, mut elapsed_ns) = (0u32, 0u32);
            // SAFETY: a query this context made and ended; integer out-pointers.
            unsafe { glGetQueryObjectuiv(query, GL_QUERY_RESULT_AVAILABLE, &mut available) };
            if available == 0 {
                return;
            }
            // Read once there is a result, and reading clears it: it covers every result read
            // in this call.
            let disjoint = *disjoint.get_or_insert_with(|| {
                let mut flag = 0;
                // SAFETY: the context is current; an integer out-pointer.
                unsafe { glGetIntegerv(GL_GPU_DISJOINT_EXT, &mut flag) };
                flag
            });
            // SAFETY: as above; the result is in, so this does not wait.
            unsafe { glGetQueryObjectuiv(query, GL_QUERY_RESULT, &mut elapsed_ns) };
            self.waiting.pop_front();
            self.idle.push(query);
            // A disjoint operation (the GPU slept, its clock changed) since the flag was last
            // read makes these times meaningless: they are dropped.
            if disjoint == 0 && self.budget.record(elapsed_ns / 1000) == upscale::Verdict::Fails && !self.forced {
                self.failed = true;
            }
        }
    }
}

impl Drop for Upscaler {
    fn drop(&mut self) {
        let queries: Vec<u32> = self.idle.iter().chain(&self.waiting).copied().collect();
        // SAFETY: on the context's thread (the `Gl` that owns this drops it before its `Egl`);
        // names this context made.
        unsafe { glDeleteQueries(queries.len() as i32, queries.as_ptr()) };
    }
}

/// A `glGetString` value, or "" when there is none.
fn gl_string(name: u32) -> String {
    // SAFETY: the context is current; a static NUL-terminated string owned by GL, or null.
    unsafe {
        let value = glGetString(name);
        if value.is_null() { String::new() } else { CStr::from_ptr(value.cast()).to_string_lossy().into_owned() }
    }
}

/// How the upscale pass is doing, for the sink's owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct UpscaleState {
    /// The pass runs.
    pub on: bool,
    /// The last whole window's GPU time at the 95th percentile, in microseconds.
    pub p95_us: Option<u32>,
}

/// The context, the programs and the textures of one stream.
pub(super) struct Gl {
    /// The picture's size.
    size: (u32, u32),
    /// The window's buffers: the picture's size, or the window's own while upscaling.
    output: (u32, u32),
    /// The SGSR pass, while it runs. Dropped before `egl` (declared before it).
    upscaler: Option<Upscaler>,
    sizes: motion::Sizes,
    blit: Program,
    sample: Program,
    luma: Program,
    half: Program,
    /// Block matching for each level, finest first.
    matches: [Program; LEVELS],
    median: Program,
    warp: Program,
    /// The detector's samples, four to a pixel.
    sampled: Target,
    /// Luma levels for two frames, and the serial of the frame each set was made from.
    levels: [[Target; LEVELS]; 2],
    level_of: [u64; 2],
    /// Vectors of each level, finest first, and the finest ones smoothed.
    flow: [Target; LEVELS],
    smooth: Target,
    readback: Vec<u8>,
    serial: u64,
    /// A pass failed: no more generated frames from this context.
    broken: bool,
    /// Failures written to logcat so far, frames in a row the driver would not take, and
    /// frames in a row the window would not take.
    complaints: u32,
    refusals: u32,
    swap_failures: u32,
    presentation_time: bool,
    frame_times: Option<FrameTimes>,
    frame_ids: VecDeque<u64>,
    refresh_hz: f64,
    refresh_age: u32,
    /// Last: the context goes after everything made in it.
    egl: Egl,
}

impl Gl {
    /// A context on `window`, drawing pictures of `size`, with every program built: a device
    /// that cannot run one of them fails here, before the decoder is pointed away from the
    /// window. With `upscale` (the caller checked the window enlarges `size` enough), pictures
    /// are enlarged to the window's own size by the SGSR pass where this context can run it (see [`Gl::upscaling`]); `forced` runs it even when its
    /// cost cannot be measured.
    pub(super) fn new(window: NativeWindow, size: (u32, u32), upscale: bool, forced: bool) -> Result<Self, String> {
        // The window's own size: nobody has set its buffers' geometry (a context that did put
        // it back when dropped).
        let own = (window.width().max(0) as u32, window.height().max(0) as u32);
        // SAFETY: plain EGL calls with valid arguments; the default display.
        let display = unsafe { eglGetDisplay(ptr::null_mut()) };
        // SAFETY: as above; the version is not wanted.
        if display.is_null() || unsafe { eglInitialize(display, ptr::null_mut(), ptr::null_mut()) } == 0 {
            return Err("no EGL display".into());
        }
        // SAFETY: a static string owned by EGL, or null.
        let extensions = unsafe {
            let names = eglQueryString(display, EGL_EXTENSIONS);
            if names.is_null() { String::new() } else { CStr::from_ptr(names).to_string_lossy().into_owned() }
        };
        let has = |name: &str| extensions.split_ascii_whitespace().any(|e| e == name);
        for needed in ["EGL_KHR_image_base", "EGL_ANDROID_image_native_buffer", "EGL_ANDROID_get_native_client_buffer"] {
            if !has(needed) {
                return Err(format!("no {needed}"));
            }
        }
        let wanted = [
            EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT,
            EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
            EGL_RED_SIZE, 8,
            EGL_GREEN_SIZE, 8,
            EGL_BLUE_SIZE, 8,
            EGL_NONE,
        ];
        let (mut configs, mut count, mut visual) = ([ptr::null_mut(); 32], 0, 0);
        // SAFETY: a NONE-terminated list, and room for as many configs as are asked for.
        let chosen =
            unsafe { eglChooseConfig(display, wanted.as_ptr(), configs.as_mut_ptr(), configs.len() as EGLint, &mut count) };
        if chosen == 0 || count < 1 {
            return Err("no EGL config for OpenGL ES 3 on a window".into());
        }
        // The deepest come first (10 bits a colour where there are any); the passes are 8-bit.
        let offered = &configs[..(count as usize).min(configs.len())];
        let config = offered
            .iter()
            .copied()
            .find(|config| {
                let mut red = 0;
                // SAFETY: a config from the list just filled.
                unsafe { eglGetConfigAttrib(display, *config, EGL_RED_SIZE, &mut red) };
                red == 8
            })
            .unwrap_or(offered[0]);
        // SAFETY: the config just chosen.
        unsafe { eglGetConfigAttrib(display, config, EGL_NATIVE_VISUAL_ID, &mut visual) };
        // Buffers the size of the picture, which the compositor scales to the view as it does
        // the decoder's own; or the window's own size, for the upscale pass to fill. The
        // format is the one the config draws.
        let output = if upscale { own } else { size };
        window
            .set_buffers_geometry(output.0 as i32, output.1 as i32, Some(visual.into()))
            .map_err(|e| format!("ANativeWindow_setBuffersGeometry: {e}"))?;
        let mut egl = Egl { display, surface: ptr::null_mut(), context: ptr::null_mut(), window };
        let version = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
        // SAFETY: a live window, whose reference `egl` holds for longer than the surface; a
        // NONE-terminated list. Failing calls leave null handles, which `Egl::drop` skips.
        unsafe {
            egl.surface = eglCreateWindowSurface(display, config, egl.window.ptr().as_ptr().cast(), ptr::null());
            if egl.surface.is_null() {
                return Err(format!("eglCreateWindowSurface: {:#x}", eglGetError()));
            }
            egl.context = eglCreateContext(display, config, ptr::null_mut(), version.as_ptr());
            if egl.context.is_null() {
                return Err(format!("eglCreateContext: {:#x}", eglGetError()));
            }
            if eglMakeCurrent(display, egl.surface, egl.surface, egl.context) == 0 {
                return Err(format!("eglMakeCurrent: {:#x}", eglGetError()));
            }
            // A swap hands the frame over and returns: when each frame is shown is this
            // module's caller's business (it wakes shortly before each slot), and a swap that
            // waited for the display would add a frame or two of standing delay. The price: a
            // frame handed over before the compositor took the one before replaces it.
            eglSwapInterval(display, 0);
            glDisable(GL_BLEND);
            glDisable(GL_DEPTH_TEST);
            glDisable(GL_DITHER);
            glPixelStorei(GL_PACK_ALIGNMENT, 1);
            // Drawing without one is an error in a core context; no attributes are used.
            let mut vertices = 0;
            glGenVertexArrays(1, &mut vertices);
            glBindVertexArray(vertices);
        }
        let upscaler = if upscale {
            match Upscaler::new(size, forced) {
                Ok(upscaler) => {
                    log(&format!("upscaling {}x{} to {}x{}", size.0, size.1, output.0, output.1));
                    Some(upscaler)
                }
                Err(why) => {
                    log(&format!("no upscaling: {why}"));
                    None
                }
            }
        } else {
            None
        };
        // Without the pass, back to buffers the picture's size, on a new surface: one made
        // current may already hold a buffer of the old size.
        let output = if upscaler.is_some() { output } else { size };
        if upscale && upscaler.is_none() {
            egl.remake_surface(config, output, visual)?;
        }
        let frame_times = has("EGL_ANDROID_get_frame_timestamps").then(|| frame_times(&egl)).flatten();

        let sizes = motion::sizes(size.0, size.1);
        let (across, down) = dedup::sampled_size((size.0 as usize, size.1 as usize));
        let sampled = Target::new((across.div_ceil(4) as u32, down as u32), GL_RGBA8, GL_NEAREST)?;
        let level = |n: usize| Target::new(sizes.luma[n], GL_R8, GL_LINEAR);
        let levels = [[level(0)?, level(1)?, level(2)?], [level(0)?, level(1)?, level(2)?]];
        let vectors = |n: usize| Target::new(sizes.flow[n], GL_RGBA8, GL_NEAREST);
        let flow = [vectors(0)?, vectors(1)?, vectors(2)?];
        // Read between blocks by the full-size pass.
        let smooth = Target::new(sizes.flow[0], GL_RGBA8, GL_LINEAR)?;
        let pair = [c"earlier", c"later", c"coarse"];
        let coarse = format!("#define RADIUS {}\n", motion::COARSE_RADIUS);
        let this = Self {
            size,
            output,
            upscaler,
            sizes,
            blit: Program::new("blit.frag", "", BLIT, &[c"frame"])?,
            sample: Program::new("sample.frag", "", SAMPLE, &[c"frame"])?,
            luma: Program::new("luma.frag", "", LUMA, &[c"frame"])?,
            half: Program::new("half.frag", "", HALF, &[c"finer"])?,
            matches: [
                Program::new("match.frag (finest)", "#define CROSS\n#define REFINE\n", MATCH, &pair)?,
                Program::new("match.frag (middle)", "#define RADIUS 1\n#define REFINE\n", MATCH, &pair)?,
                Program::new("match.frag (coarsest)", &coarse, MATCH, &pair)?,
            ],
            median: Program::new("median.frag", "", MEDIAN, &[c"flow"])?,
            warp: Program::new("warp.frag", "", WARP, &[c"earlier", c"later", c"flow", c"luma_earlier", c"luma_later"])?,
            sampled,
            levels,
            level_of: [0; 2],
            flow,
            smooth,
            readback: Vec::new(),
            serial: 0,
            broken: false,
            complaints: 0,
            refusals: 0,
            swap_failures: 0,
            presentation_time: has("EGL_ANDROID_presentation_time"),
            frame_times,
            frame_ids: VecDeque::with_capacity(FRAME_IDS),
            refresh_hz: REFRESH_HZ,
            refresh_age: 0,
            egl,
        };
        // SAFETY: the context is current.
        match unsafe { glGetError() } {
            0 => Ok(this),
            error => Err(format!("OpenGL error {error:#x} while setting up")),
        }
    }

    /// Writes a failure to logcat, the first few times.
    fn complain(&mut self, what: &str, code: i64) {
        if self.complaints < COMPLAINTS {
            self.complaints += 1;
            log(&format!("framegen: {what} ({code:#x})"));
        }
    }

    /// The driver has refused so many frames in a row as textures, or the window so many
    /// swaps, that this way of showing the stream does not work on this device.
    pub(super) fn refused(&self) -> bool {
        self.refusals >= REFUSALS || self.swap_failures >= REFUSALS
    }

    /// Takes a frame from the decoder as a texture. `None` when the driver refuses the buffer.
    pub(super) fn hold(&mut self, image: Image) -> Option<Held> {
        let Ok(buffer) = image.hardware_buffer() else {
            self.refusals += 1;
            self.complain("a decoded frame has no hardware buffer", 0);
            return None;
        };
        let described = buffer.describe();
        let (wide, high) = (described.width.max(1), described.height.max(1));
        // The picture within the buffer; right and bottom are one past the last pixel. Without
        // a usable rectangle it starts at the buffer's top left. Never more than the stream's
        // size: some decoders give the whole buffer, padding rows included.
        let (left, top, right, bottom) = image
            .crop_rect()
            .ok()
            .map(|r| (r.left.max(0) as u32, r.top.max(0) as u32, r.right.max(0) as u32, r.bottom.max(0) as u32))
            .filter(|&(l, t, r, b)| l < r && t < b && r <= wide && b <= high)
            .unwrap_or((0, 0, wide, high));
        let (right, bottom) = (right.min(left + self.size.0), bottom.min(top + self.size.1));
        let (w, h) = (wide as f32, high as f32);
        // The last pixels' centres, or half a pixel further in where padding follows: chroma
        // has half the rows and columns, and would be blended with the padding's.
        let inset = |edge: u32, end: u32| if edge < end { 1.0 } else { 0.5 };
        let pts_us = image.timestamp().map_or(0, |ns| ns.max(0) as u64 / 1000);
        let attributes = [EGL_IMAGE_PRESERVED_KHR, EGL_TRUE, EGL_NONE];
        let mut texture = 0;
        // SAFETY: `buffer` belongs to `image`, which the `Held` keeps for longer than the EGL
        // image made from it; the context is current and the list is NONE-terminated.
        let egl_image = unsafe {
            let client = eglGetNativeClientBufferANDROID(buffer.as_ptr().cast());
            let egl_image = eglCreateImageKHR(
                self.egl.display,
                ptr::null_mut(),
                EGL_NATIVE_BUFFER_ANDROID,
                client,
                attributes.as_ptr(),
            );
            if egl_image.is_null() {
                let error = eglGetError();
                self.refusals += 1;
                self.complain("the driver would not take a decoded frame as an image", error.into());
                return None;
            }
            glGenTextures(1, &mut texture);
            glActiveTexture(GL_TEXTURE0);
            glBindTexture(GL_TEXTURE_EXTERNAL_OES, texture);
            // Errors from before are not this call's (there are a handful of flags at most).
            for _ in 0..16 {
                if glGetError() == 0 {
                    break;
                }
            }
            glEGLImageTargetTexture2DOES(GL_TEXTURE_EXTERNAL_OES, egl_image);
            let error = glGetError();
            if error != 0 {
                // Not a texture: drawn, it would be black.
                glDeleteTextures(1, &texture);
                eglDestroyImageKHR(self.egl.display, egl_image);
                self.refusals += 1;
                self.complain("the driver would not take a decoded frame as a texture", error.into());
                return None;
            }
            parameters(GL_TEXTURE_EXTERNAL_OES, GL_LINEAR);
            egl_image
        };
        self.serial += 1;
        self.refusals = 0;
        Some(Held {
            texture,
            egl_image,
            display: self.egl.display,
            crop: [left as f32 / w, top as f32 / h, (right - left) as f32 / w, (bottom - top) as f32 / h],
            bounds: [
                (left as f32 + 0.5) / w,
                (top as f32 + 0.5) / h,
                (right as f32 - inset(right, wide)) / w,
                (bottom as f32 - inset(bottom, high)) / h,
            ],
            layout: [right - left, bottom - top, wide, high],
            pts_us,
            serial: self.serial,
            _image: image,
        })
    }

    /// A picture can be made in front of `frame`: it has the size the textures were made for,
    /// and no pass has failed.
    pub(super) fn able(&self, frame: &Held) -> bool {
        !self.broken && (frame.layout[0], frame.layout[1]) == self.size
    }

    /// Draws the selected program into `target`, or into the window.
    fn draw(&self, target: Option<&Target>) {
        let (framebuffer, size) = target.map_or((0, self.output), |t| (t.framebuffer, t.size));
        // SAFETY: the context is current; a framebuffer of this context or the window's. The
        // vertex shader makes the triangle from the vertex number alone.
        unsafe {
            glBindFramebuffer(GL_FRAMEBUFFER, framebuffer);
            glViewport(0, 0, size.0 as i32, size.1 as i32);
            glDrawArrays(GL_TRIANGLES, 0, 3);
        }
    }

    /// Selects `program` to read `frame` in texture unit 0.
    fn reading(&self, program: &Program, frame: &Held, to_window: bool) {
        program.select();
        program.set(c"flip", &[if to_window { 1.0 } else { 0.0 }]);
        program.set(c"crop", &frame.crop);
        program.set(c"bounds", &frame.bounds);
        bind(0, GL_TEXTURE_EXTERNAL_OES, frame.texture);
    }

    /// Draws `frame` into the window's back buffer, through the upscale pass while it runs.
    pub(super) fn blit(&mut self, frame: &Held) {
        let Some(rgb) = self.upscaler.as_ref().map(|u| &u.rgb) else {
            self.reading(&self.blit, frame, true);
            self.draw(None);
            return;
        };
        self.reading(&self.blit, frame, false);
        self.draw(Some(rgb));
        self.upscale();
    }

    /// The SGSR pass: the picture in the upscaler's `rgb` target into the window's back
    /// buffer, timed on the GPU now and then. Nothing without an upscaler.
    pub(super) fn upscale(&mut self) {
        let query = {
            let Some(up) = self.upscaler.as_mut() else {
                return;
            };
            up.collect();
            let query = if up.budget.time_this() { up.idle.pop() } else { None };
            up.program.select();
            bind(0, GL_TEXTURE_2D, up.rgb.texture);
            if let Some(query) = query {
                // SAFETY: the context is current; a query this context made, not active.
                unsafe { glBeginQuery(GL_TIME_ELAPSED_EXT, query) };
            }
            query
        };
        self.draw(None);
        if let Some(query) = query {
            // SAFETY: as above; the query begun just before.
            unsafe { glEndQuery(GL_TIME_ELAPSED_EXT) };
            if let Some(up) = self.upscaler.as_mut() {
                up.waiting.push_back(query);
            }
        }
    }

    /// Whether the upscale pass runs, and how its GPU time stands.
    pub(super) fn upscale_state(&self) -> UpscaleState {
        self.upscaler
            .as_ref()
            .map_or_else(UpscaleState::default, |u| UpscaleState { on: true, p95_us: u.budget.p95_us() })
    }

    /// The upscale pass runs in this context.
    pub(super) fn upscaling(&self) -> bool {
        self.upscaler.is_some()
    }

    /// The upscale pass took longer than its budget over a whole window: the sink is to open
    /// the decoder again without it.
    pub(super) fn over_budget(&self) -> bool {
        self.upscaler.as_ref().is_some_and(|u| u.failed)
    }

    /// What `frame` is next to the last new picture `detector` saw.
    pub(super) fn look(&mut self, detector: &mut Detector, frame: &Held) -> Seen {
        if (frame.layout[0], frame.layout[1]) != self.size {
            detector.reset();
            return Seen::default();
        }
        let size = (self.size.0 as usize, self.size.1 as usize);
        let (across, down) = dedup::sampled_size(size);
        let packed = self.sampled.size.0 as usize * 4;
        self.reading(&self.sample, frame, false);
        self.sample.set(c"size", &[self.size.0 as f32, self.size.1 as f32]);
        self.draw(Some(&self.sampled));
        self.readback.resize(packed * down, 0);
        // SAFETY: the target just drawn is the framebuffer bound; the buffer holds its
        // width x height RGBA pixels, rows packed without padding (`GL_PACK_ALIGNMENT` 1).
        let read = unsafe {
            glReadPixels(
                0,
                0,
                self.sampled.size.0 as i32,
                down as i32,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                self.readback.as_mut_ptr().cast(),
            );
            glGetError()
        };
        if read != 0 {
            self.complain("reading back the detector's samples failed", read.into());
            detector.reset();
            return Seen::default();
        }
        let rows = &self.readback;
        detector.look_sampled(size, |samples| {
            for row in rows.chunks_exact(packed) {
                samples.extend_from_slice(&row[..across]);
            }
        })
    }

    /// The set of luma levels made from `frame`, making them when there is none. `spare` is a
    /// set that must stay as it is.
    fn levels_of(&mut self, frame: &Held, spare: Option<usize>) -> usize {
        if let Some(set) = self.level_of.iter().position(|serial| *serial == frame.serial) {
            return set;
        }
        let set = if spare == Some(0) { 1 } else { 0 };
        self.level_of[set] = frame.serial;
        self.reading(&self.luma, frame, false);
        self.luma.set(c"pixel", &[1.0 / self.size.0 as f32, 1.0 / self.size.1 as f32]);
        self.draw(Some(&self.levels[set][0]));
        self.half.select();
        self.half.set(c"flip", &[0.0]);
        for level in 1..LEVELS {
            bind(0, GL_TEXTURE_2D, self.levels[set][level - 1].texture);
            self.draw(Some(&self.levels[set][level]));
        }
        set
    }

    /// Draws the picture halfway between `earlier` and `later` into the window's back buffer
    /// and waits for the GPU to finish it, so the caller's clock measures the work. False when
    /// that cannot be done; the back buffer is then to be drawn over.
    pub(super) fn interpolate(&mut self, earlier: &Held, later: &Held) -> bool {
        if !self.able(later) || earlier.layout != later.layout {
            return false;
        }
        let kept = self.level_of.iter().position(|serial| *serial == later.serial);
        let before = self.levels_of(earlier, kept);
        let after = self.levels_of(later, Some(before));
        // Coarsest first; each level starts from the vectors of the one above.
        for level in (0..LEVELS).rev() {
            let program = &self.matches[level];
            let (w, h) = self.sizes.luma[level];
            program.select();
            program.set(c"flip", &[0.0]);
            program.set(c"px", &[1.0 / w as f32, 1.0 / h as f32]);
            bind(0, GL_TEXTURE_2D, self.levels[before][level].texture);
            bind(1, GL_TEXTURE_2D, self.levels[after][level].texture);
            if level + 1 < LEVELS {
                bind(2, GL_TEXTURE_2D, self.flow[level + 1].texture);
            }
            self.draw(Some(&self.flow[level]));
        }
        self.median.select();
        self.median.set(c"flip", &[0.0]);
        bind(0, GL_TEXTURE_2D, self.flow[0].texture);
        self.draw(Some(&self.smooth));

        // Into the window, or into the upscaler's target for the caller to enlarge
        // ([`Gl::upscale`]) once it has timed this.
        let rgb = self.upscaler.as_ref().map(|u| u.rgb.framebuffer);
        self.reading(&self.warp, later, rgb.is_none());
        let (w, h) = self.sizes.luma[0];
        self.warp.set(c"cell", &[1.0 / w as f32, 1.0 / h as f32]);
        bind(0, GL_TEXTURE_EXTERNAL_OES, earlier.texture);
        bind(1, GL_TEXTURE_EXTERNAL_OES, later.texture);
        bind(2, GL_TEXTURE_2D, self.smooth.texture);
        bind(3, GL_TEXTURE_2D, self.levels[before][0].texture);
        bind(4, GL_TEXTURE_2D, self.levels[after][0].texture);
        self.draw(self.upscaler.as_ref().map(|u| &u.rgb));
        // SAFETY: the context is current.
        let error = unsafe {
            glFinish();
            glGetError()
        };
        if error != 0 {
            self.broken = true;
            self.complain("making a frame failed, no more are made", error.into());
        }
        error == 0
    }

    /// Hands the back buffer to the compositor, to be shown at `at` (seconds on
    /// `CLOCK_MONOTONIC`) where the device takes a time. False when the window refused it.
    pub(super) fn swap(&mut self, at: f64) -> bool {
        let (display, surface) = (self.egl.display, self.egl.surface);
        // SAFETY: this context's display and surface, current on this thread; the function
        // pointers were looked up for this display's extension.
        let error = unsafe {
            if let Some(times) = self.frame_times {
                let mut id = 0;
                if (times.next_frame_id)(display, surface, &mut id) != 0 {
                    if self.frame_ids.len() == FRAME_IDS {
                        self.frame_ids.pop_front();
                    }
                    self.frame_ids.push_back(id);
                }
            }
            if self.presentation_time {
                // The time stays set on the window, so every frame gives its own.
                eglPresentationTimeANDROID(display, surface, (at * 1e9) as i64);
            }
            if eglSwapBuffers(display, surface) != 0 { 0 } else { eglGetError() }
        };
        if error != 0 {
            self.swap_failures += 1;
            self.complain("the window would not take a frame", error.into());
        } else {
            self.swap_failures = 0;
        }
        error == 0
    }

    /// The last time a frame of this window reached the screen, in seconds on
    /// `CLOCK_MONOTONIC`; 0 when the device does not say or nothing recent is known. It gives
    /// `Pacer::place` the phase of the display's refresh.
    pub(super) fn last_shown(&self, now: f64) -> f64 {
        let Some(times) = self.frame_times else {
            return 0.0;
        };
        let name = [EGL_DISPLAY_PRESENT_TIME_ANDROID];
        for id in self.frame_ids.iter().rev() {
            let mut at = [0i64];
            // SAFETY: one name and room for one value; an id this surface gave out.
            let known = unsafe {
                (times.frame_timestamps)(self.egl.display, self.egl.surface, *id, 1, name.as_ptr(), at.as_mut_ptr())
            };
            let at = at[0] as f64 / 1e9;
            // Pending and invalid times are negative. Anything else must be a moment just
            // past on this clock, or it is no use as a phase.
            if known != 0 && at > 0.0 && at <= now + 0.1 && now - at < 1.0 {
                return at;
            }
        }
        0.0
    }

    /// The display's refresh rate, asked of the compositor now and then.
    pub(super) fn refresh_hz(&mut self) -> f64 {
        if self.refresh_age == 0
            && let Some(times) = self.frame_times
        {
            let (name, mut interval) = ([EGL_COMPOSITE_INTERVAL_ANDROID], [0i64]);
            // SAFETY: one name and room for one value.
            let known = unsafe {
                (times.compositor_timing)(self.egl.display, self.egl.surface, 1, name.as_ptr(), interval.as_mut_ptr())
            };
            // Between 24 and 250 Hz, or it is not a refresh interval.
            if known != 0 && (4_000_000..=42_000_000).contains(&interval[0]) {
                self.refresh_hz = 1e9 / interval[0] as f64;
            }
        }
        self.refresh_age = (self.refresh_age + 1) % REFRESH_POLL;
        self.refresh_hz
    }
}

/// Looks up `EGL_ANDROID_get_frame_timestamps` and switches it on for the surface.
fn frame_times(egl: &Egl) -> Option<FrameTimes> {
    let find = |name: &CStr| {
        // SAFETY: a NUL-terminated name; null when the function is not there.
        let found = unsafe { eglGetProcAddress(name.as_ptr()) };
        (!found.is_null()).then_some(found)
    };
    let (next, stamps, timing) = (
        find(c"eglGetNextFrameIdANDROID")?,
        find(c"eglGetFrameTimestampsANDROID")?,
        find(c"eglGetCompositorTimingANDROID")?,
    );
    // SAFETY: the signatures are the extension's (Khronos registry,
    // EGL_ANDROID_get_frame_timestamps): EGLuint64KHR is u64, EGLnsecsANDROID is i64. The
    // attribute is the one the extension adds to window surfaces.
    unsafe {
        if eglSurfaceAttrib(egl.display, egl.surface, EGL_TIMESTAMPS_ANDROID, EGL_TRUE) == 0 {
            return None;
        }
        Some(FrameTimes {
            next_frame_id: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle, Handle, *mut u64) -> EGLBoolean>(next),
            frame_timestamps: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, Handle, u64, EGLint, *const EGLint, *mut i64) -> EGLBoolean,
            >(stamps),
            compositor_timing: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, Handle, EGLint, *const EGLint, *mut i64) -> EGLBoolean,
            >(timing),
        })
    }
}
