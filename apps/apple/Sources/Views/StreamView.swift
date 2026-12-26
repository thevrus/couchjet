import AVFoundation
import SwiftUI

struct StreamView: View {
    let consoleID: Console.ID
    @Environment(Library.self) private var library
    @Environment(Controllers.self) private var controllers
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @AppStorage(SettingKey.quality) private var quality = StreamQuality.auto
    @AppStorage(SettingKey.hdr) private var hdr = true
    @AppStorage(SettingKey.frameRate) private var frameRate = 60
    @AppStorage(SettingKey.bitrateManual) private var bitrateManual = false
    @AppStorage(SettingKey.bitrateMbps) private var bitrateMbps = StreamBitrate.defaultMbps
    @AppStorage(SettingKey.sharpen) private var sharpen = false
    @AppStorage(SettingKey.upscale) private var upscale = false
    @AppStorage(SettingKey.generatedFrames) private var generatedFrames = false
    @AppStorage(SettingKey.deband) private var deband = false
    @AppStorage(SettingKey.chroma) private var chroma = false
    @AppStorage(SettingKey.pictureFit) private var pictureFit = PictureFit.fit
    @AppStorage(SettingKey.microphone) private var microphone = false
    @AppStorage(SettingKey.soundMuted) private var soundMuted = false
    @AppStorage(SettingKey.soundVolume) private var soundVolume = 1.0
    @State private var session = StreamSession()
    @State private var video = VideoLayer()
    /// Voice chat is part of this session (setting on and the Mac allows the microphone).
    @State private var hasMic = false
    @State private var controlsOwner = UUID()
    /// Couchjet was left from another of its windows (library, Settings, a sheet): coming back
    /// returns there, not to the game.
    @State private var leftFromOtherWindow = false
    /// Until this uptime, a Space switch away from the game undoes itself: the Dock switches
    /// Spaces about 0.2 s after Couchjet handles the click.
    @State private var holdSpaceUntil: TimeInterval = 0
    #if os(macOS)
    /// What the engine was last told, and the wait before telling it the window shows again.
    @State private var videoShown = true
    @State private var showAfterSettle: Task<Void, Never>?
    #endif
    @State private var window: PlatformWindow?
    @State private var wentFullScreen = false
    @State private var attempt = 0
    /// The PlayStation Network sign-in sheet, over a failure that asks for it.
    @State private var signingIn = false
    /// The bar over the game. In full screen it makes the window server composite the picture
    /// (about a frame later, and frames replaced before they reach the screen), so it comes up
    /// only for the person: the pointer moving, a tap or click, or the menu closing.
    @State private var chromeVisible = false
    /// Where the pointer was at the last hover report, and when. Hover also reports a pointer
    /// that stayed put while the window changed under it (the app becoming active, back from
    /// Picture in Picture), and that isn't the person reaching for the bar.
    @State private var lastPointer: (at: CGPoint, time: TimeInterval)?
    @State private var hideTask: Task<Void, Never>?
    /// Brought up by holding PS: the bar stays until it is held again.
    @State private var chromePinned = false
    /// Whether this session asked for HDR, for the HDR switch.
    @State private var askedHDR = false
    /// When the picture first arrived, for the play-time readout.
    @State private var playingSince: Date?
    /// Started with Play Over the Internet; kept for retries and picture changes.
    @State private var overInternet = false
    /// The details popover keeps the bar up; it is its own window, so hovering it moves nothing here.
    @State private var detailsOpen = false
    /// Set, to the name of the new setting, while the stream restarts for a Picture or HDR
    /// change; the game keeps running.
    @State private var switchingTo: String?
    /// The Picture setting this session started with; Settings may change the stored one meanwhile.
    @State private var runningQuality = StreamQuality.auto
    /// The connecting screen has opened into the game since the last connect.
    @State private var arrived = false
    /// The quick menu is over the game (⌘K, the bar's grid button, or the Stream menu).
    @State private var quickMenuOpen = false
    /// A controller came or went, or the network turned bad.
    @State private var toast: Toast?
    /// Smoother motion said once that it can't keep up; the engine keeps retrying on its own,
    /// so saying it again each time would only nag.
    @State private var toldFramegenBehind = false
    /// A network notice the quick menu held back, given once the game is back in view.
    @State private var heldNetNotice: Toast?
    @AppStorage(SettingKey.chimes) private var chimes = true
    /// The game has been up and no disconnect sound has played for it yet.
    @State private var owesGoodbye = false

    #if os(macOS)
    /// Picture in Picture: the game in a small window that floats over other apps.
    @State private var miniWindow = MiniWindow()
    /// The window's refresh, visibility and focus in the log, on change.
    @State private var refreshLog = RefreshLog()
    /// The setting: switching to another app puts the game in Picture in Picture.
    @AppStorage(SettingKey.pictureInPicture) private var autoPiP = false
    #endif
    private var inPiP: Bool {
        #if os(macOS)
        miniWindow.isOn
        #else
        false
        #endif
    }

    /// The bar is over the game.
    private var hudShown: Bool {
        session.phase == .streaming && !arrivalPending && !quickMenuOpen && chromeVisible
            && switchingTo == nil && !inPiP && library.console(consoleID) != nil
    }

    /// Keys and the mouse are playing the game and the pointer is hidden (Mac).
    private var pointerHeld: Bool {
        #if os(macOS)
        controllers.pointerCaptured
        #else
        false
        #endif
    }

    #if os(macOS)
    /// The pointer-release hint was shown in this window.
    @State private var toldPointer = false
    /// What `Controllers` needs to know to hold the pointer over this game (`PointerHold`).
    private var pointerGame: PointerGame {
        PointerGame(playing: session.phase == .streaming && !arrivalPending && switchingTo == nil,
                    small: inPiP, menuOpen: quickMenuOpen)
    }

    private func updatePointer() {
        guard let window else { return }
        let game = pointerGame
        controllers.updatePointer(in: window, playing: game.playing, small: game.small, menuOpen: game.menuOpen)
    }

    /// Once per window, the first time the pointer is taken: how to get it back.
    private func tellPointerRelease() {
        guard !toldPointer, window?.isKeyWindow == true else { return }
        toldPointer = true
        toast = Toast(symbol: "computermouse", text: "Press Option-Command to get the pointer back.")
    }

    private func clickedGame() {
        guard let window else { return }
        let game = pointerGame
        controllers.clickedGame(in: window, playing: game.playing, small: game.small, menuOpen: game.menuOpen)
    }
    #endif

    #if os(iOS)
    /// The setting: leaving Couchjet mid-game keeps it showing in the system's small window.
    @AppStorage(SettingKey.pictureInPicture) private var padPictureInPicture = false
    /// While the game is up or briefly reconnecting, the engine feeds Picture in Picture.
    private var feedsPictureInPicture: Bool {
        padPictureInPicture && (session.phase == .streaming || session.phase == .reconnecting)
    }
    @AppStorage(SettingKey.touchControls) private var touchControls = true
    private var touchControlsActive: Bool {
        touchControls && controllers.pads.isEmpty && session.phase == .streaming && !arrivalPending
            && !quickMenuOpen && switchingTo == nil
    }
    /// The picture's view size, for the pinch.
    @State private var videoSize = CGSize.zero
    /// The zoom when the pinch began.
    @State private var pinchStart: PictureZoom?
    /// The zoom and the finger's travel when the drag began, or when a pinch last let go of it.
    @State private var panStart: (zoom: PictureZoom, travel: CGSize)?
    /// Pinch to zoom, only while the on-screen controls are away: they take every finger in the
    /// lower corners and both sides of the middle (`TouchPadModel.claims`), so a pinch there
    /// would steer a stick or press a button, and a drag to move about would be a stick too.
    private var zoomAllowed: Bool {
        session.phase == .streaming && !arrivalPending && !touchControlsActive && !quickMenuOpen
            && switchingTo == nil && handheld == nil
    }
    /// Screen, safe area, camera clearance and the laptop-pose fold, for the handheld layout.
    @State private var handheldReading = HandheldReading()
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    @Environment(\.verticalSizeClass) private var verticalSizeClass
    /// Held upright with no controller, and with regular width and height (an iPad, or iPhone
    /// Duo's inner display), the picture runs edge to edge and the controls sit on the body
    /// below it. Nil on an ordinary iPhone and on the Duo's outer display: those are compact
    /// width, and the controls stay over the game. Landscape, Split View, Slide Over and a small
    /// window do too.
    private var handheld: HandheldReading.Placed? {
        guard touchControls, controllers.pads.isEmpty, !inPiP,
              session.phase == .streaming || session.phase == .reconnecting else { return nil }
        return handheldReading.placed(regularWidth: horizontalSizeClass == .regular,
                                      regularHeight: verticalSizeClass == .regular)
    }
    #endif
    /// A pinch on top of the fit (iPad and iPhone). Always none on the Mac.
    @State private var zoom = PictureZoom.none

    /// The first picture is in and the connecting screen is still opening onto it.
    private var arrivalPending: Bool { session.phase == .streaming && !arrived }
    private var showsConnecting: Bool {
        session.phase == .waking || session.phase == .connecting || arrivalPending
    }

