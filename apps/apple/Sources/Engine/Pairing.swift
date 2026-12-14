import Foundation
import os

/// Glue between the setup sheets and `rp-ffi`'s pairing calls. All logic (sign-in exchange,
/// registration, saving keys) lives in Rust; this only picks threads, paths and wording.
enum Pairing {
    /// Where pairing keys live; `RegistKeys.load` reads the same place.
    static var keysDirectory: URL {
        #if os(macOS)
        FileManager.default.homeDirectoryForCurrentUser.appending(path: ".config/rp")
        #else
        // The container's top level is read-only on iPadOS; Application Support is writable.
        URL.applicationSupportDirectory.appending(path: "rp")
        #endif
    }

    /// `keysDirectory`, created if missing. On iPad it is kept out of iCloud and computer
    /// backups: the keys are a secret for this iPad and console only, and pairing again on a new
    /// iPad takes a minute.
    private static func preparedKeysDirectory() -> URL {
        let dir = keysDirectory
        #if os(iOS)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        var excluded = dir
        try? excluded.setResourceValues(values)
        #endif
        return dir
    }

    /// The defaults key for `accountID`, for views that watch it.
    static let accountIDKey = "psnAccountID"
    /// The PSN account ID registration needs. Not a secret, but personal: kept on this Mac only.
    static var accountID: String? {
        get { UserDefaults.standard.string(forKey: accountIDKey) }
        set { UserDefaults.standard.set(newValue, forKey: accountIDKey) }
    }

    /// The defaults key for `onlineID`.
    static let onlineIDKey = "psnOnlineID"
    /// The PSN name of the account signed in, to show. Missing for a sign-in from before it was kept.
    static var onlineID: String? {
        get { UserDefaults.standard.string(forKey: onlineIDKey) }
        set { UserDefaults.standard.set(newValue, forKey: onlineIDKey) }
    }

    /// Posted on the main actor after a sign-in or a sign-out; `object` is true when signed in.
    /// The library listens: the account decides which consoles play over the internet.
    static let accountChanged = Notification.Name("Couchjet.Pairing.accountChanged")

    /// Forgets the account. Consoles already set up keep their keys and keep working. The
    /// sign-in kept in the Keychain is left alone (`rp` shares it); the app stops using it,
    /// and the next sign-in here replaces it.
    @MainActor
    static func signOut() {
        accountID = nil
        onlineID = nil
        NotificationCenter.default.post(name: accountChanged, object: false)
    }

    /// Exchanges the sign-in redirect for the account and remembers who signed in. The engine
    /// keeps the sign-in itself in the Keychain, for play over the internet.
    /// Saves on the main actor: views watch the account ID through `@AppStorage`.
    /// False when the sign-in worked but couldn't be kept: setup works, play over the internet
    /// will ask to sign in again.
    @MainActor
    static func finishSignIn(redirect: String) async throws -> Bool {
        do {
            let account = try await Task.detached { try psnSignIn(redirect: redirect) }.value
            accountID = account.accountId
            onlineID = account.onlineId
            NotificationCenter.default.post(name: accountChanged, object: true)
            if !account.kept { log.error("sign-in not kept: the Keychain refused") }
            return account.kept
        } catch {
            log.error("sign-in failed: \(String(describing: error), privacy: .private)")
            throw error
        }
    }

    /// Registers with the console and saves its keys. Blocks for up to ~10 s; runs off the main thread.
    /// `localAccountID` is an ID typed for this setup only: it is not kept, and play over the
    /// internet still needs a sign-in. Nil uses the signed-in account.
    static func pair(address: String, pin: String, localAccountID: String? = nil) async throws {
        guard let accountID = localAccountID ?? Pairing.accountID else { throw PairingProblem.notSignedIn }
        let dir = preparedKeysDirectory().path(percentEncoded: false)
        do {
            _ = try await Task.detached {
                try pairConsole(host: address, pin: pin, accountId: accountID, keysDir: dir)
            }.value
        } catch let error as PairingError {
            log.error("pairing failed: \(String(describing: error), privacy: .private)")
            throw PairingProblem(error)
        }
    }

