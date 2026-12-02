import Combine
import SwiftUI
import VideoToolbox
#if os(macOS)
import AppKit
#else
import UIKit
#endif

// The AppKit and UIKit names and display facts the Mac and iPad builds share views through.
// Anything that differs in behavior, not only in spelling, stays in an `#if os(macOS)` at its use.

#if os(macOS)
typealias PlatformView = NSView
typealias PlatformViewRepresentable = NSViewRepresentable
typealias PlatformImage = NSImage
typealias PlatformScreen = NSScreen
typealias PlatformWindow = NSWindow
#else
typealias PlatformView = UIView
typealias PlatformViewRepresentable = UIViewRepresentable
typealias PlatformImage = UIImage
typealias PlatformScreen = UIScreen
typealias PlatformWindow = UIWindow
#endif

/// A SwiftUI wrapper for an AppKit or UIKit view: write `make` and `update` once, and this
/// supplies the NSView or UIView spellings.
protocol PlatformViewWrapper: PlatformViewRepresentable {
    associatedtype Wrapped: PlatformView
    func make(_ context: Context) -> Wrapped
    func update(_ view: Wrapped, _ context: Context)
}

extension PlatformViewWrapper {
    func update(_ view: Wrapped, _ context: Context) {}

    #if os(macOS)
    func makeNSView(context: Context) -> Wrapped { make(context) }
    func updateNSView(_ view: Wrapped, context: Context) { update(view, context) }
    #else
    func makeUIView(context: Context) -> Wrapped { make(context) }
    func updateUIView(_ view: Wrapped, context: Context) { update(view, context) }
    #endif
}

extension PlatformWindow {
    /// The display the window is on; nil on the Mac until AppKit places it.
    var display: PlatformScreen? {
        #if os(macOS)
        screen
        #else
        windowScene?.screen
        #endif
    }

    /// On a built-in display (a MacBook's or the iPad's own), where "Sharper picture" applies.
    var onBuiltInDisplay: Bool {
        #if os(macOS)
        screen?.isBuiltIn == true
        #else
        // A scene on an external display has another role. Stage Manager windows on an external
        // monitor share this role; telling them apart needs UIScreen.main, deprecated in iOS 26.
        windowScene?.session.role == .windowApplication
        #endif
    }
}

extension PlatformScreen {
    /// The display to judge by before a window is placed: the main one on the Mac, none on iPad.
    @MainActor static var beforeWindow: PlatformScreen? {
        #if os(macOS)
        NSScreen.main
        #else
        nil
        #endif
    }

    /// More than 1 when the display can show HDR brighter than SDR white.
    var hdrHeadroom: CGFloat {
        #if os(macOS)
        maximumPotentialExtendedDynamicRangeColorComponentValue
        #else
        potentialEDRHeadroom
        #endif
    }

    /// Whether any display can use "Sharper picture" (a Mac may have none built in; an iPad always does).
    @MainActor static var hasBuiltIn: Bool {
        #if os(macOS)
        NSScreen.screens.contains(where: \.isBuiltIn)
        #else
        true
        #endif
    }

    /// Fires when a display is attached or removed, or changes mode (refresh rate included).
    /// One shared publisher, so a view that re-renders keeps its subscription.
    @MainActor static let changes: AnyPublisher<Void, Never> = {
        let center = NotificationCenter.default
        #if os(macOS)
        let posted = center.publisher(for: NSApplication.didChangeScreenParametersNotification)
            .eraseToAnyPublisher()
        #else
        let posted = center.publisher(for: UIScene.willConnectNotification)
            .merge(with: center.publisher(for: UIScene.didDisconnectNotification),
                   center.publisher(for: UIScreen.modeDidChangeNotification))
            .eraseToAnyPublisher()
        #endif
        // A run of the main loop later, so a scene that just left is out of the list.
        return posted.map { _ in () }.receive(on: DispatchQueue.main).eraseToAnyPublisher()
    }()
}