    var body: some View {
        let console = library.console(consoleID)
        ZStack {
            Color.black
                .ignoresSafeArea()
            #if os(iOS)
            // Under the picture.
            if let handheld {
                HandheldBody(frame: handheld.frame)
                    .ignoresSafeArea()
                    .allowsHitTesting(false)
                    .transition(.opacity)
            }
            #endif
            // Always present, so the engine's layer is sized before the first frame.
            // Picture in Picture shows the whole picture: the Mac's small window is 16:9 anyway,
            // and the iPad's has a layer of its own (`PictureInPicture`).
            VideoLayerView(video: video, sharpen: sharpen, upscale: upscale, generatedFrames: generatedFrames,
                           deband: deband, chroma: chroma, fit: inPiP ? .fit : pictureFit, zoom: zoom)
            #if os(iOS)
                // Upright on an iPad with no controller: edge to edge at the top.
                .frame(width: handheld?.frame.picture.width, height: handheld?.frame.picture.height)
                .padding(.leading, handheld?.frame.picture.minX ?? 0)
                .padding(.top, handheld?.frame.picture.minY ?? 0)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            #endif
                .ignoresSafeArea()
                // A new fit starts unzoomed.
                .onChange(of: pictureFit) { zoom = .none }
            #if os(iOS)
                .onGeometryChange(for: CGSize.self) { $0.size } action: { videoSize = $0 }
                // The on-screen controls can't zoom: they start from the whole fit.
                .onChange(of: touchControlsActive) { _, on in if on { zoom = .none } }
                .onChange(of: videoSize) { _, size in zoom = PictureGeometry.clamped(zoom, in: size, fit: pictureFit) }
                // A gesture cut off when the zoom surface goes away never ends, so drop its start.
                .onChange(of: zoomAllowed) { pinchStart = nil; panStart = nil }
            #endif
            #if os(iOS)
            if zoomAllowed {
                zoomSurface.ignoresSafeArea()
            }
            #endif
            #if os(macOS)
            // A click on the game (not the bar over it) takes the pointer again.
            if pointerGame.playing, !pointerGame.small, !pointerGame.menuOpen, !pointerHeld {
                Color.clear
                    .contentShape(Rectangle())
                    .onTapGesture { clickedGame() }
                    .ignoresSafeArea()
            }
            #endif

            if let console {
                // Outside the switch, so the first frame doesn't swap it for another view: it stays
                // up and opens into the game.
                if showsConnecting {
                    ConnectingView(console: console, step: connectingStep(console),
                                   waking: session.phase == .waking, arriving: arrivalPending,
                                   arrived: finishArrival, cancel: { dismiss() })
                        .transition(.opacity)
                }
                Group {
                    switch session.phase {
                    case .streaming, .waking, .connecting:
                        EmptyView()
                    case .reconnecting:
                        if switchingTo == nil { Reconnecting().ignoresSafeArea() }
                    case .failed(let title, let message):
                        failure(title: title, message: message, retryTitle: "Try Again")
                    case .ended:
                        failure(title: "Disconnected", message: "The connection to \(console.name) ended.",
                                retryTitle: "Reconnect")
                    }
                }
                .transition(.opacity)
            }
            // Over the game until the new picture arrives (the restart reports as reconnecting).
            if let switchingTo, session.phase == .streaming || session.phase == .reconnecting {
                SwitchingPicture(to: switchingTo)
                    .transition(.asymmetric(
                        insertion: .opacity.animation(.easeOut(duration: 0.3)),
                        // The picture is back: get out of its way quickly.
                        removal: .opacity.animation(.easeOut(duration: 0.25))))
            }
            if quickMenuOpen, let console {
                QuickMenu(consoleName: console.name, playingSince: playingSince,
                          stats: session.stats, picture: session.format?.summary,
                          status: [connectionStatus(session.netCheck, rttMs: session.stats.rttMs), session.route?.title]
                              .compactMap { $0 }.joined(separator: " · "),
                          pad: controllers.primary, micMuted: hasMic ? session.micMuted : nil,
                          soundMuted: soundMuted, quality: runningQuality,
                          hdr: console.model == .ps5 && screenShowsHDR ? askedHDR : nil,
                          // The presenter never sharpens HDR, so the switch would claim nothing.
                          sharpen: window?.onBuiltInDisplay == true && !streamIsHDR ? sharpen : nil,
                          deband: deband, chroma: chroma, smoothMotion: smoothMotionOffer,
                          chordOpens: controllers.menuChordWorks, fit: $pictureFit,
                          turningOff: session.isTurningOff,
                          notice: session.turnOffError,
                          setQuality: { quickMenuOpen = false; switchPicture(to: $0) },
                          setHDR: { quickMenuOpen = false; switchHDR(to: $0) },
                          toggleSharpen: { sharpen.toggle() },
                          toggleDeband: { deband.toggle() }, toggleChroma: { chroma.toggle() },
                          toggleSmoothMotion: { generatedFrames.toggle() },
                          press: { controllers.tap($0) },
                          toggleMic: toggleMic, toggleSound: { soundMuted.toggle() },
                          resume: toggleQuickMenu, end: { dismiss() }, endAndRest: endAndRest)
                    .transition(.opacity)
            }
        }
        #if os(iOS)
        // No controller: the game gets on-screen controls, under the bar and the notices.
        .overlay {
            TouchControls(active: touchControlsActive, handheld: handheld, end: { dismiss() })
        }
        #endif
        // Long enough to read the Wi-Fi advice, which used to hold the bar up for 6 s.
        // The quick menu's controls own the bottom edge.
        .toast($toast, edge: quickMenuOpen ? .top : .bottom, for: .seconds(5))
        // Over the connecting screen; goes away when the game starts, the session ends or fails,
        // or the window closes. Cancel ends the session like Stop Playing.
        .sheet(isPresented: Binding(get: { session.passcode != nil }, set: { _ in })) {
            PasscodeSheet(consoleName: console?.name ?? "your PlayStation",
                          prompt: session.passcode ?? .checking,
                          submit: { session.submitPasscode($0, console: consoleID, library: library) },
                          cancel: {
                              // The session ends even if the window stays (a sheet attached).
                              session.end()
                              dismiss()
                          })
        }
        .overlay(alignment: .top) {
            if hudShown, let console {
                HUD(stats: session.stats, netCheck: session.netCheck, route: session.route, consoleName: console.name, turningOff: session.isTurningOff,
                    notice: session.turnOffError, showDetails: $detailsOpen,
                    picture: session.format?.summary ?? "–",
                    quality: runningQuality, setQuality: switchPicture, pad: controllers.primary, playingSince: playingSince,
                    micMuted: hasMic ? session.micMuted : nil,
                    toggleMic: toggleMic, soundMuted: soundMuted, volume: $soundVolume,
                    toggleSound: { soundMuted.toggle() }, pressPS: { controllers.tap(Controllers.psBit) },
                    openMenu: toggleQuickMenu, pictureInPicture: pipAction, end: { dismiss() },
                    endAndRest: endAndRest)
                    .padding(.top, Space.related)
                    .transition(reduceMotion ? .opacity : .move(edge: .top).combined(with: .opacity))
            }
        }
        .pipControls(inPiP: inPiP,
                      showing: inPiP && chromeVisible && session.phase == .streaming && !quickMenuOpen,
                      expand: togglePiP, minimize: minimizePiP, end: { dismiss() })
        .animation(.smooth(duration: 0.35), value: session.phase)
        .animation(.smooth(duration: 0.3), value: chromeVisible)
        // Its glass over the picture costs a frame in full screen: the log says when it's up.
        .onChange(of: hudShown) { _, shown in streamLog.info("hud: \(shown ? "shown" : "hidden", privacy: .public)") }
        // Opened from a key or the PS button many times a session: a short fade, no travel.
        .animation(Motion.toggle, value: quickMenuOpen)
        .onChange(of: inPiP) { _, small in if small { quickMenuOpen = false } }
        // Mid-game, a controller dying or waking is worth a word; it never covers the bar.
        .onChange(of: controllers.pads) { old, new in
            guard session.phase == .streaming else { return }
            toast = Toast.padChange(old: old, new: new) ?? toast
        }
        .onChange(of: detailsOpen) { _, open in
            // Closed because the bar was just hidden: leave it hidden.
            if open { hideTask?.cancel(); chromeVisible = true } else if switchingTo == nil, chromeVisible { revealChrome() }
        }
        .navigationTitle(console?.name ?? "Game")
        .onContinuousHover { phase in
            // A held pointer still reports hovering as the mouse looks around; the bar stays down.
            if case .active(let at) = phase, !pointerHeld, pointerMoved(at) { revealChrome() }
        }
        #if os(iOS)
        // No pointer to move: a tap brings the bar back. Home bar and status bar stay out of the game.
        .contentShape(Rectangle())
        .onTapGesture { if session.phase == .streaming { revealChrome() } }
        .statusBarHidden(session.phase == .streaming)
        .persistentSystemOverlays(session.phase == .streaming ? .hidden : .automatic)
        // Read on the safe-area box, not on a view that ignores it, or the insets come back zero.
        .background(HandheldProbe(reading: $handheldReading, active: horizontalSizeClass == .regular))
        #endif
        .background(WindowReader(window: $window))
        .onChange(of: window) { _, window in
            // The window's first didBecomeKey can come before it is known here.
            if window?.isKeyWindow == true { library.activeStream = controlsOwner }
            if session.phase == .streaming { enterFullScreen() }
        }
        // Bad Wi-Fi or a VPN in the way gets a small notice at the bottom, and a VPN is named
        // even on a great link. Any other advice waits in the bar's status for the person to
        // bring the bar up: the bar over the game costs the picture a frame.
        .onChange(of: session.netCheck) { _, check in
            guard let check, session.phase == .streaming else { return }
            if check.fix == .turnOffVpn || check.grade == .poor {
                let symbol = check.fix == .turnOffVpn ? "network.badge.shield.half.filled" : "wifi.exclamationmark"
                // Fewer pixels help with lost data and jitter, not with a slow answer.
                let suggestLight = [.wifiBusy, .droppingData, .uneven].contains(check.fix) && runningQuality != .light
                let text = check.advice + (suggestLight ? " Or set Picture to \(StreamQuality.light.title)." : "")
                let notice = Toast(symbol: symbol, text: text)
                // The quick menu shows the advice too, but it may be closed before it's read:
                // the notice waits and comes up when the menu closes.
                if quickMenuOpen { heldNetNotice = notice } else { toast = notice }
            } else {
                heldNetNotice = nil   // a newer, better verdict replaces one still waiting
            }
        }
        // The flag can stay set for good on a slow device, so a notice held back by the quick menu
        // or a reconnect is given once the game is back in view.
        .onChange(of: session.stats.framegenBehind) { tellFramegenBehind() }
        .onChange(of: quickMenuOpen) { _, open in
            guard !open else { return }
            // One notice at a time: the held network one first; Smoother motion's stays untold
            // and comes at the next chance.
            if let notice = heldNetNotice, session.phase == .streaming {
                heldNetNotice = nil
                toast = notice
            } else {
                tellFramegenBehind()
            }
        }
        .onChange(of: session.phase) { _, phase in
            if phase == .streaming {
                // Back in the game, the bar stays down until the person asks for it (unless pinned).
                hideTask?.cancel()
                if !chromePinned { chromeVisible = false }
                enterFullScreen()
                tellFramegenBehind()
            } else if phase != .reconnecting {
                controllers.resetFeedback()
            }
        }
        // Start once the window is known, so the request matches the screen this window is on.
        .task(id: StartKey(attempt: attempt, hasWindow: window != nil)) {
            guard window != nil, let console = library.console(consoleID) else { return }
            session.onFeedback = { [controllers] in controllers.apply($0) }
            let options = options(for: console)
            hasMic = options.microphone && AVCaptureDevice.authorizationStatus(for: .audio) == .authorized
            askedHDR = options.hdr
            runningQuality = quality
            await session.run(console, options: options, library: library)
        }
        .onChange(of: console == nil) { _, gone in if gone { dismiss() } }
        #if os(macOS)
        // Hidden: another Space in front, minimized, or fully covered.
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.didChangeOcclusionStateNotification)) { note in
            if (note.object as? NSWindow) === window { updateVisibility() }
        }
        #endif
        .onChange(of: scenePhase) { _, phase in
            updateVisibility()
            #if os(iOS)
            if phase == .background { endInBackground() }
            if phase == .active { video.pip.returnToApp() }
            #endif
        }
        .onChange(of: session.phase) { _, phase in
            updateVisibility()
            // A fresh connection earns a fresh arrival; coming back from Reconnecting doesn't,
            // even when the link dropped mid-arrival.
            if phase == .waking || phase == .connecting { arrived = false }
            if phase == .reconnecting { arrived = true }
            if phase != .streaming { quickMenuOpen = false }
            // A fresh connect chimes; a Picture switch or a brief reconnect mid-game stays quiet.
            if phase == .streaming {
                if !arrived, switchingTo == nil { chime(.connect) }
                owesGoodbye = true
            }
            switch phase {
            case .ended, .failed:
                sayGoodbye()
                // The failure screen and its buttons need the full window; full screen only if
                // Couchjet is in front, or it would pull the person out of their other app.
                stopPiP(toFullScreen: AppActivity.isActive)
            default: break
            }
            if phase == .streaming, playingSince == nil { playingSince = .now }
            // The new session landed (or failed and says so): drop the switching screen.
            switch phase {
            case .streaming, .ended, .failed: if switchingTo != nil { withAnimation { switchingTo = nil } }
            default: break
            }
        }
        // The Stream menu (⌘., ⇧⌘., ⇧⌘M, ⌃⌘M) reaches this stream from any window.
        // During a switch the stream is restarting: the Stream menu must not offer Turn Off or Mute.
        .onChange(of: ControlsState(phase: switchingTo != nil ? .connecting : session.phase, turningOff: session.isTurningOff,
                                    micMuted: hasMic ? session.micMuted : nil, soundMuted: soundMuted,
                                    name: console?.name, pip: inPiP),
                  initial: true) { _, state in publishControls(state) }
        // Sound is set at start (StreamOptions); this re-applies it at the first picture and on
        // every change while streaming.
        .onChange(of: SoundState(streaming: session.phase == .streaming, muted: soundMuted, volume: soundVolume)) { _, state in
            guard state.streaming else { return }
            session.setGameSound(muted: state.muted, volume: state.volume, console: consoleID, library: library)
        }
        #if os(macOS)
        // Keys and the mouse play the game once it is up and full size; the quick menu, Picture
        // in Picture, a reconnect or the end gives the pointer back. Coming back from another
        // window or app takes a click on the game.
        .modifier(PointerWatch(game: pointerGame, window: window, held: controllers.pointerCaptured,
                               update: updatePointer, heldNow: tellPointerRelease))
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.didBecomeKeyNotification)) { note in
            guard (note.object as? NSWindow) === window else { return }
            library.activeStream = controlsOwner
            // This game's window is now the one keys and the mouse would play.
            updatePointer()
        }
        // Switching back to Couchjet (⌘Tab, Unhide) returns to the game, even from another Space.
        // A Dock click on Couchjet is handled in AppDelegate.
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.willHideNotification)) { _ in
            leftFromOtherWindow = NSApp.keyWindow.map { $0 !== window } ?? false
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.willResignActiveNotification)) { _ in
            if !NSApp.isHidden { leftFromOtherWindow = NSApp.keyWindow.map { $0 !== window } ?? false }
        }
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.activeSpaceDidChangeNotification)) { _ in
            guard session.phase.isLive, let window else { return }
            streamLog.info("space changed: game onActiveSpace=\(window.isOnActiveSpace, privacy: .public) key=\(window.isKeyWindow, privacy: .public)")
            guard ProcessInfo.processInfo.systemUptime < holdSpaceUntil, NSApp.isActive,
                  !window.isOnActiveSpace, !LastClick.recentlyHit(otherThan: window) else { return }
            holdSpaceUntil = 0
            showWindow(retry: false)
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didResignActiveNotification)) { _ in
            autoStartPiP()
            refreshLog.watch(window)
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didUnhideNotification)) { _ in bringBack() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            returnFromPiP()
            bringBack()
            refreshLog.watch(window)
        }
        #else
        .onReceive(NotificationCenter.default.publisher(for: UIWindow.didBecomeKeyNotification)) { note in
            if (note.object as? UIWindow) === window { library.activeStream = controlsOwner }
        }
        .onChange(of: feedsPictureInPicture, initial: true) { _, on in video.pip.setEnabled(on) }
        #endif
        .onAppear {
            #if os(macOS)
            LastClick.install()
            // The pad plays in the background while any game is small, however it got small or
            // stopped being so (a full-screen exit that never finished gives up on its own).
            miniWindow.onChange = { [controllers, controlsOwner] on in
                controllers.updatePlaysInBackground(window: controlsOwner, inPictureInPicture: on)
            }
            #endif
            controllers.streamWindows += 1
            overInternet = library.takeInternetRequest(consoleID)
            #if os(iOS)
            // Closed from the small window while in another app: nobody sees the game, and a
            // session left running holds the console.
            video.pip.closedInBackground = { [session] in Self.endHoldingOn(session) }
            OrientationLock.landscape(true)
            #endif
        }
        .onDisappear {
            // Stop Playing, Turn Off or a closed window. Quitting Couchjet stays silent.
            sayGoodbye()
            library.streamControlsByWindow[controlsOwner] = nil
            if library.activeStream == controlsOwner { library.activeStream = nil }
            hideTask?.cancel()
            controllers.streamWindows -= 1
            controllers.resetFeedback()
            #if os(macOS)
            controllers.releasePointer(from: window)
            refreshLog.end()
            // MiniWindow puts the window back as it closes; the pad stays in the background only
            // for another game still in Picture in Picture.
            controllers.updatePlaysInBackground(window: controlsOwner, inPictureInPicture: false)
            #else
            video.pip.setEnabled(false)
            OrientationLock.landscape(false)
            #endif
        }
    }

    /// What the connecting screen says is happening. Over the internet there are two steps
    /// before connecting: PlayStation Network is asked, then a way to the console is found.
    private func connectingStep(_ console: Console) -> String {
        if session.phase == .waking { return "Waking up…" }
        switch session.reaching {
        case .askingPSN: return "Asking PlayStation Network…"
        case .findingPath: return "Finding a path to your \(console.model.rawValue)…"
        case nil: return "Connecting…"
        }
    }

    /// The pad reaches its buttons (`Controllers` hands it to the UI once the stream isn't live);
    /// Circle closes.
    private func failure(title: String, message: String, retryTitle: String) -> some View {
        // PlayStation Network wants a new sign-in: trying again can't work before that. The
        // sheet opens here, over the failure (the library's own is in another window on the Mac
        // and under this cover on iPad), and a sign-in that works tries again by itself.
        let primary = session.needsSignIn
            ? ScreenAction(title: "Sign In…", shortcut: .defaultAction) { signingIn = true }
            : ScreenAction(title: retryTitle, shortcut: .defaultAction) { attempt += 1 }
        // A game that ran says how it went: the delay, the drops and the likely cause.
        let game = session.summary.isWorthShowing ? session.summary : nil
        return MessageScreen(
            title: title, message: ([message, game?.line, game?.cause].compactMap { $0 }).joined(separator: "\n"), primary: primary,
            secondary: ScreenAction(title: "Close", shortcut: .cancelAction) { dismiss() },
            note: session.needsSignIn ? nil : VPN.notice(vpnOn: VPN.shared.isOn, situation: .connectFailed))
            .padFocusScope(.sheet) { dismiss() }
            .sheet(isPresented: $signingIn) {
                PSNSignInSheet {
                    Task {
                        await library.signedInSettled()
                        attempt += 1
                    }
                }
            }
    }

    private func publishControls(_ state: ControlsState) {
        library.streamControlsByWindow[controlsOwner] = StreamControls(
            console: consoleID,
            isLive: state.phase.isLive,
            isPlaying: state.phase == .streaming,
            show: { showWindow(retry: true) },
            canEnd: !state.turningOff,
            canTurnOff: state.phase == .streaming && !state.turningOff,
            consoleName: state.name ?? "Console",
            micMuted: state.phase == .streaming ? state.micMuted : nil,
            end: { dismiss() }, endAndRest: endAndRest, toggleMic: toggleMic,
            toggleSound: { soundMuted.toggle() }, soundMuted: state.soundMuted,
            canQuickMenu: state.phase == .streaming, toggleQuickMenu: toggleQuickMenu,
            toggleBar: toggleBar,
            canPictureInPicture: canPiP && state.phase == .streaming, inPictureInPicture: state.pip,
            togglePictureInPicture: togglePiP, isWindow: { $0 === window })
    }

    /// A full-screen stream lives in its own Space; after a switch away, AppKit brings back only
    /// windows on the current Space. While the game is live, put it back in front and make it
    /// key, unless Couchjet was left from another of its windows or the person clicked one to come
    /// back. With several streams, only the one last in front returns.
    #if os(macOS)
    private func bringBack() {
        guard !leftFromOtherWindow else { return }
        // Give an activating click on another Couchjet window time to arrive. Dock clicks and
        // ⌘Tab never reach Couchjet as clicks, so they bring the game back. Checked after the
        // wait: the activation may have opened or keyed another stream.
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) {
            guard session.phase.isLive,
                  library.activeStream == nil || library.activeStream == controlsOwner,
                  let window, window.styleMask.contains(.fullScreen), !window.isKeyWindow,
                  !LastClick.recentlyHit(otherThan: window) else { return }
            streamLog.info("activate: returning to the game")
            showWindow(retry: true)
        }
    }

    /// Switching to another app while the game is in front puts it in Picture in Picture, when
    /// the setting is on. Hiding Couchjet (⌘H) or leaving from another of its windows doesn't.
    private func autoStartPiP() {
        guard autoPiP, !miniWindow.isOn, canPiP, !leftFromOtherWindow, !NSApp.isHidden,
              let window, !window.isMiniaturized else { return }
        streamLog.info("resign: game to picture in picture")
        startPiP(window, automatic: true)
    }

    /// Back in Couchjet from the Dock or ⌘Tab: a game that went small on its own comes back to
    /// full size. A click on the small window (or another Couchjet window) leaves it small.
    private func returnFromPiP() {
        guard miniWindow.isAutomatic else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) {
            guard miniWindow.isAutomatic, !LastClick.recentlyHit() else { return }
            stopPiP()
            window?.makeKeyAndOrderFront(nil)
        }
    }

    private func startPiP(_ window: NSWindow, automatic: Bool = false) {
        detailsOpen = false
        quickMenuOpen = false
        miniWindow.enter(window, automatic: automatic)
    }
    #endif

    /// The Mac's small window (`MiniWindow`) can open once the game is up and not mid-switch.
    /// iPad's Picture in Picture (`PictureInPicture`) opens by itself on leaving the app.
    private var canPiP: Bool {
        #if os(macOS)
        session.phase == .streaming && !arrivalPending && switchingTo == nil
        #else
        false
        #endif
    }

    /// For the bar's Picture in Picture button.
    private var pipAction: (() -> Void)? {
        guard canPiP else { return nil }
        return { togglePiP() }
    }

    /// The Game menu's Picture in Picture, the bar's button, and a double-click on the small window.
    private func togglePiP() {
        #if os(macOS)
        guard let window else { return }
        if miniWindow.isOn {
            stopPiP()
        } else if canPiP {
            startPiP(window)
        }
        #endif
    }

    /// Into the Dock, still playing: the picture stops drawing while hidden (`isMiniaturized`
    /// counts as not visible) and the sound plays on. The Dock icon brings it back.
    private func minimizePiP() {
        #if os(macOS)
        window?.miniaturize(nil)
        #endif
    }

    private func stopPiP(toFullScreen: Bool = true) {
        #if os(macOS)
        guard miniWindow.isOn, let window else { return }
        miniWindow.leave(window, toFullScreen: toFullScreen)
        #endif
    }



    /// Front and key, from any Space. The Dock or Mission Control may still be switching Spaces
    /// when this runs, so it checks once more after the switch would have finished.
    private func showWindow(retry: Bool) {
        #if os(macOS)
        guard let window else {
            streamLog.info("show: no window")
            return
        }
        if window.isMiniaturized { window.deminiaturize(nil) }
        NSApp.activate()
        window.makeKeyAndOrderFront(nil)
        streamLog.info("show: key=\(window.isKeyWindow, privacy: .public) onActiveSpace=\(window.isOnActiveSpace, privacy: .public)")
        guard retry else { return }
        holdSpaceUntil = ProcessInfo.processInfo.systemUptime + 0.6
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.4) {
            streamLog.info("show+0.4: key=\(window.isKeyWindow, privacy: .public) onActiveSpace=\(window.isOnActiveSpace, privacy: .public) active=\(NSApp.isActive, privacy: .public)")
            // The person may have moved on in the meantime: another app, another Couchjet window,
            // or the game ended. A zero hold means the Space observer already showed it.
            guard holdSpaceUntil != 0, NSApp.isActive, session.phase.isLive, self.window === window,
                  !LastClick.recentlyHit(otherThan: window),
                  !window.isKeyWindow || !window.isOnActiveSpace else { return }
            showWindow(retry: false)
        }
        #endif
        // iPadOS: the game is a full-screen cover over the library, already in front.
    }

    /// The quick menu's "Smoother motion" switch, offered where Settings offers it: a chip with the
    /// interpolator and a display fast enough to show generated frames (`GeneratedFramesReach`).
    private var smoothMotionOffer: Bool? {
        GeneratedFramesReach.now.available ? generatedFrames : nil
    }

    /// Opens or closes the quick menu; only once the game is up and not mid-switch.
    private func toggleQuickMenu() {
        // A notice already up would slide across the screen as its edge changes.
        toast = nil
        if quickMenuOpen {
            quickMenuOpen = false
            revealChrome()
            return
        }
        // Not in Picture in Picture: the pad's PS button would open it in a small window,
        // possibly behind another app.
        guard session.phase == .streaming, !arrivalPending, switchingTo == nil, !inPiP else { return }
        detailsOpen = false
        hideTask?.cancel()
        quickMenuOpen = true
    }

    /// The connecting screen has opened onto the game: hand over. The bar waits for the person.
    private func finishArrival() {
        guard !arrived else { return }
        withAnimation(.smooth(duration: 0.35)) { arrived = true }
    }

    private func chime(_ moment: Chime.Moment) {
        if chimes, !soundMuted { Chime.play(moment, volume: soundVolume) }
    }

    private func sayGoodbye() {
        guard owesGoodbye else { return }
        owesGoodbye = false
        chime(.disconnect)
    }

    private func toggleMic() {
        guard hasMic else { return }
        session.setMicMuted(!session.micMuted, console: consoleID, library: library)
    }

    #if os(iOS)
    /// iPadOS suspends Couchjet soon after it leaves the screen, and a suspended session holds the
    /// console: it refuses every other device until it gives up on us, minutes later. So the
    /// session ends here, with a few seconds of background time to say goodbye; coming back
    /// shows Disconnected with Reconnect.
    ///
    /// Unless Picture in Picture took the game into the small window: it opens as the app leaves,
    /// so this waits a moment for it. Closing the small window ends the session then
    /// (`PictureInPicture.closedInBackground`).
    private func endInBackground() {
        guard session.phase.isLive else { return }
        guard feedsPictureInPicture else { return Self.endHoldingOn(session) }
        Self.holdBackground("Wait for Picture in Picture", seconds: 1) { [session, pip = video.pip] in
            if !pip.isActive, UIApplication.shared.applicationState == .background { Self.endHoldingOn(session) }
        }
    }

    /// Ends `session` from the background, with a few seconds of background time to say goodbye
    /// to the console.
    private static func endHoldingOn(_ session: StreamSession) {
        guard session.phase.isLive else { return }
        streamLog.info("background: ending the session to free the console")
        session.end()
        holdBackground("End stream", seconds: 3) {}
    }

    /// Keeps Couchjet running in the background for `seconds`, then runs `then`.
    private static func holdBackground(_ name: String, seconds: Double, then: @escaping () -> Void) {
        let app = UIApplication.shared
        var task = UIBackgroundTaskIdentifier.invalid
        task = app.beginBackgroundTask(withName: name) { app.endBackgroundTask(task) }
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds) {
            then()
            app.endBackgroundTask(task)
        }
    }
    #endif

    private func updateVisibility() {
        #if os(macOS)
        guard let window else { return }
        refreshLog.watch(window)
        let visible = window.occlusionState.contains(.visible) && !window.isMiniaturized && scenePhase != .background
        showAfterSettle?.cancel()
        showAfterSettle = nil
        // Back from hidden (a Space switch, full screen, the Dock): the window reports visible
        // while its animation still runs. Hiding is told at once; showing once the move settles.
        guard visible, !videoShown else {
            videoShown = visible
            session.setVideoVisible(visible, console: consoleID, library: library)
            return
        }
        showAfterSettle = Task {
            try? await Task.sleep(for: .milliseconds(500))
            guard !Task.isCancelled else { return }
            showAfterSettle = nil
            videoShown = true
            session.setVideoVisible(true, console: consoleID, library: library)
        }
        return
        #else
        // The cover fills the iPad's window; only leaving the app hides it.
        guard window != nil else { return }
        let visible = scenePhase != .background
        #endif
        session.setVideoVisible(visible, console: consoleID, library: library)
    }

    /// Picture and HDR are fixed when a stream starts, so the engine restarts the stream inside
    /// the session; sound, mic and controllers carry on.
    private func switchPicture(to new: StreamQuality) {
        guard new != runningQuality, canRestart else { return }
        quality = new
        restart(switchingTo: new.title) { quality = runningQuality }
    }

    private func switchHDR(to on: Bool) {
        guard on != askedHDR, canRestart else { return }
        hdr = on
        restart(switchingTo: on ? "HDR" : "standard color") { hdr = askedHDR }
    }

    private var canRestart: Bool { session.phase == .streaming && switchingTo == nil }

    /// `undo` puts the setting back when the engine refuses the change.
    private func restart(switchingTo name: String, undo: @escaping () -> Void) {
        guard let console = library.console(consoleID) else { return }
        detailsOpen = false
        let options = options(for: console)
        withAnimation { switchingTo = name }
        Task {
            if await session.changePicture(options, console: consoleID, library: library) {
                askedHDR = options.hdr
                runningQuality = quality
            } else {
                undo()
                withAnimation { switchingTo = nil }
                toast = Toast(symbol: "exclamationmark.triangle", text: "Couldn’t change the picture.")
            }
        }
    }

    private func endAndRest() {
        guard let console = library.console(consoleID) else { return }
        Task {
            if await session.endAndRest(console, library: library) { dismiss() }
        }
    }

    /// Game Mode only engages in full screen, so the stream goes full screen once the picture
    /// first arrives. Only once: someone who leaves full screen stays out after a reconnect.
    /// iPadOS: a no-op, the cover is already full screen.
    private func enterFullScreen() {
        #if os(macOS)
        guard !wentFullScreen, let window else { return }
        wentFullScreen = true
        if !window.styleMask.contains(.fullScreen) { window.toggleFullScreen(nil) }
        #endif
    }

    /// Ask for what the picture will actually fill, capped by the console and the Picture setting.
    private func options(for console: Console) -> StreamOptions {
        // 1080p is the most a console streams. A PS5 Pro refuses 1440p (live run 2026-11-26:
        // "AvCap failed to initialize video"), and asking for it costs a failed attempt first.
        let maxRows = 1080
        // Smallest size that covers the picture: downscaling looks better than upscaling.
        let fit = [540, 720, 1080].first { $0 >= targetPixelHeight } ?? maxRows
        return StreamOptions(
            resolution: quality.resolution(max: maxRows) ?? fit, fps: frameRate,
            hdr: hdr && console.model == .ps5 && screenShowsHDR, microphone: microphone,
            highQuality: quality.highQuality,
            bitrateKbps: StreamBitrate.kbps(manual: bitrateManual, mbps: bitrateMbps),
            videoLayer: video.address,
            soundMuted: soundMuted, soundVolume: Float(soundVolume), overInternet: overInternet)
    }

    /// The engine says the console streams HDR.
    private var streamIsHDR: Bool { session.format?.hdr == true }

    /// An HDR stream on a screen with no headroom gets tone-mapped down and looks worse than SDR,
    /// so HDR is only asked for when the stream's screen can show it.
    private var screenShowsHDR: Bool {
        ((window?.display ?? .beforeWindow)?.hdrHeadroom ?? 1) > 1
    }

    /// Pixel rows the 16:9 picture will cover. The stream goes full screen on first frame unless
    /// the person already left full screen, so the screen counts until then, the window after.
    private var targetPixelHeight: Int {
        #if os(iOS)
        // iPadOS: the cover fills the window, which is the whole screen unless Stage Manager or Split View shrink it.
        let scale = window?.windowScene?.screen.scale ?? 2
        let points = window.map { min($0.bounds.height, $0.bounds.width * 9 / 16) } ?? 1080
        return Int(points * scale)
        #else
        let screen = window?.screen ?? NSScreen.main
        let scale = screen?.backingScaleFactor ?? 1
        let fills = !wentFullScreen || window?.styleMask.contains(.fullScreen) == true
        // In Picture in Picture the full-size picture counts, not the corner's.
        let area = window.flatMap(miniWindow.fullSizeArea(of:))
            ?? (fills ? screen?.frame.size : window?.contentLayoutRect.size)
        let points = area.map { min($0.height, $0.width * 9 / 16) } ?? 1080
        return Int(points * scale)
        #endif
    }

    /// Smoother motion was asked for and this device can't make the frames in time: says why the
    /// game looks less smooth than promised, once per window.
    private func tellFramegenBehind() {
        guard session.stats.framegenBehind, !toldFramegenBehind, session.phase == .streaming, !quickMenuOpen else { return }
        toldFramegenBehind = true
        toast = Toast(symbol: "gauge.with.dots.needle.33percent",
                      text: "Smoother motion paused. It’ll retry on its own.")
    }

    /// Chrome shows on any pointer movement and fades after 2.5 s of stillness, unless pinned.
    #if os(iOS)
    /// Over the picture while zooming is allowed: a pinch zooms about the fingers from 1x to 2x,
    /// a drag moves a zoomed picture about, a double tap goes back to the whole fit. A single tap
    /// still brings up the bar; while zoomed it waits a moment to rule out a double tap.
    private var zoomSurface: some View {
        Color.clear
            .contentShape(.rect)
            .gesture(TapGesture(count: 2).onEnded { zoom = .none }, including: zoom.isZoomed ? .all : .none)
            .onTapGesture { if session.phase == .streaming { revealChrome() } }
            .simultaneousGesture(MagnifyGesture()
                .onChanged { value in
                    let start = pinchStart ?? zoom
                    pinchStart = start
                    panStart = nil
                    zoom = PictureGeometry.zoom(start, to: start.scale * value.magnification,
                                                about: value.startLocation, in: videoSize, fit: pictureFit)
                }
                .onEnded { _ in pinchStart = nil })
            .simultaneousGesture(DragGesture(minimumDistance: 10)
                .onChanged { value in
                    guard pinchStart == nil else { return }
                    let start = panStart ?? (zoom, value.translation)
                    panStart = start
                    var moved = start.zoom
                    moved.offset.width += value.translation.width - start.travel.width
                    moved.offset.height += value.translation.height - start.travel.height
                    zoom = PictureGeometry.clamped(moved, in: videoSize, fit: pictureFit)
                }
                .onEnded { _ in panStart = nil },
                including: zoom.isZoomed ? .all : .none)
    }
    #endif

    private func revealChrome() {
        chromeVisible = true
        hideTask?.cancel()
        hideTask = Task {
            try? await Task.sleep(for: .seconds(2.5))
            // The bar goes even under the quick menu, which may close without the person
            // (Picture in Picture, a Picture change). The menu keeps the pointer, and closing it
            // from the menu brings the bar back.
            if !Task.isCancelled {
                if !chromePinned, !detailsOpen { chromeVisible = false }
                #if os(macOS)
                if !quickMenuOpen, session.phase == .streaming { NSCursor.setHiddenUntilMouseMoves(true) }
                #endif
            }
        }
    }

    /// Whether a hover report is the pointer moving. On the Mac the screen position counts, so a
    /// window growing or moving under a still pointer doesn't. A report more than 0.5 s after
    /// the last one only records: the pointer may have moved while the game wasn't watching
    /// (another app in front, Picture in Picture, the pointer held by the game).
    private func pointerMoved(_ inView: CGPoint) -> Bool {
        #if os(macOS)
        let at = NSEvent.mouseLocation
        #else
        let at = inView
        #endif
        let time = ProcessInfo.processInfo.systemUptime
        defer { lastPointer = (at, time) }
        guard let last = lastPointer, time - last.time <= 0.5 else { return false }
        return last.at != at
    }

    private func toggleBar() {
        guard session.phase == .streaming, !arrivalPending, switchingTo == nil, !quickMenuOpen else { return }
        hideTask?.cancel()
        chromePinned = !chromeVisible
        chromeVisible = chromePinned
        if !chromeVisible { detailsOpen = false }
        #if os(macOS)
        NSCursor.setHiddenUntilMouseMoves(true)
        #endif
    }
}

