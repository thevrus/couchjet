import AppIntents
import SwiftUI
import WidgetKit

@main
struct CouchjetWidgets: WidgetBundle {
    var body: some Widget { PlayWidget() }
}

/// Optional: which PlayStation, for people with several. Typed, because a widget can't see the app's
/// console list without an App Group (see project.yml). Empty plays the last one played.
struct PlayWidgetIntent: WidgetConfigurationIntent {
    static let title: LocalizedStringResource = "PlayStation"
    static let description = IntentDescription("Choose the PlayStation this widget plays on.")

    @Parameter(title: "PlayStation name (optional)", description: "The name Couchjet shows for it. Leave empty to play the last one you played.")
    var consoleName: String?

    init() {}
    init(consoleName: String?) { self.consoleName = consoleName }
}

struct PlayEntry: TimelineEntry {
    let date: Date
    /// The name the person typed, trimmed; nil when they left it empty.
    let consoleName: String?
}

struct PlayProvider: AppIntentTimelineProvider {
    func placeholder(in context: Context) -> PlayEntry { PlayEntry(date: .now, consoleName: "PS5") }

    func snapshot(for configuration: PlayWidgetIntent, in context: Context) async -> PlayEntry {
        entry(for: configuration)
    }

    func timeline(for configuration: PlayWidgetIntent, in context: Context) async -> Timeline<PlayEntry> {
        // Nothing here changes by itself; an edit reloads it.
        Timeline(entries: [entry(for: configuration)], policy: .never)
    }

    private func entry(for configuration: PlayWidgetIntent) -> PlayEntry {
        let name = configuration.consoleName?.trimmingCharacters(in: .whitespacesAndNewlines)
        return PlayEntry(date: .now, consoleName: name?.isEmpty == false ? name : nil)
    }
}

struct PlayWidget: Widget {
    let kind = "dev.couchjet.widget.play"

    var body: some WidgetConfiguration {
        AppIntentConfiguration(kind: kind, intent: PlayWidgetIntent.self, provider: PlayProvider()) { entry in
            PlayWidgetView(entry: entry)
                .containerBackground(Palette.surface, for: .widget)
        }
        .configurationDisplayName("Play")
        .description("Start playing on your PlayStation.")
        .supportedFamilies([.systemSmall, .systemMedium])
        .contentMarginsDisabled()
    }
}

/// PlayStation blue on a dark neutral surface, the same as the app. Text on the blue is white.
private enum Palette {
    static let surface = Color(red: 0.075, green: 0.075, blue: 0.08)
    static let blue = Color(red: 0.0, green: 0.44, blue: 0.82)
    static func secondary(_ contrast: ColorSchemeContrast) -> Color {
        contrast == .increased ? .white : .white.opacity(0.62)
    }
}

struct PlayWidgetView: View {
    let entry: PlayEntry
    @Environment(\.widgetFamily) private var family
    @Environment(\.widgetRenderingMode) private var renderingMode
    @Environment(\.colorSchemeContrast) private var contrast

    private var name: String { entry.consoleName ?? "PlayStation" }

    var body: some View {
        Group {
            if family == .systemMedium { medium } else { small }
        }
        .padding(Space.inset)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .widgetURL(playURL)
    }

    /// Touching the widget opens Couchjet at this link, and the app plays. The name is left out
    /// when the person set none, so the app plays the last console played.
    private var playURL: URL {
        var link = URLComponents()
        link.scheme = "couchjet"
        link.host = "play"
        if let name = entry.consoleName { link.queryItems = [URLQueryItem(name: "name", value: name)] }
        return link.url ?? URL(string: "couchjet://play")!
    }

    private var medium: some View {
        HStack(alignment: .bottom, spacing: Space.related) {
            VStack(alignment: .leading, spacing: Space.none) {
                logo
                Spacer(minLength: Space.item)
                Text(name)
                    .font(.title2.weight(.semibold))
                    .foregroundStyle(.white)
                    .lineLimit(2)
                    .minimumScaleFactor(0.7)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
            playButton
                .frame(width: 120)
        }
    }

    private var small: some View {
        VStack(alignment: .leading, spacing: Space.none) {
            logo
            Spacer(minLength: Space.item)
            Text(name)
                .font(.headline)
                .foregroundStyle(.white)
                .lineLimit(2)
                .minimumScaleFactor(0.8)
                .padding(.bottom, Space.item)
            playButton
        }
    }

    private var logo: some View {
        Image(systemName: "playstation.logo")
            .font(.title3)
            .foregroundStyle(Palette.secondary(contrast))
    }

    /// Full colour: white on PS blue. Tinted or clear: the system tints the fill, so the label
    /// stays the primary colour on a quiet fill and never shares the tint. Not a Button: the
    /// whole widget is one link (`widgetURL`), the way Apple opens an app from a widget.
    private var playButton: some View {
        let fullColor = renderingMode == .fullColor
        return Label("Play", systemImage: "play.fill")
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(fullColor ? AnyShapeStyle(.white) : AnyShapeStyle(.primary))
            .frame(maxWidth: .infinity, minHeight: 36, maxHeight: 36)
            .background {
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .fill(fullColor ? AnyShapeStyle(Palette.blue) : AnyShapeStyle(.fill.secondary))
                    .widgetAccentable()
            }
            .accessibilityLabel("Play \(name)")
    }
}
