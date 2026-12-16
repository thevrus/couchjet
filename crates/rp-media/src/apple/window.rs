//! The macOS play window around a `CAMetalLayer`, for `rp play` and the examples (the real app
//! brings its own window and only hands over the layer).
//!
//! AppKit is main-thread only, so the pattern is:
//!
//! ```no_run
//! # use rp_media::apple::{VtMetalSink, window::{Window, run_app}};
//! # use std::sync::{Arc, atomic::{AtomicBool, Ordering::Relaxed}};
//! // main thread
//! let window = Window::open("rp", 1280.0, 720.0)?;
//! // SAFETY: the window's own live CAMetalLayer.
//! let sink = unsafe { VtMetalSink::with_layer(window.layer_ptr())? };
//! let done = Arc::new(AtomicBool::new(false));
//! let finished = done.clone();
//! std::thread::spawn(move || {
//!     let mut sink = sink; // the sink is Send: configure / submit from this thread
//!     # let _ = &mut sink;
//!     finished.store(true, Relaxed);
//! });
//! // Main thread pumps AppKit; returns when the window closes, on ⌘Q, or once `done` is set.
//! let _ended = run_app(move || done.load(Relaxed))?;
//! # Ok::<(), rp_media::Error>(())
//! ```
//!
//! - The layer's `drawableSize` follows view bounds × `backingScaleFactor` (resize, full screen,
//!   moving between displays).
//! - ⌘F toggles full screen. ⌘Q, a system quit and closing a window end [`run_app`] instead of
//!   the process, so the caller can shut its session down cleanly.
//!
//! Only [`Window`] and [`run_app`] need the main thread. Everything on the sink, present
//! included, runs elsewhere.

use std::cell::{Cell, OnceCell};
use std::ffi::c_void;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSApplicationTerminateReply,
    NSBackingStoreType, NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowDelegate, NSWindowOcclusionState, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSString, NSTimer};
use objc2_quartz_core::{CALayer, CAMetalLayer};

use crate::{Error, Result};

const NOT_MAIN: Error = Error::Unsupported("AppKit windows need the main thread");

/// How often [`run_app`] asks its `done` hook.
const DONE_POLL_S: f64 = 0.1;

/// Why [`run_app`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// A [`Window`] was closed.
    WindowClosed,
    /// ⌘Q, the menu's Quit, or a system / AppleEvent quit.
    Quit,
    /// The `done` hook returned true.
    Done,
}

thread_local! {
    /// The first reason the running [`run_app`] was asked to stop (main thread only).
    static ENDED: Cell<Option<Ended>> = const { Cell::new(None) };
    /// Keeps `terminate:` from killing the process; the application holds its delegate weakly.
    static APP_DELEGATE: OnceCell<Retained<AppDelegate>> = const { OnceCell::new() };
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; `AppDelegate` does not implement Drop.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    struct AppDelegate;

    // SAFETY: no safety requirements.
    unsafe impl NSObjectProtocol for AppDelegate {}

    // SAFETY: signatures match NSApplicationDelegate.
    unsafe impl NSApplicationDelegate for AppDelegate {
        /// ⌘Q: never let AppKit `exit()`; stop the loop so the caller disconnects cleanly.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _sender: &NSApplication) -> NSApplicationTerminateReply {
            stop(self.mtm(), Ended::Quit);
            NSApplicationTerminateReply::TerminateCancel
        }
    }
);

impl AppDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: NSObject's `init` signature.
        unsafe { msg_send![super(this), init] }
    }
}

struct Ivars {
    window: OnceCell<Retained<NSWindow>>,
    view: OnceCell<Retained<NSView>>,
    layer: OnceCell<Retained<CAMetalLayer>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; `WindowDelegate` does not implement Drop.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct WindowDelegate;

    // SAFETY: no safety requirements.
    unsafe impl NSObjectProtocol for WindowDelegate {}

    // SAFETY: signatures match NSWindowDelegate.
    unsafe impl NSWindowDelegate for WindowDelegate {
        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _n: &NSNotification) {
            self.update_drawable();
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn window_did_change_backing(&self, _n: &NSNotification) {
            self.update_drawable();
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _n: &NSNotification) {
            stop(self.mtm(), Ended::WindowClosed);
        }
    }
);

