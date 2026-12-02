#if os(macOS)
import AppKit
#endif
import QuartzCore
import SwiftUI

/// The layer the engine draws the game into. One per stream window, made before connecting so
/// its address can go to the engine; the engine retains it too (rp-media `VtMetalSink`), and sets
/// its pixel format, colour space and device itself. The view keeps its size and scale current.
@MainActor
final class VideoLayer {
    let layer: CAMetalLayer = {
        let layer = CAMetalLayer()
        layer.backgroundColor = CGColor(gray: 0, alpha: 1)
        layer.contentsGravity = .resizeAspect
        layer.isOpaque = true
        return layer
    }()

    #if os(iOS)
    /// Picture in Picture's copy of the picture, laid out under `layer`.
    let pip = PictureInPicture()
    #endif

    /// For `StreamOptions.videoLayer`.
    var address: UInt64 { engineAddress(of: layer) }
}

/// An object's address as the engine takes it (a layer or renderer, passed without a reference).
func engineAddress(of object: AnyObject) -> UInt64 {
    UInt64(UInt(bitPattern: Unmanaged.passUnretained(object).toOpaque()))
}

/// Hosts a `VideoLayer`. Always in the stream window, under the connecting screen, so the layer
/// has a real size before the first frame arrives.
struct VideoLayerView: PlatformViewWrapper {
    let video: VideoLayer
    /// The "Sharper picture" setting. Applied only while the window is on a built-in display.
    var sharpen = false
    /// The "Cleaner upscaling" setting.
    var upscale = false
    /// The "Smoother motion" setting.
    var generatedFrames = false
    /// The "Smoother skies and shadows" setting.
    var deband = false
    /// The "Crisper color edges" setting.
    var chroma = false

    final class Host: PlatformView {
        let metal: CAMetalLayer
        #if os(iOS)
        /// Under `metal`, covered by it: the system wants Picture in Picture's layer on screen
        /// before it can take it into the small window.
        let pip: CALayer
        #endif
        var sharpen = false { didSet { applySharpen() } }
        var upscale = false { didSet { metal.setValue(upscale, forKey: "rpUpscale") } }
        var generatedFrames = false { didSet { applyGeneratedFrames() } }
        var deband = false { didSet { metal.setValue(deband, forKey: "rpDeband") } }
        var chroma = false { didSet { metal.setValue(chroma, forKey: "rpChroma") } }

        init(video: VideoLayer) {
            metal = video.layer
            #if os(iOS)
            pip = video.pip.layer
            #endif
            super.init(frame: .zero)
            #if os(macOS)
            // Layer-hosting: the view never draws; AppKit only lays the layer out.
            layer = metal
            wantsLayer = true
            #else
            // A UIView's own layer can't be swapped, so the engine's layer rides on top of it.
            layer.addSublayer(pip)
            layer.addSublayer(metal)
            // Taps go through to SwiftUI, which brings the bar back (StreamView).
            isUserInteractionEnabled = false
            #endif
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError() }

        #if os(macOS)
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            NotificationCenter.default.removeObserver(self, name: NSWindow.didChangeScreenNotification, object: nil)
            if let window {
                NotificationCenter.default.addObserver(
                    self, selector: #selector(applyScreen),
                    name: NSWindow.didChangeScreenNotification, object: window)
            }
            applyScreen()
        }
        #else
        override func didMoveToWindow() {
            super.didMoveToWindow()
            applyScreen()
        }
        #endif

        /// The settings that depend on which display the window is on.
        @objc private func applyScreen() {
            applySharpen()
            applyGeneratedFrames()
        }

        /// The engine generates frames only while the game renders 30 pictures a second, one
        /// between each two (rp-media `framegen.rs`), so the display has to show 60: any
        /// display of 60 Hz and up will do.
        private func applyGeneratedFrames() {
            let refresh = window?.display?.maximumFramesPerSecond ?? 60
            // The engine lays its slots on this display's refresh (rp-media `framegen.rs`).
            metal.setValue(Double(refresh), forKey: "rpRefresh")
            metal.setValue(generatedFrames && refresh >= GeneratedFramesReach.minRefresh, forKey: "rpFrameGen")
        }

        /// The engine reads these keys from the layer on every frame (rp-media `present.rs` and
        /// `framegen.rs`): `rpSharpen` here, `rpUpscale`, `rpFrameGen`, `rpDeband` and `rpChroma` above.
        @objc private func applySharpen() {
            metal.setValue(sharpen && window?.onBuiltInDisplay == true, forKey: "rpSharpen")
        }

        #if os(macOS)
        override func layout() {
            super.layout()
            fit()
        }

        override func viewDidChangeBackingProperties() {
            super.viewDidChangeBackingProperties()
            fit()
        }
        #else
        override func layoutSubviews() {
            super.layoutSubviews()
            fit()
        }
        #endif

        private func fit() {
            // Also here: `window.screen` can still be nil when the view first joins its window.
            applyScreen()
            #if os(macOS)
            let scale = window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 2
            #else
            let scale = window?.display?.scale ?? traitCollection.displayScale
            #endif
            CATransaction.begin()
            defer { CATransaction.commit() }
            CATransaction.setDisableActions(true)
            #if !os(macOS)
            metal.frame = bounds
            pip.frame = bounds
            #endif
            metal.contentsScale = scale
            // The picture is 16:9: size the drawable to the fitted rect, the layer letterboxes.
            let fitted = min(bounds.width, bounds.height * 16 / 9)
            guard fitted >= 1 else { return }
            // Only on a real change: layout runs far more often than the size changes.
            let size = CGSize(width: (fitted * scale).rounded(), height: (fitted * 9 / 16 * scale).rounded())
            if metal.drawableSize != size { metal.drawableSize = size }
        }
    }

    func make(_ context: Context) -> Host { Host(video: video) }

    func update(_ view: Host, _ context: Context) {
        view.sharpen = sharpen
        view.upscale = upscale
        view.generatedFrames = generatedFrames
        view.deband = deband
        view.chroma = chroma
    }
}
