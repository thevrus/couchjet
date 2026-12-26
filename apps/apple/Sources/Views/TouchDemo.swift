#if os(iOS) && DEBUG
import SwiftUI

/// COUCHJET_TOUCH_DEMO: the on-screen controls on a stand-in for a game, some of them held, for
/// screenshots without a console or a finger. "xbox" as its value shows the Xbox symbols.
/// "upright" uses the same choice as a stream: the panel under the game when the window is
/// regular width and height, and the controls over the game on an ordinary iPhone. "upright-rest"
/// is that with nothing held.
struct TouchDemo: View {
    static var isOn: Bool { setting != nil }
    private static var value: String { setting ?? "" }
    /// From the environment, or a launch argument (`-COUCHJET_TOUCH_DEMO upright`).
    private static var setting: String? {
        ProcessInfo.processInfo.environment["COUCHJET_TOUCH_DEMO"] ?? UserDefaults.standard.string(forKey: "COUCHJET_TOUCH_DEMO")
    }

    @State private var pad = TouchPadModel()
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    @Environment(\.verticalSizeClass) private var verticalSizeClass

    var body: some View {
        if Self.value.hasPrefix("upright") { upright } else { landscape }
    }

    private var glyphs: TouchGlyphs { Self.value == "xbox" ? .xbox : .playStation }

    /// The stand-in for a game.
    private var game: some View {
        GeometryReader { geo in
            ZStack {
                LinearGradient(colors: [Color(red: 0.55, green: 0.74, blue: 0.93), Color(red: 0.98, green: 0.86, blue: 0.70)],
                               startPoint: .top, endPoint: .center)
                VStack(spacing: Space.none) {
                    Spacer()
                    LinearGradient(colors: [Color(red: 0.30, green: 0.42, blue: 0.22), Color(red: 0.10, green: 0.13, blue: 0.08)],
                                   startPoint: .top, endPoint: .bottom)
                        .frame(height: geo.size.height * 0.45)
                }
            }
        }
    }

    private var landscape: some View {
        GeometryReader { geo in
            // The simulator runs headless in portrait: draw a landscape iPad turned on its side.
            let size = CGSize(width: max(geo.size.width, geo.size.height), height: min(geo.size.width, geo.size.height))
            let layout = TouchLayout(size: size, insets: EdgeInsets())
            ZStack {
                game
                TouchDrawing(pad: pad, layout: layout, glyphs: glyphs, reduceMotion: false)
                EndButton(layout: layout, idle: false) {}
            }
            .frame(width: size.width, height: size.height)
            .rotationEffect(geo.size.width < geo.size.height ? .degrees(90) : .zero)
            .position(x: geo.size.width / 2, y: geo.size.height / 2)
            .onAppear {
                pad.layout = layout
                pad.demo()
            }
        }
        .ignoresSafeArea()
        .statusBarHidden()
    }

    /// Held upright. Regular width and height gets the panel. A compact width, an ordinary
    /// iPhone or the Duo's outer display, keeps the controls over the game.
    /// The reader stays in the safe area so its insets are real.
    private var upright: some View {
        GeometryReader { geo in
            let reading = HandheldReading(geo)
            if let placed = reading.placed(regularWidth: horizontalSizeClass == .regular,
                                           regularHeight: verticalSizeClass == .regular) {
                panel(placed)
            } else {
                overlay(screen: reading.screen, insets: reading.insets)
            }
        }
        .statusBarHidden()
    }

    private func panel(_ placed: HandheldReading.Placed) -> some View {
        let frame = placed.frame, screen = frame.size
        let layout = TouchLayout(frame, insets: placed.insets)
        return ZStack(alignment: .topLeading) {
            Color.black
            HandheldBody(frame: frame)
            game
                .frame(width: frame.picture.width, height: frame.picture.height)
                .offset(x: frame.picture.minX, y: frame.picture.minY)
            TouchDrawing(pad: pad, layout: layout, glyphs: glyphs, reduceMotion: false)
        }
        .frame(width: screen.width, height: screen.height, alignment: .topLeading)
        .ignoresSafeArea()
        .onAppear { show(layout) }
    }

    /// The controls over the picture, which is how an ordinary iPhone plays.
    private func overlay(screen: CGSize, insets: EdgeInsets) -> some View {
        let layout = TouchLayout(size: screen, insets: insets)
        return ZStack(alignment: .topLeading) {
            game
            TouchDrawing(pad: pad, layout: layout, glyphs: glyphs, reduceMotion: false)
            EndButton(layout: layout, idle: false) {}
        }
        .frame(width: screen.width, height: screen.height, alignment: .topLeading)
        .ignoresSafeArea()
        .onAppear { show(layout) }
    }

    private func show(_ layout: TouchLayout) {
        pad.layout = layout
        if Self.value == "upright-rest" { pad.releaseAll() } else { pad.demo() }
    }
}
#endif
