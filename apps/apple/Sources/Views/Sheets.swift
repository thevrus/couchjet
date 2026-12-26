import SwiftUI

struct PairingSheet: View {
    let console: Console
    @Environment(Library.self) private var library
    @Environment(\.dismiss) private var dismiss
    @State private var code = ""
    @State private var isPairing = false
    @State private var error: String?
    /// Watched, so a sign-in finishing in its own sheet moves this one on to the code.
    @AppStorage(Pairing.accountIDKey) private var accountID: String?
    private var isSignedIn: Bool { accountID != nil }
    @State private var isSigningIn = false
    /// The person chose the code from the TV over setup through the account.
    @State private var usesCode = false
    /// A typed account ID for this setup only. It is not kept as a sign-in.
    @State private var manualMode = false
    @State private var manualId = ""
    @FocusState private var focused: Bool
    @FocusState private var accountFocused: Bool

    /// Setup through the account is the default where it can work (see
    /// `Console.canPairThroughAccount`); the code from the TV stays one click away.
    private var usesAccount: Bool { isSignedIn && console.canPairThroughAccount && !usesCode }

    /// The real engine needs a PSN account ID to pair; the mock doesn't.
    private var needsSignIn: Bool {
        #if DEBUG
        if library.engine is MockEngine { return false }
        #endif
        return !isSignedIn
    }

    var body: some View {
        Group {
            if needsSignIn && manualMode {
                FormSheet(
                    title: "Set Up \(console.name)",
                    instructions: "This only sets \(console.name) up on this \(ThisDevice.name). Type your PSN account ID, the Base64 value or the numeric user ID, not your online name or password. Play over the internet still needs a sign-in. \(instructions)",
                    message: manualMessage, isError: manualMessage != nil,
                    primaryTitle: "Set Up", isBusy: isPairing,
                    canSubmit: code.count == 8 && localAccountID != nil,
                    submit: { Task { await pair() } }
                ) {
                    VStack(spacing: Space.related) {
                        TextField("Account ID", text: $manualId)
                            .textFieldStyle(.plain)
                            .font(.body.monospaced())
                            .multilineTextAlignment(.center)
                            .autocorrectionDisabled()
                            #if os(iOS)
                            .textInputAutocapitalization(.never)
                            .keyboardType(.asciiCapable)
                            #endif
                            .focused($accountFocused)
                            .disabled(isPairing)
                            .onChange(of: manualId) { error = nil }
                        CodeField(code: $code, isDisabled: isPairing)
                            .onChange(of: code) { error = nil }
                        Button("Use PlayStation Network sign-in instead", action: useSignIn)
                            .padTarget("useSignIn", shape: .rect, action: useSignIn)
                            #if os(macOS)
                            .buttonStyle(.link)
                            #else
                            .buttonStyle(.borderless)
                            #endif
                            .font(.callout)
                            .disabled(isPairing)
                    }
                }
                .onAppear { accountFocused = true }
            } else if needsSignIn {
                FormSheet(
                    title: "Set Up \(console.name)",
                    instructions: "Step 1 of 2. Sign in to PlayStation Network so your PlayStation knows this \(ThisDevice.name) is yours. Your password goes to Sony, not to Couchjet. Then you’ll type a code from your TV, so stay near the console.",
                    message: nil,
                    primaryTitle: "Sign In", isBusy: false, canSubmit: true,
                    submit: { isSigningIn = true }
                ) {
                    Button("Enter a PSN account ID", action: enterAccountId)
                        .padTarget("accountId", shape: .rect, action: enterAccountId)
                        #if os(macOS)
                        .buttonStyle(.link)
                        #else
                        .buttonStyle(.borderless)
                        #endif
                        .font(.callout)
                }
            } else if usesAccount {
                FormSheet(
                    title: "Set Up \(console.name)",
                    instructions: "\(console.name) is linked to your PlayStation Network account, so this \(ThisDevice.name) can set it up without a code from your TV. Keep it on or in rest mode. It can take up to two minutes.",
                    message: error ?? (isPairing ? "Setting up through your account…" : nil), isError: error != nil,
                    primaryTitle: "Pair with your PlayStation account", isBusy: isPairing, canSubmit: true,
                    submit: { Task { await pairThroughAccount() } }
                ) {
                    Button("Use a code from your TV instead", action: useCode)
                        .padTarget("useCode", shape: .rect, action: useCode)
                    #if os(macOS)
                    .buttonStyle(.link)
                    #else
                    .buttonStyle(.borderless)
                    #endif
                    .font(.callout)
                    .disabled(isPairing)
                }
            } else {
                FormSheet(
                    title: "Set Up \(console.name)", instructions: instructions,
                    message: error, isError: true,
                    primaryTitle: "Set Up", isBusy: isPairing, canSubmit: code.count == 8,
                    submit: { Task { await pair() } }
                ) {
                    VStack(spacing: Space.related) {
                        CodeField(code: $code, isDisabled: isPairing)
                            .focused($focused)
                            .onChange(of: code) { error = nil }
                        if isSignedIn {
                            Button("Use a different PlayStation Network account", action: switchAccount)
                                .padTarget("switchAccount", shape: .rect, action: switchAccount)
                            #if os(macOS)
                            .buttonStyle(.link)
                            #else
                            .buttonStyle(.borderless)
                            #endif
                            .font(.callout)
                            .disabled(isPairing)
                        }
                    }
                }
                .onAppear { focused = true }
            }
        }
        .sheet(isPresented: $isSigningIn) {
            PSNSignInSheet {}
        }
        // A swipe down on iPad would hide a setup that keeps running.
        .interactiveDismissDisabled(isPairing)
    }