/// Stand-in for the engine-owned `CAMetalLayer`. The real engine draws decoded frames here.
private struct ConnectingView: View {
    let console: Console
    /// One line for what is happening now ("Connecting…").
    let step: String
    /// The console is still being woken: nothing is on its way to it yet.
    var waking = false
    /// The first picture is in: play the arrival, then call `arrived`.
    var arriving = false
    var arrived: () -> Void = {}
    let cancel: () -> Void

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    /// Beat one: the waiting controls fall away, the name swells, light crosses the screen.
    @State private var lift = false
    /// Beat two: the screen opens from the center onto the game.
    @State private var open = false

    private static let light = Color.playStationBlue.mix(with: .white, by: 0.35)

    private var mode: Vortex.Mode {
        if lift { .surging } else if waking { .waking } else { .reaching }
    }

    var body: some View {
        // Only the dark is masked; the controls have already left when the hole opens,
        // and glass stays out of the mask's compositing.
        GeometryReader { geo in
            let reach = hypot(geo.size.width, geo.size.height) * 1.3
            let middle = CGPoint(x: geo.size.width / 2, y: geo.size.height / 2)
            ZStack {
                // The app's ink.
                Color.ink
                // The arrival's light: one band entering off one edge and leaving off the other.
                LinearGradient(colors: [.clear, Self.light.opacity(0.5), .clear], startPoint: .leading, endPoint: .trailing)
                    .frame(width: geo.size.width * 0.3, height: geo.size.height * 2)
                    .rotationEffect(.degrees(16))
                    .offset(x: lift ? geo.size.width : -geo.size.width)
                    .blendMode(.plusLighter)
                    .animation(.easeInOut(duration: 1.0), value: lift)
                    .opacity(lift ? 1 : 0)
            }
            .frame(width: geo.size.width, height: geo.size.height)
            .clipped()
            // A widening hole with a soft edge: the game shows through from the middle out.
            .mask {
                ZStack {
                    Rectangle()
                    // The soft edge is drawn once and only scaled, so no blur is redone each frame over the video.
                    Circle()
                        .fill(RadialGradient(stops: [.init(color: .black, location: 0), .init(color: .black, location: 0.8),
                                                    .init(color: .clear, location: 1)],
                                             center: .center, startRadius: 0, endRadius: reach / 2))
                        .frame(width: reach, height: reach)
                        .scaleEffect(open ? 1 : 0.001)
                        .blendMode(.destinationOut)
                }
                .compositingGroup()
            }
            // The way through to the console, above the mask and not in it. It draws in a
            // breath as the light crosses, then its rim rides out on the edge of the opening.
            let across = Vortex.width(in: geo.size)
            Vortex(mode: mode)
                .frame(width: across, height: across)
                .scaleEffect(open ? reach / across : lift ? 0.94 : 1)
                .opacity(open ? 0 : 1)
                .position(middle)
                .allowsHitTesting(false)

            // Inside the ring and no wider than its clear middle, so no name runs over the streams.
            VStack(spacing: Space.none) {
                Text(console.name)
                    .screenTitle()
                    .multilineTextAlignment(.center)
                    .lineLimit(2)
                    .minimumScaleFactor(0.6)
                    .truncationMode(.middle)
                    .scaleEffect(lift ? 1.12 : 1)
                    .blur(radius: open ? 12 : 0)
                    .opacity(open ? 0 : 1)
                Group {
                    Text(step)
                        .font(.title3)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                        .contentTransition(.opacity)
                        .animation(.smooth(duration: 0.3), value: step)
                        .accessibilityAddTraits(.updatesFrequently)
                        .padding(.top, Space.item)
                    Button("Cancel", action: cancel)
                        .buttonStyle(.glass)
                        .controlSize(.large)
                        .keyboardShortcut(.cancelAction)
                        .disabled(arriving)
                        .padding(.top, Space.block)
                }
                .opacity(lift ? 0 : 1)
                .offset(y: lift ? 10 : 0)
            }
            .frame(width: Vortex.room(in: geo.size))
            .position(middle)
        }
        .ignoresSafeArea()
        .allowsHitTesting(!arriving)
        .onChange(of: arriving, initial: true) { _, arriving in
            if arriving { Task { await arrive() } }
        }
    }

