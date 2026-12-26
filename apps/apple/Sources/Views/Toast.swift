import SwiftUI

/// A short notice at the top of a window: a controller came or went, the network dipped.
struct Toast: Equatable, Identifiable {
    let id = UUID()
    let symbol: String
    let text: String

    /// A controller that just connected or went away; battery and other updates say nothing.
    static func padChange(old: [Controllers.Pad], new: [Controllers.Pad]) -> Toast? {
        let before = Set(old.map(\.id)), after = Set(new.map(\.id))
        func name(_ pad: Controllers.Pad) -> String { pad.displayName }
        if let pad = new.first(where: { !before.contains($0.id) }) {
            return Toast(symbol: "gamecontroller.fill", text: "\(name(pad)) connected")
        }
        if let pad = old.first(where: { !after.contains($0.id) }) {
            return Toast(symbol: "gamecontroller", text: "\(name(pad)) disconnected")
        }
        return nil
    }
}

extension View {
    /// Shows `toast` at `edge` for a few seconds, then clears it. A newer toast replaces the
    /// one on screen and restarts the clock.
    func toast(_ toast: Binding<Toast?>, edge: VerticalEdge = .top,
               for duration: Duration = .seconds(2.6)) -> some View {
        modifier(ToastHost(toast: toast, edge: edge, duration: duration))
    }
}

private struct ToastHost: ViewModifier {
    @Binding var toast: Toast?
    let edge: VerticalEdge
    let duration: Duration
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func body(content: Content) -> some View {
        content
            .overlay(alignment: edge == .top ? .top : .bottom) {
                if let toast {
                    Label(toast.text, systemImage: toast.symbol)
                        .font(.body.weight(.semibold))
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .padding(.horizontal, Space.inset)   // same capsule as the stream bar
                        .frame(height: 40)
                        .glassEffect(.regular, in: .capsule)
                        .padding(edge == .top ? .top : .bottom, edge == .top ? Space.related : Space.group)
                        .id(toast.id)
                        .transition(reduceMotion ? .opacity : .move(edge: edge == .top ? .top : .bottom).combined(with: .opacity))
                        .allowsHitTesting(false)
                }
            }
            .animation(Motion.settle, value: toast?.id)
            .task(id: toast?.id) {
                guard let shown = toast else { return }
                AccessibilityNotification.Announcement(shown.text).post()
                try? await Task.sleep(for: duration)
                if !Task.isCancelled, toast?.id == shown.id { toast = nil }
            }
    }
}
