//! The `rp play` window (macOS): NSApplication + one NSWindow whose content view hosts a
//! `CAMetalLayer` for the video sink. Main thread only.
//!
//! - The layer's `drawableSize` follows view bounds x `backingScaleFactor` (resize, full screen,
//!   moving between displays).
//! - Cmd+F toggles full screen; Cmd+Q and closing the window set `quit` and stop the run loop.
//!   The caller then joins the network thread, which sends Takion DISCONNECT and closes ctrl.
//! - A 100 ms timer stops the run loop when the network thread finishes on its own.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSApplicationTerminateReply, NSBackingStoreType,
    NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSTimer, ns_string};
use objc2_quartz_core::CAMetalLayer;
use std::cell::{Cell, OnceCell};
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const CONTENT_W: f64 = 1280.0;
const CONTENT_H: f64 = 720.0;

#[derive(Default)]
struct Ivars {
    window: OnceCell<Retained<NSWindow>>,
    view: OnceCell<Retained<NSView>>,
    layer: OnceCell<Retained<CAMetalLayer>>,
    quit: OnceCell<Arc<AtomicBool>>,
    done: OnceCell<Arc<AtomicBool>>,
    stopping: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; `Delegate` does not implement Drop.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Delegate;

    // SAFETY: no safety requirements.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: signatures match NSApplicationDelegate.
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _n: &NSNotification) {
            let app = NSApplication::sharedApplication(self.mtm());
            if let Some(w) = self.ivars().window.get() {
                w.makeKeyAndOrderFront(None);
            }
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
            self.update_drawable();
        }

        /// Cmd+Q: never let AppKit `exit()`; stop the loop so the caller disconnects cleanly.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _sender: &NSApplication) -> NSApplicationTerminateReply {
            self.stop_app("app terminate requested (Cmd+Q, menu Quit, or a system/AppleEvent quit)");
            NSApplicationTerminateReply::TerminateCancel
        }
    }

    // SAFETY: signatures match NSWindowDelegate.
    unsafe impl NSWindowDelegate for Delegate {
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
            self.stop_app("window closed");
        }
    }

    impl Delegate {
        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            if self.ivars().done.get().is_some_and(|d| d.load(Relaxed)) {
                self.stop_app("session ended");
            }
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        // SAFETY: NSObject's `init` signature.
        unsafe { msg_send![super(this), init] }
    }

    /// drawableSize = view bounds x backing scale.
    fn update_drawable(&self) {
        let iv = self.ivars();
        let (Some(w), Some(v), Some(l)) = (iv.window.get(), iv.view.get(), iv.layer.get()) else { return };
        let b = v.bounds();
        let scale = w.backingScaleFactor();
        l.setFrame(b);
        l.setContentsScale(scale);
        l.setDrawableSize(NSSize::new((b.size.width * scale).max(1.0), (b.size.height * scale).max(1.0)));
    }

    /// Sets `quit` and stops `NSApplication::run` (a posted event wakes the loop so it returns).
    fn stop_app(&self, reason: &str) {
        if !self.ivars().stopping.get() {
            eprintln!("window: quitting: {reason}");
        }
        if let Some(q) = self.ivars().quit.get() {
            q.store(true, Relaxed);
        }
        if self.ivars().stopping.replace(true) {
            return;
        }
        let app = NSApplication::sharedApplication(self.mtm());
        app.stop(None);
        let ev = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
            NSEventType::ApplicationDefined,
            NSPoint::new(0.0, 0.0),
            NSEventModifierFlags::empty(),
            0.0,
            0,
            None,
            0,
            0,
            0,
        );
        if let Some(ev) = ev {
            app.postEvent_atStart(&ev, true);
        }
    }
}

pub(crate) struct Window {
    app: Retained<NSApplication>,
    delegate: Retained<Delegate>,
    window: Retained<NSWindow>,
    layer: Retained<CAMetalLayer>,
}

impl Window {
    /// Creates the application, menu, window and layer (not yet shown). Must be called on the
    /// main thread.
    pub fn new() -> Result<Self, String> {
        let mtm = MainThreadMarker::new().ok_or("rp play must run on the main thread")?;
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        app.setMainMenu(Some(&main_menu(mtm)));

        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(CONTENT_W, CONTENT_H));
        // SAFETY: released-when-closed is disabled right below; we keep our own reference.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we hold `window` for as long as the app runs.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("Couchjet"));
        window.setContentAspectRatio(NSSize::new(16.0, 9.0));
        window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
        window.center();

        // Layer-hosting view: set the layer first, then wantsLayer.
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect);
        let layer = CAMetalLayer::new();
        view.setLayer(Some(&layer));
        view.setWantsLayer(true);
        window.setContentView(Some(&view));

        let delegate = Delegate::new(mtm);
        let iv = delegate.ivars();
        let _ = iv.window.set(window.clone());
        let _ = iv.view.set(view);
        let _ = iv.layer.set(layer.clone());
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        delegate.update_drawable();
        Ok(Self { app, delegate, window, layer })
    }

    /// The `CAMetalLayer`, for `VtMetalSink::with_layer`.
    pub fn layer_ptr(&self) -> *mut c_void {
        Retained::as_ptr(&self.layer) as *mut c_void
    }

    /// Runs the event loop until the window closes, Cmd+Q, or `done` turns true.
    pub fn run(self, quit: Arc<AtomicBool>, done: Arc<AtomicBool>) {
        let iv = self.delegate.ivars();
        let _ = iv.quit.set(quit);
        let _ = iv.done.set(done);
        // SAFETY: `tick:` is defined on Delegate with an NSTimer argument; the timer retains it.
        let _timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.1,
                &self.delegate,
                sel!(tick:),
                None,
                true,
            )
        };
        self.app.run();
        _timer.invalidate();
        self.window.orderOut(None);
    }
}

/// App menu with Toggle Full Screen (Cmd+F) and Quit (Cmd+Q). Both actions go to the first
/// responder chain (window for `toggleFullScreen:`, application for `terminate:`).
fn main_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let bar = NSMenu::new(mtm);
    let app_item = NSMenuItem::new(mtm);
    let app_menu = NSMenu::new(mtm);
    // SAFETY: the selectors are AppKit's standard responder actions.
    unsafe {
        let fs = NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Toggle Full Screen"),
            Some(sel!(toggleFullScreen:)),
            ns_string!("f"),
        );
        app_menu.addItem(&fs);
        let q = NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Quit"),
            Some(sel!(terminate:)),
            ns_string!("q"),
        );
        app_menu.addItem(&q);
    }
    app_item.setSubmenu(Some(&app_menu));
    bar.addItem(&app_item);
    bar
}