    /// About 1.1 s in all: the light crosses the glass, then the screen opens. The stream's
    /// controls wait for it, so it stays short. It hands over on a timer, not on an animation finishing, so the game is
    /// never left covered.
    private func arrive() async {
        guard !reduceMotion else { return arrived() }
        withAnimation(.easeOut(duration: 0.35)) { lift = true }
        try? await Task.sleep(for: .milliseconds(350))
        withAnimation(.smooth(duration: 0.7)) { open = true }
        try? await Task.sleep(for: .milliseconds(750))
        arrived()
    }
}

/// The connecting screen's one moving thing: a ring of light streams turning about the middle of
/// the window on plain dark, in the app's blues, with the console's name inside it. While the
/// console wakes the streams are few, dim and scattered, and gather slowly. Once Couchjet is
/// reaching it they draw into a bright, fast ring. Reduce Motion holds the ring still.
private struct Vortex: View {
    var mode: Mode

    enum Mode {
        /// The console is still being woken.
        case waking
        /// A connection is on its way to it.
        case reaching
        /// The picture is in: one last flare before the screen opens through the ring.
        case surging

        /// How lit the ring gets, and about how many seconds it takes to get there.
        var target: Double {
            switch self {
            case .waking: 0.4
            case .reaching: 1
            case .surging: 1.35
            }
        }
        var seconds: Double { self == .waking ? 3.5 : 0.7 }
    }

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.appearsActive) private var appearsActive
    @State private var flow = Flow()

    /// The ring's middle line, as a part of the square the vortex is drawn in.
    private static let ringRadius = 0.4
    /// The square takes this much of the window's short side, within these bounds.
    private static let fill = 0.8
    private static let narrowest: CGFloat = 340
    private static let widest: CGFloat = 600

    /// The side of the square the vortex is drawn in.
    static func width(in size: CGSize) -> CGFloat {
        min(max(min(size.width, size.height) * fill, narrowest), widest)
    }

    /// How wide the words inside the ring may be: the chord of its clear middle (which the most
    /// scattered streams leave about three quarters of the ring's radius wide) at the height the
    /// name's line sits above the center.
    static func room(in size: CGSize) -> CGFloat {
        let clear = width(in: size) * ringRadius * 0.76
        let rise: CGFloat = 64
        return 2 * (clear * clear - rise * rise).squareRoot()
    }

    var body: some View {
        let still = reduceMotion || !appearsActive
        // 60 frames a second is plenty for light this soft, on any display.
        TimelineView(.animation(minimumInterval: 1.0 / 60, paused: still)) { timeline in
            let (turn, energy) = flow.advance(to: timeline.date, mode: mode, still: still)
            Canvas { context, size in
                let strokes = Self.strokes(in: size, turn: turn, energy: energy)
                // Light adds up where streams cross, the way the app's glossy folds crest to white.
                context.blendMode = .plusLighter
                // Drawn twice: once out of focus for the glow each stream throws, once sharp.
                context.drawLayer { glow in
                    glow.addFilter(.blur(radius: size.width / 40))
                    for stroke in strokes { glow.stroke(stroke.path, with: stroke.shading, style: stroke.style) }
                }
                for stroke in strokes { context.stroke(stroke.path, with: stroke.shading, style: stroke.style) }
            }
        }
        .accessibilityHidden(true)
    }

    /// What never changes about one stream.
    private struct Stream {
        /// How far off the ring's middle line it runs (-1...1, most near 0), and how fast it laps.
        let stray, speed: Double
        /// Where on the ring it starts, how long it is at full light, and its own slow swell.
        let start, length, swellRate, swellStart: Double
        let color: Color
        let glow, weight: Double

        static let all = (0..<84).map { index in
            let (a, b, c, d) = (hash(index, 1), hash(index, 2), hash(index, 3), hash(index, 4))
            // Deep blue to ice, most of them blue.
            return Stream(stray: (2 * a - 1) * abs(2 * a - 1), speed: 1.0 + 1.3 * b,
                          start: c * 2 * .pi, length: 0.35 + 1.1 * c, swellRate: 0.6 + d, swellStart: b * 2 * .pi,
                          color: Color.playStationBlue.mix(with: Color(red: 0.84, green: 0.92, blue: 1), by: d * d),
                          glow: lerp(0.25, 1, b), weight: 0.8 + 2.4 * d * d)
        }

        /// A fixed number in 0...1 for each stream and trait, so the ring is the same every launch.
        private static func hash(_ stream: Int, _ trait: Int) -> Double {
            let x = sin(Double(stream) * 127.1 + Double(trait) * 311.7) * 43758.5453
            return x - x.rounded(.down)
        }
    }

    /// This frame's streams, ready to stroke.
    private static func strokes(in size: CGSize, turn: Double, energy: Double)
        -> [(path: Path, shading: GraphicsContext.Shading, style: StrokeStyle)] {
        let center = CGPoint(x: size.width / 2, y: size.height / 2)
        let ring = size.width * ringRadius
        let lit = min(energy, 1)
        // Most streams run near the ring's middle line and a few stray. Asleep, they scatter wider.
        let scatter = lerp(0.22, 0.10, lit)
        let reach = lerp(0.45, 1, lit)
        let brightness = lerp(0.12, 1, energy)
        let thickness = size.width / 360
        return Stream.all.map { stream in
            let stray = stream.stray * scatter
            let head = turn * stream.speed * (1 - 1.5 * stray) + stream.start
            let length = stream.length * reach
            // Each stream is drawn inward along its length, and rides a slow swell of its own.
            let middle = 1 + stray + 0.012 * sin(turn * stream.swellRate + stream.swellStart)
            var path = Path()
            for step in 0...10 {
                let back = Double(step) / 10
                let angle = head - back * length
                let radius = ring * (middle + 0.07 * back * back)
                let point = CGPoint(x: center.x + radius * cos(angle), y: center.y + radius * sin(angle))
                if step == 0 { path.move(to: point) } else { path.addLine(to: point) }
            }
            // The gradient turns with the stream: full at the head (and the cap just past it), clear at the tail.
            let color = stream.color.opacity(stream.glow * brightness)
            let fade = Gradient(stops: [.init(color: color, location: 0), .init(color: color, location: 0.02),
                                        .init(color: color.opacity(0), location: 0.03),
                                        .init(color: color.opacity(0), location: 1 - length / (2 * .pi)),
                                        .init(color: color, location: 1)])
            return (path, .conicGradient(fade, center: center, angle: .radians(head)),
                    StrokeStyle(lineWidth: thickness * stream.weight, lineCap: .round, lineJoin: .round))
        }
    }

    /// How far the ring has turned and how lit it is. Both are eased frame to frame, so a change
    /// of state bends the motion and never jumps it.
    private final class Flow {
        private var last: Date?
        private var turn = 0.0
        private var energy = 0.0

        func advance(to date: Date, mode: Mode, still: Bool) -> (turn: Double, energy: Double) {
            // A held ring can't ease into its state, so it shows it at once.
            if still {
                energy = mode.target
                last = nil
                return (turn, energy)
            }
            defer { self.last = date }
            guard let last else { return (turn, energy) }
            let step = min(max(date.timeIntervalSince(last), 0), 1.0 / 15)
            energy += (mode.target - energy) * min(step * 3 / mode.seconds, 1)
            turn += step * lerp(0.3, 1, energy)
            return (turn, energy)
        }
    }
}

