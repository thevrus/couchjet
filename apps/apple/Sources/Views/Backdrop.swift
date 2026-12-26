import SwiftUI

/// A glossy PlayStation-blue surface on near-black (`Gloss`), different for every console and launch,
/// always slowly moving; its highlights warm toward the console's state color (amber at rest,
/// the game's tone while playing) and it dims when the console can't be reached. Fills the
/// window edge to edge. Moves while the window is active; Reduce Motion holds it still.
struct Backdrop: View {
    var palette: Palette
    /// Whose page this is; each key gets its own picture.
    var key = ""
    /// For screens with text in the middle of the window: held low enough that nothing behind
    /// the words reaches white.
    var quiet = false

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.appearsActive) private var appearsActive

    var body: some View {
        ZStack {
            // What shows if the shader can't be built, and under a state fading in.
            Color.ink
            Gloss(tint: tint, warmth: warmth, lit: lit, paused: reduceMotion || !appearsActive, seed: Gloss.seed(for: key))
            // A shader's colors don't interpolate, so a new state fades in over the old one.
            .id(scene)
            .transition(.opacity)
        }
        #if os(macOS)
        // iPadOS can't blend SwiftUI over a UIKit view: the overlay falls back to plain
        // mid-gray at 14%, which lifts the blacks to a haze. The shader's own grain covers it there.
        .overlay {
            Grain.texture
                .resizable(resizingMode: .tile)
                .blendMode(.overlay)
                .opacity(0.14)
                .allowsHitTesting(false)
        }
        #endif
        .animation(.smooth(duration: 0.5), value: scene)
        .ignoresSafeArea()
        .accessibilityHidden(true)
    }

    /// What the shader draws from: another console or another state fades in over the old one.
    private var scene: String { "\(key) \(palette.hashValue)" }

    private var tint: Color { palette.light }

    private var warmth: Float { palette == .standby || palette == .offline ? 0 : 0.45 }

    /// Lit when the console is on, low at rest, almost out when it can't be reached.
    private var lit: Float {
        let room: Float = switch palette {
        case .offline: 0.2
        case .rest: 0.8
        default: 1
        }
        return quiet ? room * 0.5 : room
    }

}

/// Fine monochrome film grain, generated once. Breaks gradient banding.
@MainActor
enum Grain {
    static let texture: Image = {
        let size = 192
        var pixels = [UInt8](repeating: 0, count: size * size)
        var rng = SystemRandomNumberGenerator()
        for i in pixels.indices { pixels[i] = UInt8.random(in: 96...160, using: &rng) }
        let provider = CGDataProvider(data: Data(pixels) as CFData)!
        let image = CGImage(
            width: size, height: size, bitsPerComponent: 8, bitsPerPixel: 8, bytesPerRow: size,
            space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGBitmapInfo(rawValue: 0),
            provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent)!
        return Image(decorative: image, scale: 2)
    }()
}

// MARK: - Type roles

extension View {
    /// The console name on its own page.
    func heroTitle() -> some View {
        modifier(ScaledTitle(size: 44, tracking: -0.8, style: .largeTitle))
    }

    /// The one line that names a full-window state: connecting, failed, nothing found.
    func screenTitle() -> some View {
        modifier(ScaledTitle(size: 32, tracking: -0.4, style: .title))
    }
}

/// A bold title at a fixed design size that still follows Dynamic Type (on the Mac the size stays as is).
private struct ScaledTitle: ViewModifier {
    @ScaledMetric private var size: CGFloat
    let tracking: CGFloat

    init(size: CGFloat, tracking: CGFloat, style: Font.TextStyle) {
        _size = ScaledMetric(wrappedValue: size, relativeTo: style)
        self.tracking = tracking
    }

    func body(content: Content) -> some View {
        content.font(.system(size: size, weight: .bold)).tracking(tracking)
    }
}

// MARK: - Full-window message

struct ScreenAction {
    var title: String
    var shortcut: KeyboardShortcut? = nil
    var run: () -> Void
}