impl WindowDelegate {
    fn new(mtm: MainThreadMarker, window: &Retained<NSWindow>, view: Retained<NSView>, layer: &Retained<CAMetalLayer>) -> Retained<Self> {
        let ivars = Ivars { window: OnceCell::new(), view: OnceCell::new(), layer: OnceCell::new() };
        let _ = ivars.window.set(window.clone());
        let _ = ivars.view.set(view);
        let _ = ivars.layer.set(layer.clone());
        let this = Self::alloc(mtm).set_ivars(ivars);
        // SAFETY: NSObject's `init` signature.
        unsafe { msg_send![super(this), init] }
    }

    /// drawableSize = view bounds × backing scale.
    fn update_drawable(&self) {
        let iv = self.ivars();
        let (Some(w), Some(v), Some(l)) = (iv.window.get(), iv.view.get(), iv.layer.get()) else { return };
        let b = v.bounds();
        let scale = w.backingScaleFactor();
        l.setFrame(b);
        l.setContentsScale(scale);
        l.setDrawableSize(CGSize::new((b.size.width * scale).max(1.0), (b.size.height * scale).max(1.0)));
    }
}

/// A titled, resizable window whose content view hosts a `CAMetalLayer`. Main-thread only (it is
/// neither `Send` nor `Sync`); dropping it closes the window.
pub struct Window {
    window: Retained<NSWindow>,
    layer: Retained<CAMetalLayer>,
    _delegate: Retained<WindowDelegate>,
}

impl Window {
    /// Opens a `width` × `height` point window that keeps that shape when resized and can go full
    /// screen, and brings the app to the front. Must be called on the main thread. Closing the
    /// window makes [`run_app`] return.
    pub fn open(title: &str, width: f64, height: f64) -> Result<Self> {
        let mtm = MainThreadMarker::new().ok_or(NOT_MAIN)?;
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        app.setMainMenu(Some(&main_menu(mtm, title)));
        APP_DELEGATE.with(|d| {
            let d = d.get_or_init(|| AppDelegate::new(mtm));
            app.setDelegate(Some(ProtocolObject::from_ref(&**d)));
        });

        let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(width, height));
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::Miniaturizable;
        // SAFETY: plain initialiser with valid arguments, on the main thread.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we hold a strong reference, so AppKit must not also release on close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(title));
        window.setContentAspectRatio(CGSize::new(width, height));
        window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);

        // Layer-hosting view: set the layer first, then ask for layer backing.
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect);
        let layer = CAMetalLayer::new();
        let as_layer: &CALayer = &layer;
        view.setLayer(Some(as_layer));
        view.setWantsLayer(true);
        window.setContentView(Some(&view));

        let delegate = WindowDelegate::new(mtm, &window, view, &layer);
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        delegate.update_drawable();

        window.center();
        window.makeKeyAndOrderFront(None);
        // `activate()` alone is a request another active app may ignore, which leaves the window
        // behind that app's windows (and a covered Metal layer is composited differently, or
        // not at all). A video window the user just asked for should come up in front.
        window.orderFrontRegardless();
        #[allow(deprecated)] // no non-deprecated call forces activation
        app.activateIgnoringOtherApps(true);
        Ok(Self { window, layer, _delegate: delegate })
    }

    /// The window's `CAMetalLayer *`, for [`VtMetalSink::with_layer`](super::VtMetalSink::with_layer).
    /// Valid while the window (or a sink built from it) is alive.
    pub fn layer_ptr(&self) -> *mut c_void {
        Retained::as_ptr(&self.layer).cast_mut().cast()
    }

    /// Minimises the window to the Dock (main thread, like every `Window` method).
    pub fn miniaturize(&self) {
        self.window.miniaturize(None);
    }

    /// Brings a minimised window back.
    pub fn deminiaturize(&self) {
        self.window.deminiaturize(None);
    }

    /// The highest refresh rate of the window's screen in Hz (120 on ProMotion), if it has one.
    pub fn screen_max_fps(&self) -> Option<isize> {
        self.window.screen().map(|s| s.maximumFramesPerSecond())
    }

    /// The content area as `[x, y, width, height]` in points, `y` measured down from the top of
    /// the window's screen, plus the backing scale: where the picture sits in a screen capture.
    pub fn content_rect(&self) -> Option<([f64; 4], f64)> {
        let screen = self.window.screen()?.frame();
        let content = self.window.contentRectForFrameRect(self.window.frame());
        let top = screen.origin.y + screen.size.height;
        let rect = [
            content.origin.x - screen.origin.x,
            top - (content.origin.y + content.size.height),
            content.size.width,
            content.size.height,
        ];
        Some((rect, self.window.backingScaleFactor()))
    }

    /// False when no part of the window is on screen (covered, minimised, on another Space).
    pub fn is_visible(&self) -> bool {
        self.window.occlusionState().contains(NSWindowOcclusionState::Visible)
    }

    /// True when this app is the active one and the window is its key window: nothing of another
    /// app is in front of it.
    pub fn is_frontmost(&self) -> bool {
        let app = NSApplication::sharedApplication(self.window.mtm());
        app.isActive() && self.window.isKeyWindow()
    }

    /// The window number, e.g. for `screencapture -l`.
    pub fn number(&self) -> isize {
        self.window.windowNumber()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.window.setDelegate(None);
        self.window.close();
    }
}