/// `low` at 0, `high` at 1.
private func lerp(_ low: Double, _ high: Double, _ t: Double) -> Double { low + (high - low) * t }

extension View {
    /// Picture in Picture: two buttons in place of the bar, and a double-click for full size.
    /// A no-op on iPad, which has no Picture in Picture yet.
    @ViewBuilder
    fileprivate func pipControls(inPiP: Bool, showing: Bool, expand: @escaping () -> Void,
                                  minimize: @escaping () -> Void, end: @escaping () -> Void) -> some View {
        #if os(macOS)
        // The double-click is on the picture only, under the buttons.
        simultaneousGesture(TapGesture(count: 2).onEnded(expand), isEnabled: inPiP)
        .overlay {
            if showing {
                // On the picture's own edges: the hidden title bar still keeps a safe area at the top.
                PiPControls(expand: expand, minimize: minimize, end: end)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
                    .ignoresSafeArea()
                    .transition(.opacity)
            }
        }
        #else
        self
        #endif
    }
}

/// A round glass button showing only its symbol, as on the stream bar; `small` for the
/// Picture in Picture window.
private struct GlassIconButton: View {
    let title: String
    let symbol: String
    let help: String
    var small = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Label(title, systemImage: symbol)
                .labelStyle(.iconOnly)
                .font((small ? Font.callout : .body).weight(.semibold))
                .frame(width: small ? 14 : 18, height: small ? 14 : 18)
                .contentTransition(.symbolEffect(.replace))
        }
        .buttonStyle(.glass)
        .buttonBorderShape(.circle)
        .controlSize(small ? .regular : .large)
        .help(help)
    }
}