    /// Registers with the console through the signed-in PlayStation account, no code from the
    /// TV, and saves its keys as `pair` does. A few seconds, up to about two minutes when
    /// PlayStation Network is slow; runs off the main thread. Tried once: never retried here.
    static func pairThroughAccount(internetID: String) async throws {
        let dir = preparedKeysDirectory().path(percentEncoded: false)
        do {
            _ = try await Task.detached { try pairConsolePsn(consoleId: internetID, keysDir: dir) }.value
        } catch let error as PsnPairingError {
            log.error("account setup failed: \(String(describing: error), privacy: .private)")
            throw AccountPairingProblem(error)
        }
    }

    /// Detail behind the plain error copy, for Console.app. Holds no keys or tokens.
    static let log = Logger(subsystem: "dev.couchjet.app", category: "pairing")
}

enum PairingProblem: LocalizedError {
    case notSignedIn
    case unreachable
    case screenClosed
    case wrongCode
    case timedOut
    case signIn
    case other

    init(_ error: PairingError) {
        switch error {
        case .Unreachable: self = .unreachable
        case .PinScreenNotOpen: self = .screenClosed
        case .WrongPin: self = .wrongCode
        case .Timeout: self = .timedOut
        case .SignIn: self = .signIn
        case .Other: self = .other
        }
    }

    var errorDescription: String? {
        switch self {
        case .notSignedIn: "Sign in to PlayStation Network first."
        case .unreachable: "Your PlayStation didn’t answer. Make sure it’s on and on the same network as this \(ThisDevice.name)."
        case .screenClosed: "The code screen on your PlayStation closed. Open it again and type the new code."
        case .wrongCode: "That code didn’t match. Check the TV and try again."
        case .timedOut: "Your PlayStation stopped answering partway through. Try again."
        // The detail behind these two is technical (HTTP, sockets); the person can only retry.
        case .signIn: "Signing in to PlayStation Network didn’t work. Try again."
        case .other: "Setup didn’t finish. Try again with a new code. If it keeps failing, restart your PlayStation."
        }
    }
}

/// Why setup through the PlayStation account didn't finish, in words a person can act on. A
/// code from the TV always works instead, so most of these point there.
enum AccountPairingProblem: LocalizedError, Equatable {
    case alreadySetUp
    case stillRunning
    case notLinked
    case remotePlayOff
    case signInNeeded
    case unreachable
    case notSaved
    case other

    init(_ error: PsnPairingError) {
        switch error {
        case .AlreadyPaired: self = .alreadySetUp
        case .AlreadyRunning: self = .stillRunning
        case .NotLinked: self = .notLinked
        case .RemotePlayOff: self = .remotePlayOff
        case .SignInNeeded: self = .signInNeeded
        case .Unreachable, .NoPath: self = .unreachable
        case .NotSaved: self = .notSaved
        case .PsnUnavailable, .Other: self = .other
        }
    }

    var errorDescription: String? {
        switch self {
        case .alreadySetUp: "A PlayStation with this name is already set up on this \(ThisDevice.name). Nothing was changed. To set it up again, use a code from your TV."
        case .stillRunning: "Setup through your account is still running. Wait a moment, then try again."
        case .notLinked: "This PlayStation isn’t linked to your PlayStation Network account anymore. Use a code from your TV instead."
        case .remotePlayOff: "Remote Play is off on this PlayStation. Turn it on in Settings ›\u{00A0}System ›\u{00A0}Remote Play, then try again."
        case .signInNeeded: "Sign in to PlayStation Network again, or use a code from your TV instead."
        case .unreachable: "Your PlayStation didn’t answer. Make sure it’s on or in rest mode, then try again, or use a code from your TV."
        case .notSaved: "Your PlayStation answered, but setup couldn’t be saved on this \(ThisDevice.name). Use a code from your TV instead."
        case .other: "Setup through your account didn’t finish. Try again, or use a code from your TV instead."
        }
    }
}
