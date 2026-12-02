#if os(iOS)
import UIKit

/// On iPhone the game plays in landscape only: a portrait phone shows a small strip of picture
/// and leaves no room for the touch controls. The library and Settings still turn freely, and the
/// iPad, whose screen suits both, is never locked.
@MainActor
enum OrientationLock {
    /// What the app allows right now; the app delegate answers the system with it.
    private(set) static var allowed: UIInterfaceOrientationMask = .allButUpsideDown

    /// Called as a game opens (`true`) and closes (`false`).
    static func landscape(_ on: Bool) {
        guard ThisDevice.isPhone else { return }
        allowed = on ? .landscape : .allButUpsideDown
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        for scene in scenes {
            // Asks the system to re-read `allowed` and turn the screen if it no longer fits.
            for window in scene.windows { window.rootViewController?.setNeedsUpdateOfSupportedInterfaceOrientations() }
            if on { scene.requestGeometryUpdate(.iOS(interfaceOrientations: .landscape)) }
        }
    }
}

final class AppDelegate: NSObject, UIApplicationDelegate {
    func application(_ application: UIApplication, supportedInterfaceOrientationsFor window: UIWindow?) -> UIInterfaceOrientationMask {
        MainActor.assumeIsolated { OrientationLock.allowed }
    }
}
#endif