#if os(macOS)
/// Over the game in Picture in Picture, in place of the bar and the window's own buttons:
/// close in the top-left corner, minimize and back to full size in the top-right, as in the
/// system's own Picture in Picture window.
private struct PiPControls: View {
    let expand: () -> Void
    let minimize: () -> Void
    let end: () -> Void

    var body: some View {
        // One container renders all the glass shapes together.
        GlassEffectContainer {
            HStack {
                GlassIconButton(title: "Stop Playing", symbol: "xmark", help: "Stop playing (⌘.)", small: true, action: end)
                Spacer()
                GlassIconButton(title: "Minimize", symbol: "minus", help: "Minimize (⌘M)", small: true, action: minimize)
                GlassIconButton(title: "Back to Full Size", symbol: "pip.exit", help: "Back to full size (⌥⌘P)",
                                small: true, action: expand)
            }
        }
        .padding(Space.item)
        // Keeps the buttons readable over a bright game.
        .background(alignment: .top) {
            LinearGradient(colors: [.black.opacity(0.35), .clear], startPoint: .top, endPoint: .bottom)
                .frame(height: 56)
                .allowsHitTesting(false)
        }
    }
}
#endif

private struct Reconnecting: View {
    var body: some View {
        ZStack {
            Color.black.opacity(0.55)
            VStack(spacing: Space.related) {
                ProgressView().controlSize(.small)
                Text("Reconnecting…")
                    .font(.title3.weight(.medium))
            }
            .padding(Space.group)
            .glassEffect(.regular, in: .rect(cornerRadius: 28))
        }
        .ignoresSafeArea()
        .transition(.opacity)
    }
}

