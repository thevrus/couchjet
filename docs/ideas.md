# Ideas

## Done
| Idea | Our crate |
|---|---|
| SRCH/WAKEUP discovery on UDP 9302 (PS5) / 987 (PS4), local ports 9303–9319 | `rp-proto::discovery` ✅ |
| Unicast discovery sweep across subnets, for networks where broadcast doesn't reach the console (VLANs, mesh Wi-Fi, VPN) | `rp-proto::discovery::discover_sweep` ✅ |
| Accept PSN servers that send only their leaf certificate. We use the OS verifier, which fetches missing intermediates | `rp-psn` (ureq `platform-verifier`) ✅ |

## Protocol behaviour the console expects
| Idea | Our crate |
|---|---|
| Registration (PIN → regist key + RP key) | `rp-proto::regist` |
| Session handshake over HTTP, ECDH key exchange, GCM stream crypto | `rp-proto::session` |
| Takion transport (reliable + unreliable channels over UDP) | `rp-proto::takion` |
| Per-frame Reed-Solomon FEC recovery | `rp-media::frame` |
| Report corrupt frame ranges; optional IDR request when FEC fails | `rp-media::frame` |
| Congestion report every 200 ms (received/lost), clamped to a max loss | `rp-core::congestion` |
| Feedback/controller state stream, gyro/motion, touchpad | `rp-input` |
| DualSense haptics + adaptive triggers passthrough | `rp-input` |
| PSN remote play via UDP holepunching (off-LAN) | later, `rp-proto::remote` |
| Wake console on resume, inhibit sleep while streaming | app shell |

## Next
| Idea | Notes |
|---|---|
| Internet play away from home: a test on a real device | STUN, PSN hole punching (`rp-psn::remote`) and the NAT check (`rp-psn::nat_check`, "Check network for internet play" in Settings) are built. Not yet tried on a device away from home or on mobile data |
| Companion pairing: the device shows a 4-digit code, and PSN sign-in finishes on a phone or computer | Fits Apple TV, where typing a PSN login is painful. Could pair over Bonjour from an iPhone |
| Input latency tuning | Check the send cadence in `rp-core` before changing it |
| Haptics, gyro source selection, remappable buttons | DualSense features on other controllers |
| Turn the console off when the stream ends | Small setting |

## Product and adoption

Sorted by value for effort, best first. Effort is an estimate, not yet checked against the code.

Other Remote Play clients were checked on 2026-12-01 against their store listings, official
pages and release notes: two paid third-party clients, the main open-source client, Sony's own
app and the PlayStation Portal. User forums were not readable, so user sentiment is thin.

- **The newer paid client** (iPhone, iPad, Mac, Apple TV, Vision Pro; reportedly on Windows
  since October 2026): frame generation, 120 fps, 4-player couch co-op, PS Plus cloud
  streaming, launching a game directly, party chat, friends and invites. $4.99 to $24.99 per
  platform, $39.99 for all. What its frame generation and 120 fps actually do is unconfirmed.
- **The older paid client**: about $6.99 once, on every platform including Windows and Linux.
  Its Android price is unconfirmed.
- **The open-source client**: free on Linux, Windows and Mac. Keyboard and mouse mapping is one
  of its most-discussed open requests; we already have it.

Both paid clients cover iPhone and Windows, which raises the value of those two apps.