/// Runs the AppKit event loop on the calling (main) thread until a [`Window`] is closed, the user
/// quits (⌘Q), or `done` returns true (asked every 100 ms), and says which.
pub fn run_app(done: impl Fn() -> bool + Send + 'static) -> Result<Ended> {
    let mtm = MainThreadMarker::new().ok_or(NOT_MAIN)?;
    ENDED.set(None);
    let tick = RcBlock::new(move |_: NonNull<NSTimer>| {
        if done() {
            // The timer fires on the main run loop it was scheduled on.
            if let Some(mtm) = MainThreadMarker::new() {
                stop(mtm, Ended::Done);
            }
        }
    });
    // SAFETY: the block is `Send` (its only capture is `done: Send`); the timer retains it.
    let timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(DONE_POLL_S, true, &tick) };
    NSApplication::sharedApplication(mtm).run();
    timer.invalidate();
    Ok(ENDED.take().unwrap_or(Ended::Quit))
}

/// Runs `work` on the main thread, from any thread, the next time [`run_app`] turns its loop.
/// This is how a session thread touches the [`Window`] or ends the app.
pub fn run_on_main<F: FnOnce() + Send + 'static>(work: F) {
    // objc2 0.3 has no binding for these two in the crates this module already uses; declared
    // from <dispatch/queue.h> (`dispatch_get_main_queue()` is a macro for `&_dispatch_main_q`).
    unsafe extern "C" {
        static _dispatch_main_q: c_void;
        fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    }
    extern "C" fn trampoline<F: FnOnce()>(context: *mut c_void) {
        // SAFETY: `context` is the `Box<F>` leaked below, and libdispatch calls this once.
        let work = unsafe { Box::from_raw(context.cast::<F>()) };
        work();
    }
    let context = Box::into_raw(Box::new(work));
    // SAFETY: the main queue is a process-lifetime global; `trampoline::<F>` takes back
    // ownership of `context` exactly once; `F: Send` lets it cross to the main thread.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, context.cast(), trampoline::<F>) };
}

/// Makes [`run_app`] return, remembering the first `why` it was asked for.
fn stop(mtm: MainThreadMarker, why: Ended) {
    if ENDED.get().is_some() {
        return;
    }
    ENDED.set(Some(why));
    let app = NSApplication::sharedApplication(mtm);
    app.stop(None);
    // `stop:` only takes effect once the loop handles another event; give it one.
    let wake = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined,
        CGPoint::new(0.0, 0.0),
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        0,
        0,
        0,
    );
    if let Some(wake) = wake {
        app.postEvent_atStart(&wake, true);
    }
}

/// App menu with Toggle Full Screen (⌘F) and Quit (⌘Q). Both actions go to the responder chain
/// (the key window for `toggleFullScreen:`, the application for `terminate:`, which the app
/// delegate turns into a stop).
fn main_menu(mtm: MainThreadMarker, title: &str) -> Retained<NSMenu> {
    let bar = NSMenu::new(mtm);
    let app_item = NSMenuItem::new(mtm);
    let app_menu = NSMenu::new(mtm);
    // SAFETY: plain initialisers; the selectors are AppKit's standard responder actions.
    unsafe {
        let fs = NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str("Toggle Full Screen"),
            Some(sel!(toggleFullScreen:)),
            &NSString::from_str("f"),
        );
        app_menu.addItem(&fs);
        let quit = NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(&format!("Quit {title}")),
            Some(sel!(terminate:)),
            &NSString::from_str("q"),
        );
        app_menu.addItem(&quit);
    }
    app_item.setSubmenu(Some(&app_menu));
    bar.addItem(&app_item);
    bar
}
