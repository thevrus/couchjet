#if os(iOS)
import AVKit
import UIKit

/// Picture in Picture on iPad: leaving Couchjet mid-game keeps the game showing in the system's
/// small window. AVKit's Picture in Picture shows only an `AVSampleBufferDisplayLayer` (or a
/// player), never the engine's `CAMetalLayer`, so while this is on the engine also hands every
/// frame to `layer` (rp-media `pip.rs`), which the system
/// decodes and draws, in the background too. Sharper picture, Smoother motion and the other
/// picture settings don't reach it.
///
/// iPadOS gives an app in the background no controller input, so the small window is for
/// watching: a cutscene, a queue, a download.
///
/// Not on the Mac (`MiniWindow` there): on macOS 27.2 AVKit's sample-buffer Picture in Picture
/// showed the picture unscaled and cropped under a blank panel, and trapped on a NaN frame when
/// started before the first picture (2026-12-01; Apple forums thread 821582, FB22411168).
@MainActor
final class PictureInPicture: NSObject {
    /// Under the engine's layer in the app (the same size), and what the small window shows.
    let layer: AVSampleBufferDisplayLayer = {
        let layer = AVSampleBufferDisplayLayer()
        layer.videoGravity = .resizeAspect
        layer.backgroundColor = CGColor(gray: 0, alpha: 1)
        return layer
    }()
    private var controller: AVPictureInPictureController?
    /// The small window is up, or opening.
    private(set) var isActive = false
    /// Back to the app from the small window's own button, rather than closed.
    private var restoring = false
    /// The small window was closed while Couchjet is in the background: nobody can see the game.
    var closedInBackground: (() -> Void)?

    /// On while a game plays and the setting is on: the engine feeds `layer`, and leaving the app
    /// opens the small window.
    func setEnabled(_ on: Bool) {
        guard on != (controller != nil) else { return }
        if on {
            guard AVPictureInPictureController.isPictureInPictureSupported() else { return }
            // The renderer, read here on the main thread: the layer's property is nonatomic.
            setPictureInPictureRenderer(renderer: engineAddress(of: layer.sampleBufferRenderer))
            let source = AVPictureInPictureController.ContentSource(sampleBufferDisplayLayer: layer, playbackDelegate: self)
            let controller = AVPictureInPictureController(contentSource: source)
            controller.delegate = self
            // Opens by itself when the person goes Home or to another app mid-game.
            controller.canStartPictureInPictureAutomaticallyFromInline = true
            // A live game: no seeking, no skip buttons.
            controller.requiresLinearPlayback = true
            self.controller = controller
        } else {
            controller?.stopPictureInPicture()
            controller = nil
            isActive = false
            setPictureInPictureRenderer(renderer: 0)
            layer.sampleBufferRenderer.flush(removingDisplayedImage: true, completionHandler: nil)
        }
        streamLog.info("pip: enabled=\(on, privacy: .public)")
    }

    /// Back in the app some other way than the small window's button (its icon, the app
    /// switcher): the small window goes, the game stays.
    func returnToApp() {
        guard isActive, let controller else { return }
        restoring = true
        controller.stopPictureInPicture()
    }

    private func didStop() {
        isActive = false
        let closed = !restoring && UIApplication.shared.applicationState == .background
        restoring = false
        streamLog.info("pip: stop closed=\(closed, privacy: .public)")
        if closed { closedInBackground?() }
    }
}

extension PictureInPicture: AVPictureInPictureSampleBufferPlaybackDelegate {
    // A live game can't pause from here: the console keeps playing.
    nonisolated func pictureInPictureController(_ controller: AVPictureInPictureController, setPlaying playing: Bool) {}

    /// Infinite duration: live content (AVPictureInPictureController_AVSampleBufferDisplayLayerSupport.h).
    nonisolated func pictureInPictureControllerTimeRangeForPlayback(_ controller: AVPictureInPictureController) -> CMTimeRange {
        CMTimeRange(start: .negativeInfinity, duration: .positiveInfinity)
    }

    nonisolated func pictureInPictureControllerIsPlaybackPaused(_ controller: AVPictureInPictureController) -> Bool { false }

    nonisolated func pictureInPictureController(_ controller: AVPictureInPictureController,
                                                didTransitionToRenderSize newRenderSize: CMVideoDimensions) {}

    nonisolated func pictureInPictureController(_ controller: AVPictureInPictureController, skipByInterval skipInterval: CMTime,
                                                completion completionHandler: @escaping @Sendable () -> Void) {
        completionHandler()
    }
}

extension PictureInPicture: AVPictureInPictureControllerDelegate {
    // AVKit calls its delegate on the main thread. Handled in place, not in a Task each, so a
    // restore is always seen before the stop that follows it.
    nonisolated func pictureInPictureControllerWillStartPictureInPicture(_ controller: AVPictureInPictureController) {
        MainActor.assumeIsolated {
            isActive = true
            streamLog.info("pip: start")
        }
    }

    nonisolated func pictureInPictureControllerDidStopPictureInPicture(_ controller: AVPictureInPictureController) {
        MainActor.assumeIsolated { didStop() }
    }

    nonisolated func pictureInPictureController(
        _ controller: AVPictureInPictureController,
        restoreUserInterfaceForPictureInPictureStopWithCompletionHandler completionHandler: @escaping @Sendable (Bool) -> Void
    ) {
        MainActor.assumeIsolated { restoring = true }
        completionHandler(true)
    }

    /// Never opened, though it was on its way: as good as closed.
    nonisolated func pictureInPictureController(_ controller: AVPictureInPictureController,
                                                failedToStartPictureInPictureWithError error: any Error) {
        MainActor.assumeIsolated {
            streamLog.error("pip: failed to start: \(String(describing: error), privacy: .public)")
            didStop()
        }
    }
}
#endif