/// One thing to do or check on a `MessageScreen`, with the symbol that names it.
struct ScreenStep: Identifiable {
    let symbol: String
    let text: String
    var id: String { text }
}

/// A title, a plain-words explanation and one clear action over the backdrop.
/// The other actions sit under it as quieter glass buttons of the same size.
/// The library's empty states also say that a search is running (`progress`) and list what
/// to do at the console (`steps`); a window too short for all of it scrolls.
struct MessageScreen: View {
    var palette: Palette = .offline
    let title: String
    /// Under the title, beside a small spinner: work is going on.
    var progress: String? = nil
    var message: String? = nil
    var steps: [ScreenStep] = []
    /// Nil while there is nothing to press, as during the first search.
    var primary: ScreenAction? = nil
    var secondary: ScreenAction? = nil
    /// One more quiet way out, for the rare screen with three.
    var tertiary: ScreenAction? = nil
    /// A quiet line for a likely cause (a VPN), shown only when it applies, never on every screen.
    var note: String? = nil

    var body: some View {
        ZStack {
            Backdrop(palette: palette, quiet: true)
            ViewThatFits(in: .vertical) {
                content
                ScrollView { content }
            }
        }
    }

    private var content: some View {
        VStack(spacing: Space.none) {
            Text(title)
                .screenTitle()
                .multilineTextAlignment(.center)
            if let progress {
                HStack(spacing: Space.bond) {
                    ProgressView().controlSize(.small)
                    Text(progress).foregroundStyle(.secondary)
                }
                .padding(.top, Space.item)
                .accessibilityElement(children: .combine)
            }
            if let message {
                Text(message)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: 380)
                    .padding(.top, Space.item)
            }
            if !steps.isEmpty {
                VStack(alignment: .leading, spacing: Space.related) {
                    ForEach(steps) { step in
                        // On the text's first baseline, so a symbol sits the same beside one line or two.
                        HStack(alignment: .firstTextBaseline, spacing: Space.bond) {
                            Image(systemName: step.symbol)
                                .fontWeight(.semibold)
                                .foregroundStyle(.secondary)
                                .frame(width: 24)
                                .accessibilityHidden(true)
                            Text(step.text)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
                .frame(maxWidth: 380, alignment: .leading)
                .padding(.top, Space.group)
            }
            if let note {
                HStack(alignment: .firstTextBaseline, spacing: Space.bond) {
                    Image(systemName: "network.badge.shield.half.filled")
                        .fontWeight(.semibold)
                        .frame(width: 24)
                        .accessibilityHidden(true)
                    Text(note)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .font(.callout)
                .foregroundStyle(.secondary)
                .frame(maxWidth: 380, alignment: .leading)
                .padding(.top, Space.group)
            }
            if let primary {
                // One column of equal-width buttons: the primary on top in the accent, the
                // others the same shape in plain glass, so they read as one set with an order.
                VStack(spacing: Space.related) {
                    // Semibold everywhere: a default-action shortcut bolds the label on iPad, and the
                    // primary shouldn't change weight from one screen to the next.
                    Button(action: primary.run) { label(primary.title).fontWeight(.semibold) }
                        .padTarget("screen-primary", shape: .round, isDefault: true, isPrimary: true,
                                   action: primary.run)
                        .buttonStyle(.glassProminent)
                        .keyboardShortcut(primary.shortcut)
                    if let secondary {
                        Button(action: secondary.run) { label(secondary.title) }
                            .padTarget("screen-secondary", shape: .round, action: secondary.run)
                            .buttonStyle(.glass)
                            .keyboardShortcut(secondary.shortcut)
                    }
                    if let tertiary {
                        Button(action: tertiary.run) { label(tertiary.title) }
                            .padTarget("screen-tertiary", shape: .round, action: tertiary.run)
                            .buttonStyle(.glass)
                            .keyboardShortcut(tertiary.shortcut)
                    }
                }
                .frame(width: 280)
                .controlSize(.large)
                .padding(.top, Space.block)
            }
        }
        .gutter()
    }

    private func label(_ title: String) -> some View {
        Text(title).frame(maxWidth: .infinity)
    }
}