/// Where "Smoother motion" works with the displays attached now: the chip has VideoToolbox's
/// low-latency frame interpolation (the engine checks the same, rp-media `framegen.rs`) and the
/// display refreshes at 60 Hz or more (`VideoLayer` asks for generated frames only on one).
struct GeneratedFramesReach: Equatable {
    /// Names of the displays it works on; empty when it works nowhere.
    var displays: [String] = []
    /// Some attached display doesn't qualify, so it depends on where the game window is.
    var partial = false

    var available: Bool { !displays.isEmpty }

    /// The slowest refresh that shows a 30 fps game's generated frame and real frame apart.
    static let minRefresh = 60

    @MainActor static var now: Self {
        #if targetEnvironment(simulator)
        // The simulator SDK leaves the frame processors out.
        return Self()
        #else
        guard VTLowLatencyFrameInterpolationConfiguration.isSupported else { return Self() }
        #if os(macOS)
        let screens = NSScreen.screens
        let fast = screens.filter { $0.maximumFramesPerSecond >= minRefresh }
        return Self(displays: fast.map(\.localizedName), partial: fast.count < screens.count)
        #else
        // The game plays on the iPad's own display (the scenes in the app role, as in
        // `onBuiltInDisplay`), so an external display doesn't count either way.
        let fast = UIApplication.shared.connectedScenes.contains {
            guard let scene = $0 as? UIWindowScene, scene.session.role == .windowApplication else { return false }
            return scene.screen.maximumFramesPerSecond >= minRefresh
        }
        return fast ? Self(displays: ["this \(ThisDevice.name)"]) : Self()
        #endif
        #endif
    }
}

#if os(macOS)
extension NSScreen {
    var isBuiltIn: Bool {
        let number = deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber
        return number.map { CGDisplayIsBuiltin($0.uint32Value) != 0 } ?? false
    }
}
#endif

extension PlatformView {
    /// Pixels per point where the view is drawn.
    var pixelScale: CGFloat {
        #if os(macOS)
        window?.backingScaleFactor ?? 2
        #else
        contentScaleFactor
        #endif
    }

    /// Asks for one more draw, also while drawing is paused.
    func requestRedraw() {
        #if os(macOS)
        needsDisplay = true
        #else
        setNeedsDisplay()
        #endif
    }
}

extension Image {
    init(platformImage image: PlatformImage) {
        #if os(macOS)
        self.init(nsImage: image)
        #else
        self.init(uiImage: image)
        #endif
    }
}

/// What the person calls this device, for copy such as "this Mac".
enum ThisDevice {
    #if os(macOS)
    static let name = "Mac"
    static let privacySettings = "System Settings ›\u{00A0}Privacy & Security"
    #else
    static let name = isPhone ? "iPhone" : "iPad"
    /// From the model identifier ("iPhone17,3"), which any thread can read; `UIDevice` is main-actor only.
    /// The simulator reports the Mac's, so it names the simulated model in its environment.
    static let isPhone: Bool = {
        if let model = ProcessInfo.processInfo.environment["SIMULATOR_MODEL_IDENTIFIER"] {
            return model.hasPrefix("iPhone")
        }
        var size = 0
        sysctlbyname("hw.machine", nil, &size, nil, 0)
        var machine = [CChar](repeating: 0, count: size)
        sysctlbyname("hw.machine", &machine, &size, nil, 0)
        return String(cString: machine).hasPrefix("iPhone")
    }()
    static let privacySettings = "Settings ›\u{00A0}Privacy & Security"
    #endif
}

/// Whether Couchjet is the app in front, and the notifications for when that changes.
@MainActor
enum AppActivity {
    #if os(macOS)
    static let didBecomeActive = NSApplication.didBecomeActiveNotification
    static let didResignActive = NSApplication.didResignActiveNotification
    static var isActive: Bool { NSApp.isActive }
    #else
    static let didBecomeActive = UIApplication.didBecomeActiveNotification
    /// UIKit has no "did resign"; this one fires as the app stops being in front.
    static let didResignActive = UIApplication.willResignActiveNotification
    static var isActive: Bool { UIApplication.shared.applicationState == .active }
    #endif
}