#if os(macOS)
/// The last mouse-down inside Couchjet. Tells "clicked the library to come back" apart from a Dock
/// click or ⌘Tab, which Couchjet never sees as clicks.
@MainActor
private enum LastClick {
    private static var monitor: Any?
    private static var window: ObjectIdentifier?
    private static var time: TimeInterval = 0

    static func install() {
        guard monitor == nil else { return }
        monitor = NSEvent.addLocalMonitorForEvents(matching: .leftMouseDown) { event in
            MainActor.assumeIsolated {
                window = event.window.map(ObjectIdentifier.init)
                time = event.timestamp
            }
            return event
        }
    }

    /// A click in the last half second, in any Couchjet window but `target` when given.
    static func recentlyHit(otherThan target: NSWindow? = nil) -> Bool {
        ProcessInfo.processInfo.systemUptime - time < 0.5 && (target.map { window != ObjectIdentifier($0) } ?? true)
    }
}
#endif

private struct PointerGame: Equatable {
    var playing: Bool
    var small: Bool
    var menuOpen: Bool
}

#if os(macOS)
/// Tells `Controllers` whenever the game or its window changes, and says when the pointer is
/// taken. Apart from the body, which is already near what the type checker takes.
private struct PointerWatch: ViewModifier {
    let game: PointerGame
    let window: NSWindow?
    let held: Bool
    let update: () -> Void
    let heldNow: () -> Void

    func body(content: Content) -> some View {
        content
            .onChange(of: game, initial: true) { update() }
            .onChange(of: window) { update() }
            .onChange(of: held) { _, held in if held { heldNow() } }
    }
}
#endif

private struct SoundState: Equatable {
    let streaming: Bool
    let muted: Bool
    let volume: Double
}

private struct ControlsState: Equatable {
    var phase: StreamSession.Phase
    var turningOff: Bool
    var micMuted: Bool?
    var soundMuted: Bool
    var name: String?
    var pip: Bool
}

private struct StartKey: Hashable {
    var attempt: Int
    var hasWindow: Bool
}

#if os(iOS)
/// The handheld reading, from a view that does not ignore the safe area.
private struct HandheldProbe: View {
    @Binding var reading: HandheldReading
    /// Only a regular width can take the panel: an ordinary iPhone needs no reading.
    let active: Bool

    var body: some View {
        if active {
            GeometryReader { geo in
                Color.clear.onChange(of: HandheldReading(geo), initial: true) { _, next in reading = next }
            }
        }
    }
}
#endif

/// Hands the hosting window to SwiftUI: here for full screen and screen size, in Settings to
/// close its own window.
struct WindowReader: PlatformViewWrapper {
    @Binding var window: PlatformWindow?

    final class Probe: PlatformView {
        var onWindow: ((PlatformWindow?) -> Void)?
        #if os(macOS)
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            onWindow?(window)
        }
        #else
        override func didMoveToWindow() {
            super.didMoveToWindow()
            onWindow?(window)
        }
        #endif
    }

    func make(_ context: Context) -> Probe {
        let view = Probe()
        // Deferred: AppKit can attach the view mid-update, when a state write would be dropped.
        view.onWindow = { [$window] w in
            DispatchQueue.main.async { if $window.wrappedValue !== w { $window.wrappedValue = w } }
        }
        return view
    }
}

private struct HUD: View {
    let stats: StreamStats
    /// The engine's verdict; until it lands the label grades the round trip alone.
    let netCheck: NetCheck?
    /// Home network or internet: the status icon says which, the details say it in words.
    let route: PlayRoute?
    let consoleName: String
    let turningOff: Bool
    let notice: String?
    @Binding var showDetails: Bool
    let picture: String
    let quality: StreamQuality
    let setQuality: @MainActor (StreamQuality) -> Void
    /// The controller driving the console, for its battery.
    let pad: Controllers.Pad?
    let playingSince: Date?
    /// nil when voice chat isn't part of this session.
    let micMuted: Bool?
    let toggleMic: () -> Void
    let soundMuted: Bool
    @Binding var volume: Double
    let toggleSound: () -> Void
    /// PS for a pad whose own PS button the system keeps (the Xbox button on iPad).
    let pressPS: () -> Void
    let openMenu: () -> Void
    /// nil where Picture in Picture isn't offered (iPad) or can't start yet.
    let pictureInPicture: (() -> Void)?
    let end: () -> Void
    let endAndRest: () -> Void

    private static let levels = [1.0, 0.75, 0.5, 0.25]

    private var soundIcon: String {
        if soundMuted || volume == 0 { return "speaker.slash.fill" }
        return volume < 0.34 ? "speaker.wave.1.fill" : volume < 0.67 ? "speaker.wave.2.fill" : "speaker.wave.3.fill"
    }

    private var statusText: String {
        if turningOff { return "Turning off…" }
        return notice ?? connectionStatus(netCheck, rttMs: stats.rttMs)
    }

    private var statusIcon: String {
        if turningOff { return "power" }
        if notice != nil { return "exclamationmark.circle" }
        return netCheck?.grade == .poor ? "exclamationmark.triangle" : route?.symbol ?? "wifi"
    }

    var body: some View {
        GlassEffectContainer(spacing: Space.item) {
            HStack(spacing: Space.item) {
                Button { showDetails.toggle() } label: {
                    HStack(spacing: Space.item) {
                        Label(statusText, systemImage: statusIcon)
                            .lineLimit(1)
                            .truncationMode(.tail)
                            .contentTransition(.opacity)
                            .accessibilityValue(route?.title ?? "")
                        // The verdict's advice already names the round trip; the live grade doesn't.
                        if stats.fps > 0, stats.rttMs.isFinite, !turningOff, notice == nil, statusText != netCheck?.advice {
                            Text("\(Int(stats.rttMs.rounded())) ms · \(stats.fps) fps")
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .fixedSize()
                                .monospacedDigit()
                                .contentTransition(.numericText())
                        }
                    }
                    .font(.body.weight(.semibold))
                    .padding(.horizontal, Space.inset)
                    #if os(iOS)
                    .frame(minHeight: 44)
                    #else
                    .frame(height: 40)
                    #endif
                    .contentShape(.capsule)
                }
                .buttonStyle(.plain)
                .glassEffect(.regular.interactive(), in: .capsule)
                .help("Connection details")
                .popover(isPresented: $showDetails, arrowEdge: .bottom) {
                    StreamDetails(stats: stats, netCheck: netCheck, route: route, picture: picture, quality: quality, setQuality: setQuality, pad: pad, playingSince: playingSince)
                }
                if let pad, let level = pad.battery {
                    Label {
                        Text(level, format: .percent.precision(.fractionLength(0)))
                            .monospacedDigit()
                            .lineLimit(1)
                            .fixedSize()
                    } icon: {
                        Image(systemName: BatteryGlyph.name(level: level, charging: pad.charging))
                            .foregroundStyle(BatteryGlyph.isLow(level: level, charging: pad.charging) ? AnyShapeStyle(.red) : AnyShapeStyle(.primary))
                    }
                    .font(.body.weight(.semibold))
                    .padding(.horizontal, Space.inset)
                    #if os(iOS)
                    .frame(minHeight: 44)
                    #else
                    .frame(height: 40)
                    #endif
                    .glassEffect(.regular, in: .capsule)
                    .help(pad.charging ? "\(pad.name) is charging" : "\(pad.name) battery")
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel("Controller battery")
                    .accessibilityValue(level.formatted(.percent.precision(.fractionLength(0))) + (pad.charging ? ", charging" : ""))
                }
                if let micMuted {
                    Button(action: toggleMic) {
                        Label(micMuted ? "Unmute" : "Mute", systemImage: micMuted ? "mic.slash.fill" : "mic.fill")
                            .labelStyle(.iconOnly)
                            .font(.body.weight(.semibold))
                            .frame(width: 18, height: 18)
                            .contentTransition(.symbolEffect(.replace))
                            .foregroundStyle(micMuted ? .secondary : .primary)
                    }
                    .buttonStyle(.glass)
                    .buttonBorderShape(.circle)
                    .controlSize(.large)
                    .help(micMuted ? "Your party can’t hear you. Click to talk (⇧⌘M)." : "Your party can hear you. Click to mute (⇧⌘M).")
                    .accessibilityLabel(micMuted ? "Unmute microphone" : "Mute microphone")
                }
                Menu {
                    Button(soundMuted ? "Unmute Game Sound" : "Mute Game Sound", action: toggleSound)
                    // Nearest step, so a level set in Settings still shows a checkmark.
                    Picker("Volume", selection: Binding(
                        get: { Self.levels.min { abs($0 - volume) < abs($1 - volume) } ?? 1 },
                        set: { volume = $0 })) {
                        ForEach(Self.levels, id: \.self) { level in
                            Text(level.formatted(.percent)).tag(level)
                        }
                    }
                    .pickerStyle(.inline)
                } label: {
                    Label(soundMuted ? "Unmute game sound" : "Mute game sound", systemImage: soundIcon)
                        .labelStyle(.iconOnly)
                        .font(.body.weight(.semibold))
                        .frame(width: 18, height: 18)
                        .contentTransition(.symbolEffect(.replace))
                        .foregroundStyle(soundMuted ? .secondary : .primary)
                } primaryAction: {
                    toggleSound()
                }
                .menuIndicator(.hidden)
                .buttonStyle(.glass)
                .buttonBorderShape(.circle)
                .controlSize(.large)
                .help(soundMuted ? "Game sound is off. Click to turn it on (⌃⌘M). Click and hold for volume."
                                 : "Click to mute game sound (⌃⌘M). Click and hold for volume.")
                GlassIconButton(title: "PS Button", symbol: "playstation.logo",
                                help: "Press the PS button on the console", action: pressPS)
                GlassIconButton(title: "Quick Menu", symbol: "square.grid.2x2.fill",
                                help: "Quick menu (⌘K)", action: openMenu)
                if let pictureInPicture {
                    GlassIconButton(title: "Picture in Picture", symbol: "pip.enter",
                                    help: "Keep playing in a small window over your other apps (⌥⌘P)",
                                    action: pictureInPicture)
                }
                Menu {
                    Button("Stop Playing", action: end)
                    Button("Stop and Turn Off \(consoleName)", action: endAndRest)
                } label: {
                    Label("End", systemImage: "xmark")
                        .labelStyle(.iconOnly)
                        .font(.body.weight(.semibold))
                        .frame(width: 18, height: 18)
                } primaryAction: {
                    end()
                }
                .menuIndicator(.hidden)
                .disabled(turningOff)
                .buttonStyle(.glass)
                .buttonBorderShape(.circle)
                .controlSize(.large)
                .help("Stop playing. Click and hold for more.")
            }
        }
    }
}

