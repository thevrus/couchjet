import SwiftUI

/// The spacing tokens of docs/spacing.md, shared with the site and the Android app. Pick one by how
/// closely the two things are related, never by how it looks on one screen; each level out is at
/// least one step larger than the level inside it, and a container's padding is at least the gap
/// between its children. Built into the app and the widget.
enum Space {
    /// One object: joined segments, flush stacks.
    static let none: CGFloat = 0
    /// Parts of one element: an icon and its label, a title and its one-line subtitle.
    static let bond: CGFloat = 4
    /// Siblings inside one control or row: buttons in a toolbar, rows in a tight menu.
    static let item: CGFloat = 8
    /// Members of one group: list rows, a control's vertical padding.
    static let related: CGFloat = 12
    /// Inside a container: card and sheet padding, a control's horizontal padding.
    static let inset: CGFloat = 16
    /// Groups inside one surface: a heading block to its content, roomy card padding.
    static let group: CGFloat = 24
    /// Blocks inside one region: columns of a grid, a figure beside its text.
    static let block: CGFloat = 32
    /// Regions of one screen: sidebar to content.
    static let region: CGFloat = 48
}

extension View {
    /// The screen margin, as on Android: `block` on a wide screen, `group` on a compact one
    /// (an iPhone held upright or a narrow iPad window).
    func gutter(_ edges: Edge.Set = .all) -> some View {
        modifier(Gutter(edges: edges))
    }
}

private struct Gutter: ViewModifier {
    let edges: Edge.Set
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var sizeClass
    #endif

    func body(content: Content) -> some View {
        #if os(iOS)
        content.padding(edges, sizeClass == .compact ? Space.group : Space.block)
        #else
        content.padding(edges, Space.block)
        #endif
    }
}