| # | Idea | Value | Effort | Notes |
|---|---|---|---|---|
| 1 | Notarize the Mac app | High | Low | A signing and CI step. Removes the "Open Anyway" step on first launch |
| 2 | Test PSN sign-in with a passkey account | High | Low | Reviews of the newer paid client report passkey logins failing. A launch blocker if ours fails too |
| 3 | One-click diagnostics bundle | High | Low | A "Copy report" button: stats, connection check result, device, console model and the last 60 s of logs, with pairing keys stripped |
| 4 | Update the site's comparison table | High | Low | Add the two paid clients with prices. "Free on every device" against $39.99 |
| 5 | Homebrew cask, TestFlight, Obtainium or F-Droid | High | Low to medium | Replaces "build from source" for the previews. TestFlight needs App Store review |
| 6 | Turn the console off when the stream ends | Medium | Low | Also in "Next" |
| 7 | Idle auto-stop | Medium | Low | No input for N minutes ends the stream and frees the console. Pairs with turning the console off. Warn on screen before stopping, as the PS Portal does before its 10-minute idle disconnect in cloud sessions |
| 8 | Mic noise suppression and echo cancelling | Medium | Low | The open-source client has it. Apple's voice processing provides it on Mac and iPad |
| 9 | Settings backup and iCloud sync | Medium | Low | Two paid clients have it. Saves redoing remaps. Waits for the first public release: the ad hoc signed Mac app and AltStore or SideStore installs can't carry the iCloud entitlement |
| 10 | Zoom and stretch view modes | Medium | Low | Built in the Apple app (Picture fit: Fit, Fill, Safe zoom, and pinch to zoom on iPad and iPhone), not yet tried by hand. Android still to do |
| 11 | Fake console for tests | High | Medium | Record a real session (handshake, Takion, video) once and replay it from a local server, so the full flow runs without the PS5. Do this before the iPhone app and couch co-op so they can be tested without the console |
| 12 | iPhone app | High | Medium | Layout work on the iPad target, plus touch controls for a small screen |
| 13 | Couch co-op | High | Medium | On the roadmap under "Next". The newer paid client has it, and reviews of the older one ask for it |
| 14 | STUN client and NAT check for internet play | High | Medium | Built: STUN, hole punching, and a NAT check in Settings that compares the mapped port from two STUN servers (RFC 5780 section 4.3). A test on a real device away from home is still open (see "Next") |
| 15 | Sign-in by QR code | Medium | Low to medium | "Companion pairing" in "Next". The older paid client does it on TV and PC. The PS Portal uses QR codes for public Wi-Fi sign-in (2024) and new-account setup (2026). Android TV gains most |
| 16 | Per-game profiles | Medium | Low to medium | Remember remaps, picture mode and Smoother motion per title. Depends on how reliable the title shown for "playing" is |
| 17 | Input latency tuning | Medium | Medium | Also in "Next" |
| 19 | Type on a keyboard into PS5 text fields | Medium | Medium | The protocol's on-screen-keyboard channel, with paste and dictation. Needs testing on the console |
| 20 | DualSense features on other controllers | Medium | Medium | Haptics and gyro source selection. Also in "Next" |
| 21 | Launch a specific game | High | Medium to high | The newer paid client claims it. Would allow a widget per game. The protocol path is unknown; a short investigation could move this into the top ten |
| 22 | Internet play behind carrier NAT and over IPv6 | Medium | High | The older paid client's manual lists both as unsupported. The NAT check (row 14) tells a person when they are behind carrier NAT |

Added 2026-12-06 from user posts about switching apps and from the official pages and source of an open-source PC game streaming client and an open-source browser add-on for cloud gaming. Users judge a stream by one delay number and by whether a stutter is the app's fault or the network's, so only the two ideas that answer those made the cut. Colour-coded stats, picture sliders, a screenshot button and a quality lock were weighed and moved to Skip.

| # | Idea | Value | Effort | Notes |
|---|---|---|---|---|
| 23 | Session summary when the stream ends | High | Low | Built in the Mac, iPad and Android apps, not yet tried by hand: play time, average delay, frames dropped, reconnects and the likely cause, on the end screen and as "Last game" on the console's page. The cause comes from the engine's connection check, else from loss or drops. The PC streaming client shows a latency message after each stream. The PS Portal ends cloud sessions with a one-tap quality rating |
| 24 | Split dropped frames in the overlay | High | Low to medium | Lost on the network, late (jitter) or dropped at the display, plus delay variance. The PC streaming client shows all three. Answers "is it the app or my Wi-Fi?" Grade each number in the colours the status line already uses |
| 25 | HDR highlight brightness | Medium | Medium | Users of a paid client report HDR highlights too bright on phones and tablets. A peak-brightness choice in the HDR tone mapping (`rp-media`), not a general picture slider (see Skip). Waits for an `rp-media` owner and a person to judge the picture |

