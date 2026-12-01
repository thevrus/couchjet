#if os(macOS)
import AppKit
import Observation

/// Picture in Picture on the Mac: the game's own window shrinks into a corner of the screen and
/// stays on top of every app and Space, still playing. Not AVKit's Picture in Picture, which
/// shows only an `AVPlayerLayer` or `AVSampleBufferDisplayLayer`; the engine draws into a
/// `CAMetalLayer` (`VideoLayer`), and moving the window keeps Sharper picture, Smoother motion
/// and the rest working.
@Observable @MainActor
final class MiniWindow {
    /// The window is small and floating, or on its way out of full screen to become so.
    private(set) var isOn = false { didSet { if isOn != oldValue { onChange?(isOn) } } }
    /// Told every time `isOn` changes, including when a dropped full-screen exit gives up.
    @ObservationIgnored var onChange: ((Bool) -> Void)?
    /// Each full-screen exit's number, so a late fallback timer leaves a newer one alone.
    @ObservationIgnored private var exitGeneration = 0
    /// Asked back to full size while still leaving full screen: whether to go back in.
    @ObservationIgnored private var reenterFullScreen = true
    /// Went small because the person switched apps, so coming back returns to full size.
    @ObservationIgnored private(set) var isAutomatic = false

    /// How the window was before, to put it back.
    @ObservationIgnored private var saved: Saved?
    /// Waits for full screen to end before shrinking: a full-screen window can't change size.
    @ObservationIgnored private var exitObserver: NSObjectProtocol?
    /// Puts the window back as it closes, whichever way it closes, so the next game's window
    /// doesn't open small in the corner.
    @ObservationIgnored private var closeObserver: NSObjectProtocol?

    private struct Saved {
        var frame: NSRect = .zero
        var level: NSWindow.Level
        var behavior: NSWindow.CollectionBehavior
        var movable: Bool
        var fullScreen: Bool
    }

    /// What the picture fills at full size (the screen, or the window as it was), for sizing a
    /// reconnect's picture while small: nil when not small.
    func fullSizeArea(of window: NSWindow) -> CGSize? {
        guard isOn, let saved else { return nil }
        if saved.fullScreen { return (window.screen ?? NSScreen.main)?.frame.size }
        return saved.frame == .zero ? nil : window.contentRect(forFrameRect: saved.frame).size
    }

    /// Width of the small window as a share of the screen, and its gap from
    /// the screen's edges.
    private static let share: CGFloat = 0.3
    private static let margin: CGFloat = 20

    /// `automatic`: the person switched apps (the setting), rather than asking for it.
    func enter(_ window: NSWindow, automatic: Bool = false) {
        guard !isOn else { return }
        isOn = true
        isAutomatic = automatic
        reenterFullScreen = true
        closeObserver = NotificationCenter.default.addObserver(
            forName: NSWindow.willCloseNotification, object: window, queue: .main
        ) { [weak self, weak window] _ in
            MainActor.assumeIsolated {
                if let window { self?.leave(window, toFullScreen: false) }
            }
        }
        // Asked again while still leaving full screen: the waiting observer shrinks it.
        guard exitObserver == nil else { return }
        let fullScreen = window.styleMask.contains(.fullScreen)
        saved = Saved(level: window.level, behavior: window.collectionBehavior,
                      movable: window.isMovableByWindowBackground, fullScreen: fullScreen)
        streamLog.info("mini: enter fromFullScreen=\(fullScreen, privacy: .public)")
        guard fullScreen else { return shrink(window) }
        exitObserver = NotificationCenter.default.addObserver(
            forName: NSWindow.didExitFullScreenNotification, object: window, queue: .main
        ) { [weak self, weak window] _ in
            MainActor.assumeIsolated {
                guard let self, let window else { return }
                self.stopWaiting()
                // Asked back to full size while leaving it: go straight back in, unless that
                // leave said not to (the window is closing, or Couchjet isn't in front).
                if self.isOn { self.shrink(window) } else if self.reenterFullScreen { window.toggleFullScreen(nil) }
            }
        }
        exitGeneration += 1
        let generation = exitGeneration
        // AppKit can drop a toggle sent mid-transition (switching away again while full screen
        // is still coming back): don't wait forever for a notification that never comes. Set up
        // before the toggle: an AppKit exception inside it unwinds past the rest of this function,
        // and without this timer the window would stay stuck waiting (2026-11-30 log).
        DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self, weak window] in
            guard let self, let window, self.exitObserver != nil, self.exitGeneration == generation else { return }
            self.stopWaiting()
            if window.styleMask.contains(.fullScreen) {
                // Nothing was shrunk: leaving only clears the state.
                self.saved = nil
                self.leave(window)
            } else if self.isOn {
                self.shrink(window)
            }
        }
        window.toggleFullScreen(nil)
    }

    /// `toFullScreen` false keeps a full-screen game windowed (Couchjet isn't in front, or the
    /// window is closing).
    func leave(_ window: NSWindow, toFullScreen: Bool = true) {
        guard isOn else { return }
        isOn = false
        isAutomatic = false
        if let closeObserver { NotificationCenter.default.removeObserver(closeObserver) }
        closeObserver = nil
        // Still leaving full screen: nothing was shrunk yet, and the observer re-enters it.
        reenterFullScreen = toFullScreen
        guard exitObserver == nil, let saved else { return }
        self.saved = nil
        showWindowButtons(true, in: window)
        window.level = saved.level
        window.collectionBehavior = saved.behavior
        window.isMovableByWindowBackground = saved.movable
        let backToFullScreen = saved.fullScreen && toFullScreen
        window.setFrame(saved.frame, display: true)
        streamLog.info("mini: leave fullScreen=\(backToFullScreen, privacy: .public)")
        if backToFullScreen { window.toggleFullScreen(nil) }
    }

    private static func size(on visible: NSRect) -> NSSize {
        let width = min(max(visible.width * share, 320), 720).rounded()
        return NSSize(width: width, height: (width * 9 / 16).rounded())
    }

    private func shrink(_ window: NSWindow) {
        saved?.frame = window.frame
        guard let screen = window.screen ?? NSScreen.main else { return }
        let visible = screen.visibleFrame
        let size = Self.size(on: visible)
        // Bottom-right, where Safari and FaceTime put theirs.
        let content = NSRect(x: visible.maxX - size.width - Self.margin, y: visible.minY + Self.margin,
                             width: size.width, height: size.height)
        window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .fullScreenNone]
        window.level = .floating
        window.isMovableByWindowBackground = true
        // No contentAspectRatio lock: putting back the default (0, 0) afterwards made AppKit
        // throw in the next exit from full screen (NSWindow.m:1086 in _reallySetFrame), which
        // froze the game in a half-finished transition. Reproduced in a bare SwiftUI window,
        // 2026-11-30. A drag to another shape letterboxes instead.
        // The game's own close and back buttons take their place (PiPControls).
        showWindowButtons(false, in: window)
        // No animated resize, here or anywhere in this file: each step resizes the game's drawable,
        // and the picture stalled for 1-2 s on every switch in the live test (2026-11-30).
        streamLog.info("mini: shrink to \(Int(size.width), privacy: .public)x\(Int(size.height), privacy: .public)")
        window.setFrame(window.frameRect(forContentRect: content), display: true)
    }

    private func showWindowButtons(_ show: Bool, in window: NSWindow) {
        for kind in [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton] {
            window.standardWindowButton(kind)?.isHidden = !show
        }
    }

    private func stopWaiting() {
        if let exitObserver { NotificationCenter.default.removeObserver(exitObserver) }
        exitObserver = nil
    }
}
#endif