enum BatteryGlyph {
    /// Needs charging or new batteries. Judged on the whole percent shown, so "20%" is never low.
    static func isLow(level: Float, charging: Bool) -> Bool {
        !charging && (level * 100).rounded() < 20
    }

    static func name(level: Float, charging: Bool) -> String {
        if charging { return "battery.100percent.bolt" }
        return switch level {
        case ..<0.13: "battery.0percent"
        case ..<0.38: "battery.25percent"
        case ..<0.63: "battery.50percent"
        case ..<0.88: "battery.75percent"
        default: "battery.100percent"
        }
    }
}

/// The verdict's advice; a great verdict gives way to the live grade once the round trip slips.
private func connectionStatus(_ check: NetCheck?, rttMs: Double) -> String {
    let live = LinkInfo.Quality(rttMs: rttMs)
    if let check, check.grade != .great || check.fix == .turnOffVpn || live == .excellent { return check.advice }
    return live.label
}

/// Everything about the stream in one glance, opened from the status in the bar.
/// Plain labels on the left, values on the right, like a Mac's Get Info panel.
private struct StreamDetails: View {
    let stats: StreamStats
    let netCheck: NetCheck?
    let route: PlayRoute?
    let picture: String
    let quality: StreamQuality
    let setQuality: @MainActor (StreamQuality) -> Void
    let pad: Controllers.Pad?
    let playingSince: Date?
    #if os(iOS)
    /// The form's measured height; an iOS Form has no height of its own.
    @State private var height: CGFloat = 420
    #endif

    var body: some View {
        // Until the first report lands every figure is zero; show a dash, not a fake reading.
        let measured = stats.fps > 0 && stats.rttMs.isFinite
        Form {
            Section {
                Picker("Picture", selection: Binding(get: { quality }, set: setQuality)) {
                    ForEach(StreamQuality.allCases, id: \.self) { Text($0.title).tag($0) }
                }
                LabeledContent("Resolution", value: picture)
            } footer: {
                Text("Changing the picture pauses it for a few seconds. Your game keeps running.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            Section {
                if let route {
                    LabeledContent("Connection") { Label(route.title, systemImage: route.symbol) }
                }
                LabeledContent("Delay") {
                    if measured {
                        let delay = Text("\(stats.rttMs.formatted(.number.precision(.fractionLength(0)))) ms").monospacedDigit()
                        let grade = Text(LinkInfo.Quality(rttMs: stats.rttMs).label).foregroundStyle(.tertiary)
                        Text("\(delay)  \(grade)")
                    } else {
                        Text("–")
                    }
                }
                LabeledContent("Frame rate", value: !measured ? "–"
                    : stats.fpsGenerated > 0 ? "\(stats.fps) fps · \(stats.fpsGenerated) made smoother"
                    : "\(stats.fps) fps")
                LabeledContent("Data", value: measured ? "\(stats.mbps.formatted(.number.precision(.fractionLength(1)))) Mbps" : "–")
            } footer: {
                if let netCheck {
                    Text(netCheck.advice).font(.footnote).foregroundStyle(.secondary)
                }
            }
            if pad != nil || playingSince != nil {
                Section {
                    if let pad {
                        LabeledContent("Controller", value: pad.displayName)
                        if let level = pad.battery {
                            LabeledContent("Battery") {
                                let percent = Text(level, format: .percent.precision(.fractionLength(0))).monospacedDigit()
                                let charging = Text(pad.charging ? "  Charging" : "").foregroundStyle(.tertiary)
                                Text("\(percent)\(charging)")
                            }
                        }
                    }
                    if let playingSince {
                        LabeledContent("Playing for") {
                            Text(playingSince, style: .timer).monospacedDigit()
                        }
                    }
                }
            }
        }
        .formStyle(.grouped)
        .scrollContentBackground(.hidden)
        #if os(iOS)
        // fixedSize collapses an iOS Form to zero height, so the popover never showed on iPad:
        // size it to what the form measures instead.
        .onScrollGeometryChange(for: CGFloat.self, of: { $0.contentSize.height }) { _, h in
            if h > 0 { height = h }
        }
        .scrollBounceBehavior(.basedOnSize)
        .frame(width: 360, height: height)
        .presentationCompactAdaptation(.popover)
        #else
        .scrollDisabled(true)
        .frame(width: 320)
        .fixedSize(horizontal: false, vertical: true)
        #endif
    }
}

extension StreamQuality {
    /// Same words as Settings.
    var title: String {
        switch self {
        case .auto: "Automatic"
        case .sharp: "Sharpest"
        case .balanced: "Balanced"
        case .light: "Smoothest on slow Wi-Fi"
        }
    }
}

/// Over the last frame while the stream restarts with a new Picture or HDR setting.
private struct SwitchingPicture: View {
    let to: String
    @State private var shown = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ZStack {
            // Frosts the frozen frame; the dim keeps the words readable on bright scenes.
            Rectangle().fill(.ultraThinMaterial).opacity(0.6).ignoresSafeArea()
            Rectangle().fill(.black.opacity(0.3)).ignoresSafeArea()
            VStack(spacing: Space.item) {
                ProgressView().controlSize(.large)
                Text("Switching to \(to)…")
                    .font(.title3.weight(.semibold))
                    .padding(.top, Space.item)
                Text("Back in a few seconds. Your game keeps running.")
                    .foregroundStyle(.secondary)
            }
            .opacity(shown ? 1 : 0)
            .scaleEffect(shown || reduceMotion ? 1 : 0.96)
            .offset(y: shown || reduceMotion ? 0 : 8)
        }
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isModal)
        .onAppear {
            withAnimation(.smooth(duration: 0.35).delay(0.1)) { shown = true }
            AccessibilityNotification.Announcement("Switching to \(to). Back in a few seconds.").post()
        }
    }
}

#if os(macOS)
/// Logs what the game window is shown at, on change only, to read against the 1 Hz video
/// line: the rate the window's display link really ticks at (counted over a second), the
/// screen's top rate and refresh range, and whether the window is visible and key and
/// Couchjet active. The link doesn't tick while the window is hidden or on no display
/// (NSWindow.h), so a change in visibility or focus is logged when it's told.
@MainActor
final class RefreshLog: NSObject {
    private var link: CADisplayLink?
    private weak var window: NSWindow?
    private var ticks = 0
    private var since: CFTimeInterval = 0
    private var linkHz = 0 // the stable 10 Hz bucket, what the line logs
    private var candidateHz = 0 // a different bucket seen on the last measurement(s)
    private var candidateRuns = 0
    private var logged = ""
    private var ended = false

    /// Follows `window` (a new one gets a new link) and logs if anything changed.
    func watch(_ window: NSWindow?) {
        guard !ended else { return } // a visibility update during teardown must not start a link nobody stops
        if window !== self.window {
            stop()
            self.window = window
            if let window {
                let link = window.displayLink(target: self, selector: #selector(tick(_:)))
                link.add(to: .main, forMode: .common)
                self.link = link
            }
        }
        report()
    }

    /// The view is gone: stop for good.
    func end() {
        ended = true
        stop()
    }

    private func stop() {
        link?.invalidate()
        link = nil
        window = nil
        (ticks, since, linkHz, candidateHz, candidateRuns) = (0, 0, 0, 0, 0)
    }

    @objc private func tick(_ link: CADisplayLink) {
        guard since > 0, link.timestamp - since < 2 else {
            (ticks, since) = (0, link.timestamp) // first tick, or back from a pause
            return
        }
        ticks += 1
        let elapsed = link.timestamp - since
        guard elapsed >= 1 else { return }
        // The measured rate jitters (45-65 Hz on a 60 Hz screen), so the stable value is the
        // nearest 10 Hz, replaced only once a different bucket repeats on 2 measurements in a row.
        let bucket = Int((Double(ticks) / elapsed / 10).rounded()) * 10
        (ticks, since) = (0, link.timestamp)
        if bucket == linkHz {
            candidateRuns = 0
        } else {
            candidateRuns = bucket == candidateHz ? candidateRuns + 1 : 1
            candidateHz = bucket
            guard candidateRuns >= 2 else { return }
            (linkHz, candidateRuns) = (bucket, 0)
        }
        report()
    }

    private func report() {
        guard let window else { return }
        let screen = window.screen
        let visible = window.occlusionState.contains(.visible)
        // A hidden window's link pauses, so its last rate would be stale.
        let line = "refresh: link=\(visible ? linkHz : 0)Hz screenMax=\(screen?.maximumFramesPerSecond ?? 0)Hz "
            + "interval=\(ms(screen?.minimumRefreshInterval))-\(ms(screen?.maximumRefreshInterval))ms "
            + "visible=\(visible) key=\(window.isKeyWindow) "
            + "active=\(NSApp.isActive)"
        guard line != logged else { return }
        logged = line
        streamLog.info("\(line, privacy: .public)")
    }

    private func ms(_ seconds: TimeInterval?) -> String {
        String(format: "%.1f", (seconds ?? 0) * 1000)
    }
}
#endif