Added 2026-12-07 from the PS Portal update posts on the PlayStation Blog (June 2024 to December 2026). Most of that work is cloud streaming, which stays in Skip. These are the parts that fit a Remote Play client.

| # | Idea | Value | Effort | Notes |
|---|---|---|---|---|
| 26 | 3D Audio in Remote Play | Medium | Medium to high | The PS Portal has offered it with headphones or PlayStation Link since November 2025, so the console can render 3D audio for a Remote Play client. This replaces the old Skip reason ("the console sends stereo"). How the client asks for it (maybe a headphone flag at session start) and what audio comes back are unknown. Needs a PS Portal capture |
| 27 | Remaining playtime for child accounts | Medium | Low to medium | `PlayTimeLeft = 18` exists in `rp-proto/src/media/proto.rs`, but nothing reads it. Show the time left in the quick menu and a toast when it runs low, as the PS Portal does since December 2026. Whether the PS5 sends it during Remote Play is unknown. Needs a child account with a time limit and a capture |
| 28 | Accessibility pass on the screens before the stream | Medium | Low | VoiceOver, TalkBack and the largest text size through discovery, pairing, PIN entry and sign-in. During Remote Play the PS5's own settings apply, so these are the only screens ours cover. The PS Portal added Large Text and Screen Reader to its sign-in screen in December 2026 |
| 29 | Network status from the quick menu | Medium | Low | Already built: the quick menu opens on the stream readout (`QuickMenu.swift`, `ReadoutPanel` in `StreamMenu.kt`). The PS Portal puts it under Quick menu > Troubleshoot > Show Network Status (November 2025) |
| 30 | Quality names that say what changes | Low | Low | Already covered. The PS Portal names its modes "1080p Standard" and "1080p High Quality" and applies a change only after the player restarts the session (March 2026). Our Settings note under each Picture choice gives its upside and cost on both apps, and a change in the quick menu restarts the stream by itself ("Switching to…", `switchPicture` in `StreamView.swift`). Resolution names would fit poorly, since Automatic and Smoothest change the size too |
| 31 | Touchpad touch feedback | Low | Low | Built in the iPad and iPhone app, not yet tried by hand: a dark mark under each finger on the lit touchpad pill, where the console reads it (`TouchpadFingers` in `TouchPad.swift`). The PS Portal added touchpad feedback in June 2024. Android still to do |
| 32 | PS button opens the quick menu | Low | Low | The PS Portal opens its quick menu with the PS button (December 2026). Ours must still send PS to the console, so a long press could split the two |

Added 2026-12-11 from the newer paid client's 2.2 release notes. Its cloud streaming broke when Sony's Windows PS Plus app went down, which backs the Skip reason for cloud play.