    private func useCode() {
        usesCode = true
        error = nil
    }

    private func enterAccountId() {
        manualMode = true
        error = nil
    }

    private func useSignIn() {
        manualMode = false
        manualId = ""
        code = ""
        error = nil
    }

    /// The typed ID, once it is the 8-byte account ID pairing wants. Not kept.
    private var localAccountID: String? { normalizeAccountId(input: manualId) }

    private var manualMessage: String? {
        if let error { return error }
        let typed = manualId.trimmingCharacters(in: .whitespacesAndNewlines)
        if !typed.isEmpty && localAccountID == nil {
            return "That isn’t a PSN account ID. Use the Base64 value or the numeric user ID."
        }
        return nil
    }

    /// One try per press: a failure is shown, never retried on its own (each registration may
    /// add this device on the console again).
    private func pairThroughAccount() async {
        guard !isPairing else { return }
        isPairing = true
        defer { isPairing = false }
        error = nil
        do {
            try await library.pairThroughAccount(console)
            dismiss()
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func switchAccount() {
        Pairing.signOut()
        error = nil
    }

    private var instructions: String {
        // The code screen is in the console's own menus: a console at rest has to be woken first.
        let wake = console.state == .resting ? "Turn on \(console.name) first. " : ""
        return switch console.model {
        case .ps5: wake + "On your PlayStation 5, go to Settings ›\u{00A0}System ›\u{00A0}Remote Play ›\u{00A0}Pair Device (Link Device on older system software). Type the 8-digit code you see on your TV."
        case .ps4: wake + "On your PlayStation 4, go to Settings ›\u{00A0}Remote Play Connection Settings ›\u{00A0}Add Device. Type the 8-digit code you see on your TV."
        }
    }

    private func pair() async {
        guard !isPairing else { return }
        isPairing = true
        defer { isPairing = false }
        do {
            try await library.pair(console.id, pin: code, accountID: needsSignIn && manualMode ? localAccountID : nil)
            dismiss()
        } catch {
            self.error = error.localizedDescription
            code = ""
        }
    }
}

/// Eight digits, shown as two groups of four, the way the console displays them.
private struct CodeField: View {
    @Binding var code: String
    var isDisabled: Bool
    @ScaledMetric(relativeTo: .title) private var size: CGFloat = 34

    var body: some View {
        TextField("0000 0000", text: Binding(
            get: { code.count > 4 ? "\(code.prefix(4)) \(code.dropFirst(4))" : code },
            set: { code = String($0.filter(\.isNumber).prefix(8)) }
        ))
        .textFieldStyle(.plain)
        .font(.system(size: size, weight: .semibold, design: .monospaced))
        .tracking(4)
        .multilineTextAlignment(.center)
        .padding(.vertical, Space.related)
        .background(.quinary, in: .rect(cornerRadius: 12))
        #if os(iOS)
        .keyboardType(.numberPad)
        #endif
        .disabled(isDisabled)
        .accessibilityLabel("Code from your TV")
    }
}

/// The console's login passcode, asked for before the game starts. The digits live only in
/// this sheet's state, are cleared as soon as they are sent or the sheet closes, and are
/// never logged or saved.
struct PasscodeSheet: View {
    let consoleName: String
    let prompt: StreamSession.PasscodePrompt
    let submit: (String) -> Void
    /// Ends the session.
    let cancel: () -> Void
    @State private var code = ""
    @FocusState private var focused: Bool

    private var isChecking: Bool { prompt == .checking }

    var body: some View {
        FormSheet(
            title: "Enter Passcode",
            instructions: "Type the 4-digit passcode you use to log in on \(consoleName).",
            message: message, isError: prompt == .asking(wrong: true),
            primaryTitle: "Continue", isBusy: isChecking, canSubmit: code.count == 4,
            submit: send, cancel: cancel
        ) {
            PasscodeField(code: $code, isDisabled: isChecking)
                .focused($focused)
        }
        .interactiveDismissDisabled()
        .onAppear { focused = true }
        // Asked again: the field is enabled once more and takes the keyboard back.
        .onChange(of: prompt) { if !isChecking { focused = true } }
        .onDisappear { code = "" }
    }

    private var message: String? {
        switch prompt {
        case .checking: "Checking…"
        case .asking(wrong: true): "That passcode didn’t work."
        case .asking(wrong: false): nil
        }
    }

    private func send() {
        guard code.count == 4, !isChecking else { return }
        let typed = code
        code = ""
        submit(typed)
    }
}

/// Four digits, hidden as they are typed.
private struct PasscodeField: View {
    @Binding var code: String
    var isDisabled: Bool
    @ScaledMetric(relativeTo: .title) private var size: CGFloat = 34

    var body: some View {
        SecureField("Passcode", text: Binding(
            get: { code },
            set: { code = String($0.filter { $0.isASCII && $0.isNumber }.prefix(4)) }
        ))
        .textFieldStyle(.plain)
        .font(.system(size: size, weight: .semibold, design: .monospaced))
        .tracking(8)
        .multilineTextAlignment(.center)
        .padding(.vertical, Space.related)
        .background(.quinary, in: .rect(cornerRadius: 12))
        #if os(iOS)
        .keyboardType(.numberPad)
        #endif
        .disabled(isDisabled)
        .accessibilityLabel("Passcode")
    }
}

struct AddConsoleSheet: View {
    @Environment(Library.self) private var library
    @Environment(\.dismiss) private var dismiss
    @State private var address = ""
    @State private var isSearching = false
    @State private var error: String?
    @FocusState private var focused: Bool
    @ScaledMetric(relativeTo: .title2) private var addressSize: CGFloat = 28

    var body: some View {
        FormSheet(
            title: "Add PlayStation",
            instructions: "Type its IP address. On the PlayStation, it’s under Settings ›\u{00A0}Network ›\u{00A0}Connection Status.",
            message: message, isError: error != nil,
            primaryTitle: "Add", isBusy: isSearching, canSubmit: isValid,
            submit: submit
        ) {
            TextField("IP Address", text: Binding(
                get: { address },
                // Digits and dots only; some decimal pads type a comma for the dot.
                set: { address = String($0.replacingOccurrences(of: ",", with: ".").filter { $0.isASCII && ($0.isNumber || $0 == ".") }.prefix(15)) }
            ), prompt: Text("192.168.1.30"))
            .textFieldStyle(.plain)
            .font(.system(size: addressSize, weight: .semibold, design: .monospaced))
            .multilineTextAlignment(.center)
            .padding(.vertical, Space.related)
            .background(.quinary, in: .rect(cornerRadius: 12))
            #if os(iOS)
            .keyboardType(.decimalPad)
            .textInputAutocapitalization(.never)
            #endif
            .autocorrectionDisabled()
            .focused($focused)
            .onSubmit(submit)
            .onChange(of: address) { error = nil }
            .disabled(isSearching)
            .accessibilityLabel("IP address")
        }
        .onAppear { focused = true }
    }

    private var trimmed: String { address.trimmingCharacters(in: .whitespaces) }

    private var parts: [Substring] { trimmed.split(separator: ".", omittingEmptySubsequences: false) }

    private var isValid: Bool {
        parts.count == 4 && parts.allSatisfy { UInt8($0) != nil }
    }

    /// Still on its way to an address: no part over 255, no more than four parts.
    private var canBecomeValid: Bool {
        parts.count <= 4 && parts.allSatisfy { $0.isEmpty || UInt8($0) != nil }
    }

    private var message: String? {
        if let error { return error }
        if isSearching { return "Looking for it…" }
        if !canBecomeValid { return "Each number goes up to 255, as in 192.168.1.30." }
        return nil
    }

    private func submit() {
        guard isValid else { return }
        Task { await find() }
    }

    private func find() async {
        guard !isSearching else { return }
        isSearching = true
        defer { isSearching = false }
        do {
            try await library.add(address: trimmed)
            dismiss()
        } catch {
            self.error = error.localizedDescription
        }
    }
}

/// Settings › Send Feedback. Sends the text, and the diagnostics report when ticked, to PostHog.
struct FeedbackSheet: View {
    @Environment(\.dismiss) private var dismiss
    @State private var message = ""
    @State private var includesReport = false
    @State private var phase = Phase.editing
    @State private var sending: Task<Void, Never>?
    @State private var error: String?
    @FocusState private var focused: Bool

    private enum Phase { case editing, sending, sent }

    /// Scans to the first visible character instead of trimming a copy on every keystroke.
    private var hasText: Bool { message.contains { !$0.isWhitespace } }

    var body: some View {
        FormSheet(
            title: "Send Feedback",
            instructions: "Bugs, ideas, anything. It’s anonymous, so add your email if you’d like a reply.",
            message: error ?? (phase == .sent ? "Sent. Thank you." : nil), isError: error != nil,
            primaryTitle: "Send", isBusy: phase == .sending, canSubmit: hasText && phase == .editing,
            submit: send
        ) {
            VStack(alignment: .leading, spacing: Space.related) {
                TextEditor(text: $message)
                    .font(.body)
                    .scrollContentBackground(.hidden)
                    .focused($focused)
                    .padding(Space.item)
                    .frame(height: 160)
                    .background(.background, in: .rect(cornerRadius: 8))
                    .overlay(alignment: .topLeading) {
                        if message.isEmpty {
                            Text("Describe your feedback…")
                                .foregroundStyle(.tertiary)
                                .padding(.horizontal, Space.item + 5)
                                // Lines up with the editor's text: its padding plus the text view's own inset (5 pt line-fragment padding on the side; iOS's TextEditor adds 8 pt above the first line).
                                #if os(iOS)
                                .padding(.vertical, Space.item + 8)
                                #else
                                .padding(.vertical, Space.item)
                                #endif
                                .allowsHitTesting(false)
                        }
                    }
                    .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(.quaternary))
                    .disabled(phase != .editing)
                    .onChange(of: message) { error = nil }
                Toggle(isOn: $includesReport) {
                    VStack(alignment: .leading, spacing: Space.bond) {
                        Text("Include a diagnostics report")
                        Text("App and system versions, your settings and the last minute of your last game. Your console’s name, addresses and keys are left out.")
                            .font(.callout)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .padToggle("includeReport", $includesReport)
                .disabled(phase != .editing)
            }
        }
        .onAppear { focused = true }
        // A sheet closed mid-send or before its own delayed close must not close the next one.
        .onDisappear { sending?.cancel() }
    }

    private func send() {
        guard hasText, phase == .editing else { return }
        // Checked before the report is built, so a build that can't send doesn't build it.
        guard let config = PostHog.config() else {
            error = "This build can’t send feedback."
            return
        }
        let request = Feedback.request(
            message: message.trimmingCharacters(in: .whitespacesAndNewlines),
            report: includesReport ? DiagnosticsReport.current() : nil, config: config)
        phase = .sending
        error = nil
        sending = Task {
            guard await PostHog.post(request) else {
                phase = .editing
                error = "Couldn’t send. Check your connection and try again."
                return
            }
            phase = .sent
            try? await Task.sleep(for: .seconds(1.5))
            guard !Task.isCancelled else { return }
            dismiss()
        }
    }
}

/// Title, instructions, one field, a status line and Cancel plus the primary action.
/// The status line keeps its height when empty so the buttons don't jump.
private struct FormSheet<Field: View>: View {
    let title: String
    let instructions: String
    let message: String?
    var isError = false
    let primaryTitle: String
    let isBusy: Bool
    let canSubmit: Bool
    let submit: () -> Void
    /// Cancel's action; closes the sheet when nil.
    var cancel: (() -> Void)? = nil
    @ViewBuilder let field: Field
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: Space.none) {
            Text(title)
                .font(.title2.weight(.bold))
            Text(instructions)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.top, Space.item)

            field
                .padding(.top, Space.group)

            Text(message ?? " ")
                .font(.callout)
                .foregroundStyle(isError ? AnyShapeStyle(.red) : AnyShapeStyle(.secondary))
                .padding(.top, Space.item)
                .accessibilityHidden(message == nil)

            HStack {
                Spacer()
                Button("Cancel", role: .cancel, action: close)
                    .padTarget("cancel", action: close)
                    .keyboardShortcut(.cancelAction)
                    // A sheet with its own Cancel (the passcode) can always be left.
                    .disabled(!canClose)
                Button(action: submit) {
                    // Fixed width so the spinner swap doesn't resize the button.
                    ZStack {
                        Text(primaryTitle).opacity(isBusy ? 0 : 1)
                        if isBusy { ProgressView().controlSize(.small) }
                    }
                    .frame(minWidth: 44)
                }
                .padTarget("submit", isDefault: true, action: submit)
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(!canSubmit || isBusy)
            }
            .controlSize(.large)
            .padding(.top, Space.inset)
        }
        .padding(Space.group)
        #if os(macOS)
        .frame(width: 440)
        #else
        .frame(idealWidth: 440, maxWidth: 440)
        #endif
        #if os(iOS)
        // The sheet hugs the form instead of a tall, mostly empty iPad sheet.
        .presentationSizing(.fitted)
        #endif
        // Circle (B) is Cancel.
        .padFocusScope(.sheet) { if canClose { close() } }
    }

    private var canClose: Bool { !isBusy || cancel != nil }

    private func close() {
        if let cancel { cancel() } else { dismiss() }
    }
}
