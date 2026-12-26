import SwiftUI

/// The licence texts of the code Couchjet ships, from `licenses.json`, which
/// `tools/licenses/gen.py` writes. Packages that share one text are listed together.
struct LicensesPage: View {
    @State private var open: Set<Int> = []
    private let entries = LicenseEntry.forThisApp

    var body: some View {
        Form {
            Section {
                Text("Couchjet is free software under the GNU AGPL 3.0. It is built with these open-source packages, each under its own license.")
                    .foregroundStyle(.secondary)
            }
            Section {
                ForEach(entries.indices, id: \.self) { index in
                    DisclosureGroup(isExpanded: expanded(index)) {
                        Text(entries[index].text)
                            .font(.system(.caption, design: .monospaced))
                            .textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                            .padding(.vertical, Space.bond)
                    } label: {
                        Text(entries[index].packages.joined(separator: ", "))
                            .lineLimit(3)
                    }
                    .padTarget("license.\(index)", shape: .rect) { toggle(index) }
                }
            }
        }
        .formStyle(.grouped)
    }

    private func expanded(_ index: Int) -> Binding<Bool> {
        Binding { open.contains(index) } set: { isOpen in
            if isOpen { open.insert(index) } else { open.remove(index) }
        }
    }

    private func toggle(_ index: Int) {
        if open.contains(index) { open.remove(index) } else { open.insert(index) }
    }
}

/// One licence text and the packages it covers.
struct LicenseEntry: Decodable {
    let packages: [String]
    let platforms: [String]
    let text: String

    /// The entries for the app this is: the Mac app or the iPad app.
    static var forThisApp: [LicenseEntry] {
        #if os(macOS)
        let platform = "mac"
        #else
        let platform = "ipad"
        #endif
        guard let url = Bundle.main.url(forResource: "licenses", withExtension: "json"),
              let data = try? Data(contentsOf: url),
              let all = try? JSONDecoder().decode([LicenseEntry].self, from: data)
        else { return [] }
        return all.filter { $0.platforms.contains(platform) }
    }
}