| # | Idea | Value | Effort | Notes |
|---|---|---|---|---|
| 33 | Internet play for PS4 | Medium | Medium | `rp-psn` can reach a PS4 since 2026-12-14 (`PsnConsole::main_ps4`): PSN lists no PS4s, so it wakes the account's primary PS4 through the user profile service and learns its device id from the join, as the open-source reference client does. Untested: no PS4 here. Still to do: a way to pick it in `rp play --psn` and the apps, and PS4 registration over PSN. The newer paid client added this in 2.2, and users thanked it for that more than anything else |
| 34 | Higher-quality audio | Low | Unknown | Tested 2026-12-14 on a PS5 (fw 14.40): the console ignores `audioEncoderProfile` (audio0 to audio3, a bogus value) and `audioChannels` (1, 2, 5.1, 7.1) in the launch spec, and video bitrate (5 to 80 Mbit/s). It always sends stereo 48 kHz Opus, 10 ms frames of 80 bytes (64 kbit/s), each packet carrying 2 earlier frames as redundancy. So the newer paid client's "High Quality audio mode" can only be client-side (output path, buffering, no resampling). Nothing to ask the console for |
| 35 | Dual-screen iPhone layout | Low | Medium | The newer paid client added a lens mode and a switch that puts controls on the main screen. Waits for the iPhone app (#12) |

## Skip
| Idea | Why |
|---|---|
| In-app WireGuard | macOS and iOS have system VPNs |
| deko3d renderer and FSR 1.0 | Switch-only GPU API. FSR is already specced in `feature-specs.md` |
| Trophies, game hints | Product extras that need PSN APIs, not protocol |
| PS Plus cloud streaming | A different protocol with more legal exposure, and very high effort. It also breaks whenever Sony changes its own cloud app, as the newer paid client found in December 2026 |
| Friends, invites and party chat | Needs PSN's social APIs. High effort for a client whose job is the stream |
| Save the last 30 s as a clip, screenshot button | The console's Create button already saves screenshots and recent gameplay at full quality, and the OS can capture the window |
| Brightness, contrast and saturation sliders | The game, the console and the screen each have these already. A filter pass also risks the direct-to-display path. HDR highlight peak is a separate tone-mapping choice, kept as #25 |
| Colour-coded stats as a separate item | The status line already grades the delay. Folded into #24 |
| Lock quality (never lower resolution) | Few would choose a frozen picture over a soft one, and dropping quality instead of freezing is a feature we advertise |
| Vision Pro app | Small audience, a new input model, and both paid clients are already there |
| Frame generation from 60 to 120 fps | Adds delay to games that are already smooth |
| Controller-only mode, streamer mode, output for streamers, Live Activity, Mac menu bar item, moving a game between devices | Checklist features with few users. The widget and Siri already cover quick start |
| Ambient glow in the bars around the picture | Anything drawn over or behind the bars takes the Mac full-screen picture off the direct-to-display path, which costs about a frame (see e8183db). Sampling colours cheaply would also need a new rp-ffi call |
| Public compatibility table | Needs uploads from users, which conflicts with the "no analytics" promise |

## Design choices for lowest latency
| Area | Approach |
|---|---|
| Threads | Event-driven: a send happens when input changes, not on a timer. Lock-free queues between real-time threads |
| Video | Native per-platform zero-copy: VideoToolbox→Metal, D3D11VA→D3D11, VAAPI→Vulkan dmabuf |
| Congestion | The same report to the console, plus adaptive bitrate on our side from loss, jitter and decode time |
| UI | One card, one Play button, auto-tuning; settings in a single sheet |
| Stats | Always-available overlay: end-to-end latency estimate, decode ms, jitter, loss |

## Latency wins in the Takion spec
1. **Drop the video reorder wait.** A reorder queue for video AV packets holds every later packet for up to 16 ms when one is missing. Frame assembly places units by `unit_index`, so ordering isn't needed. We hand each packet straight to the frame assembler and flush as soon as FEC has enough units. Complete frames already flush immediately, so the gain is on lossy links: up to 16 ms per gap. Decryption is positional (it decrypts at `key_pos + 16`), so out-of-order handling is safe.
2. **A deadline for stalled frames.** Without one, an incomplete frame is only given up when the next frame starts. We add a deadline, and on miss we send the corrupt-frame report and an IDR request at once. **Field result:** the PS5 spreads a frame's packets across most of the frame interval (a 17-packet frame took about 14.5 ms), so a deadline shorter than one frame drops every frame. The default is now 2 frame intervals (`rp stream --deadline-ms`). The real win is on loss: we give up about 33 ms after the first unit, instead of waiting indefinitely for the next frame.
3. **Audio prefill.** A fixed prefill of 3 frames adds delay. We use an adaptive prefill driven by measured jitter.
4. **No per-packet malloc or memset, and no decode on the socket thread** (listed in spec §6).
