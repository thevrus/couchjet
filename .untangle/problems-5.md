# Problems: crates/rp-ffi and apps/apple (area 5)

Status: PARTIAL. Every rp-ffi source file was read. On the Swift side I read Engine/*, App/Library.swift (the routing and StreamSession parts), App/LastCrash.swift and parts of Views/StreamView.swift and App/Controllers.swift. A background pass comparing the Swift and Kotlin apps file by file had not reported back when the turn cap hit, so the Kotlin items below are only the ones I checked myself.

## Fixes

### F1. The app works with the FFI types and a session handle, not a hand-made copy of the engine API
Today the app copies every FFI type and every session call 1:1. Each new event, stat or failure has to be edited in rp-core, then rp-ffi, then the Swift model, then Kotlin.
New shape: `RemotePlayEngine.connect` returns a `SessionHandle`, a protocol that `EngineSessionRunner` implements: `events`, `setMicMuted`, `setGameSound`, `setVideoVisible`, `changePicture`, `submitPasscode`, `rest`, `lastFrame`, `stop`. `StreamSession` holds the handle. The generated `EngineStats`, `EngineNetCheck`, `EngineTrigger` and `EngineFailure` are used directly, and presentation lives in Swift extensions on them. `MockEngine` returns a mock handle.
- apps/apple/Sources/Engine/Engine.swift:6-51: the protocol takes `Console.ID` on every session call (`setMicMuted(_ id:)`, `changePicture(_ id:)`, `rest(_ id:)` and the rest), so the id-to-runner lookup has to be repeated in each engine. The defaults at :44-51 (`changePicture` returns false, `pairThroughAccount` throws) mean a new engine compiles silently without those features.
- apps/apple/Sources/Engine/LANEngine.swift:260-279: the `Known` actor keeps the address, live runner and latest runner per console id. A second window on the same console replaces the first window's runner (:268-271), so the first window's mute and picture calls reach the wrong session.
- apps/apple/Sources/App/Library.swift:704-741: `StreamSession` threads a `library:` parameter through every call only to reach `library.engine.X(console.id)`.
- apps/apple/Sources/Engine/Models.swift:270-294 (`StreamStats`): copies `EngineStats` (crates/rp-ffi/src/lib.rs:62-89) and renames fields (`assemblyMs` becomes `receiveMs`, `glassMs` becomes `displayMs`, in RustEngine.swift:382-387). Adding a stat means editing four places.
- Models.swift:310-318 (`NetCheck.Grade/Fix`) copies `EngineGrade/EngineFix` (lib.rs:100-120), which copy `core::Grade/Fix`. The mapping is in RustEngine.swift:445-462 and lib.rs:710-733. Three copies of one enum.
- Models.swift:375-384 (`TriggerEffect`) is a copy of `EngineTrigger` (lib.rs:138-145), mapped in RustEngine.swift:464-473.
- Models.swift:406-431 (`SessionEvent`) mirrors `EngineEvent` (lib.rs:166-195), except `.streaming` is split into `.format` and `.streaming` (RustEngine.swift:366-369).
- RustEngine.swift:358-404 and 407-443: the same event is switched over twice, once to relay and once for the report. Stats get two hand-written log formats (:374-381 and :423-428) whose key names already differ: the second has `fps_generated` and the first does not.
- crates/rp-ffi/src/lib.rs:768-830 (`convert`, `failure`, `net_check`): hand-written field-by-field mirrors of rp-core types. That is acceptable at a boundary, but nothing at compile time links a new `SessionStats` field to `EngineStats`. Fix: build `EngineStats` from `SessionStats` through a single `From` impl, together with a test that checks the field counts.

### F2. Failures are typed, and the app never matches on Rust's text
- apps/apple/Sources/Engine/RustEngine.swift:493-503: `personFacing` prefix-matches `"The console asked for its login passcode"` and `"This PlayStation is no longer linked"`. Those strings are produced at crates/rp-core/src/engine/policy.rs:159, engine/remote.rs:140, engine.rs:778 and crates/rp-ffi/src/remote.rs:213. Rewording any of them in Rust silently changes the app's copy to "stopped the game".
  Fix: add `EngineFailure::PasscodeNotEntered`, `PasscodeDuringReconnect` and `NotLinked` (rp-core `SessionError` gets matching variants). The app maps variants to copy.
- crates/rp-ffi/src/remote.rs:211-216: `pick` reports "no longer linked" as `EngineFailure::Other{message}`, while pairing.rs:205 has a real `PsnPairingError::NotLinked`. The same fact is typed in one place and only text in the other.
- crates/rp-ffi/src/lib.rs:832-837: `failure_message` formats non-`Other` errors with `{:?}` ("Busy", "Unreachable") into `FfiError::Refused{message}`. Swift then shows that text as-is through `EngineMessage` (RustEngine.swift:180, 150), so a person can see a Rust Debug name.
- crates/rp-ffi/src/pairing.rs:163-188: `PsnPairingError: From<EngineFailure>` makes pairing depend on the stream API's failure enum. The real source is `rp_psn::Error` plus a `Stage`. A needless link: a new stream failure forces a change to pairing.
- crates/rp-ffi/src/remote.rs:102-106: `psn_consoles` turns every failure into a third enum, `PsnError`. The PSN failure vocabulary exists three times (`EngineFailure`, `PsnPairingError`, `PsnError`). Fix: one `PsnFailure` enum, shared by all three calls.

### F3. Picture and size policy lives in one place, in Rust
- Valid heights are listed differently in four places:
  - crates/rp-ffi/src/lib.rs:865: `Picture::config` takes 540, 720, 1080 and 1440.
  - lib.rs:484: the `change_picture` doc says 540 to 2160.
  - crates/rp-core/src/lib.rs:295: `PICTURE_HEIGHTS` includes 2160.
  - lib.rs:50: `EngineRemoteConfig` says 540, 720 and 1080.

  A start at 2160 is refused, but a `change_picture` to 2160 is accepted.
- apps/apple/Sources/Views/StreamView.swift:899-912: a View picks the size: `maxRows = 1080` (from a PS5 Pro measurement), the ladder `[540,720,1080]`, and HDR only on `console.model == .ps5`. The PS5-only HDR rule is repeated at :286 and stated again in rp-core (SessionConfig "PS5 only").
- Models.swift:321-351: `StreamQuality.light = 540` and `StreamBitrate` 5/50/15 Mbps copy rp-core/src/engine/policy.rs:19 (`HIGH_QUALITY_1080_KBPS = 50_000`) and the 15 Mbps preset.
- apps/apple/Sources/Engine/LANEngine.swift:92: `measure` invents `resolution: ms < 10 ? 1080 : 720` and `hdr: false`. That is a fourth sizing rule, shown to the person as "sharp picture" (Models.swift:86-88).

Fix: rp-ffi exports `picture_for(target_rows, console_is_ps5, screen_hdr, quality) -> EnginePicture` and the bitrate bounds. `EngineConfig` and `EngineRemoteConfig` share one `EnginePicture` record. That also removes the duplicated fields and the two duplicated Debug impls at lib.rs:27-59 and 204-233.

### F4. Matching consoles and naming console ids is one Rust function, not three copies
- apps/apple/Sources/App/Library.swift:161-219 (`sameName`, `routed`) and apps/android/.../Library.kt:114-118 and 395-430 hold the same LAN-to-PSN name-matching algorithm, and the same `"psn-" + sha256[..8]` id (Models.swift:127-129 and Library.kt:105-107).
- The name rule has already drifted from Rust:
  - The apps fold case, accents and the curly apostrophe.
  - `RegistFile::existing` (crates/rp-core/src/regist_file.rs:107) folds ASCII case only.
  - `RegistFile::find` (regist_file.rs:159) compares exactly.

  So `pair_console_psn` (crates/rp-ffi/src/pairing.rs:241) does not see "Ann’s PS5" as the "Ann's PS5" the app matched, and `console_keys` by name misses where the app's routing hits.
- Console ids have drifted between the apps. Swift `LANEngine.remember` (LANEngine.swift:231) uses `host.hostId ?? host.address`, while Kotlin `fromReply` (Library.kt:433) uses `hostId ?: "manual-${address}"`. Swift's `Console.manualID` (Models.swift:120) is only used for typed addresses, so Swift's `isManual` is false for a discovered console with no host id.
- LANEngine.swift:140 and 239 pass `console.id` as `hostID` to `consoleKeys`. That id may be an address or `manual-…`, so the MAC lookup is fed a value that is not a MAC (hidden convention). Kotlin keeps a separate `hostId`.

Fix: rp-ffi exports `same_console_name(a, b)`, used by `RegistFile` as well, plus `route_consoles(found, linked) -> [RoutedConsole]` and `internet_only_id`. Both apps call these. This crosses into rp-core (regist_file.rs).

### F5. Game summary logic lives once, in Rust
- apps/apple/Sources/Engine/SessionSummary.swift:1-102 and apps/android/.../SessionSummary.kt:1-131 are line-for-line copies: thresholds, the counter-rollover rule, the copy, and `duration()`. Their tests are duplicated too (apps/apple/Tests/SessionSummaryTests.swift and apps/android/.../SessionSummaryTest.kt).
- `lossyPct = 2.0` (SessionSummary.swift:26 and SessionSummary.kt:114) copies `POOR_LOSS_PCT = 2.0` (crates/rp-core/src/netcheck.rs).
- The "count that goes down" rollover (SessionSummary.swift:18-23 and 38-43) works around engine counters the code says never reset. The rule belongs where the counters are made.
- The rule that "a reconnect during a picture change is not a drop" appears in Library.swift:827 and in SessionSummary.kt:47.

Fix: a `SessionSummary` UniFFI object in rp-ffi (or a pure module in rp-core) fed by the engine's own events, exposing `line`, `cause` and `is_worth_showing`. Both apps' copies and tests go away.

### F6. Controller wire layout is exported, not copied
- apps/apple/Sources/App/Controllers.swift:428-443: 16 button bits copied from crates/rp-proto/src/controller.rs:15-30. RustEngine.swift:323-324 uses raw `1 << 5` and `1 << 4` again. `EngineController.buttons: u32` (crates/rp-ffi/src/lib.rs:240) forces every app to know the wire bit order. Android almost certainly copies them as well (not verified).
- The +y-up stick convention is enforced by `flip` (lib.rs:890-893) and assumed by Controllers.swift:529-532. It is documented only in the doc comment at lib.rs:235-237.

Fix: export a `#[repr(u32)] uniffi::Enum EngineButton` with discriminants, or a function returning the mask per button. Apps OR those values together.

### F7. Pairing save policy exists once (crosses into rp-cli and rp-core)
- crates/rp-ffi/src/pairing.rs:234-269 (`register_and_save`, `save_new`) and crates/rp-cli/src/psn_cmd.rs:117-150 (`save_pairing`, `refuse_existing`) implement the same "refuse by name, then check by MAC, else save aside" policy twice.
- PIN pairing at pairing.rs:99-120 saves with a third policy: `save` renames to `.bak` and runs no clash check.
- PIN validation differs: rp-ffi `parse_pin` (pairing.rs:293-299) requires exactly 8 digits, while rp-cli main.rs:222 accepts any u32. rp-cli normalizes the account id (main.rs:224), but `pair_console` does not and relies on each app to call `normalize_account_id` first.
- `target = format!("{:?}", p.target)` (pairing.rs:109) makes a Debug string ("Ps5_1") into stored data.

Fix: `rp_core::pairing::{Pin::parse, AccountId::parse, save_new_pairing(dir, result, Policy)}` used by both front ends.

### F8. Android-only stream settings go through the config, not process globals
- crates/rp-ffi/src/lib.rs:605-636: `SMOOTHER_MOTION` and `SHARPER_PICTURE` are statics set over raw JNI and read in `video_sink` (lib.rs:586-587). This is a hidden global with a call-order rule: set them before `start`. The comment admits it avoids "changing the Swift bindings". On Apple the same settings go to the video layer by another route.

Fix: `EngineConfig.video: EngineVideoOptions { smoother_motion, sharper_picture }`. Apple ignores or uses the fields.

### F9. "VPN on" and "wired" are decided once
- apps/apple/Sources/Engine/VPN.swift:40-42 treats an interface of type `.other` on the path as a VPN. crates/rp-net/src/lib.rs:273-276 matches interface names (utun, wg, tailscale…) and drives `Fix::TurnOffVpn`. The two can disagree on screen: the notice says a VPN is on while the verdict says Great, or the other way round.
- Three `NWPathMonitor`s exist: VPN.swift:24, RustEngine.swift:18 (`watchLink`, which skips tunnels by type) and LANEngine.swift:246 (`macIsWired`, which does not skip tunnels). Two different "is it wired" answers.

Fix: one `NetworkPath` observer in the app feeds `set_link` and the VPN notice, or Rust's rp-net answer is exported and used for both.

## Unattached problems
- crates/rp-ffi/src/lib.rs:736-757: the `diagnostics` log line is a 25-field format string, pinned by a test that copies it (lib.rs:1112-1129). apps/apple/Tests/DiagnosticsReportTests.swift:90 hard-codes the `engine frames=…` line. A format change breaks both.
- crates/rp-ffi/src/crash.rs:41 and apps/apple/Sources/App/LastCrash.swift:47-57: the `key=value` panic file format is written in Rust and parsed in Swift (Kotlin Diagnostics.kt likely parses it too). Fix: `last_panic(path) -> Option<PanicRecord>` exported.
- LANEngine.swift:39-62: `localSubnets` clamps to /22 and keeps at most 4, copying the limits in rp-proto `discovery::Subnet::parse` and `discover_sweep` (cited in its comments). Changing the Rust limit silently breaks the iOS sweep.
- crates/rp-ffi/src/lib.rs:895-902: `touch_max` (the PS4/PS5 touchpad far corner) lives in the FFI. rp-proto/src/controller.rs:379 documents the same numbers. It belongs in rp-proto as `Console::touchpad_max()`.
- lib.rs:463-479: `set_controller` keeps pad state (`PadTrack`, `orientation.rs`) in the FFI. Any other front end (rp-cli with a real pad) has to reimplement touch ids and pose fusion. It belongs in rp-core input.
- RustEngine.swift:53-68: `EngineSessionRunner` reads `UserDefaults` (`SettingKey.haptics`, `VibrationStrength.saved`) and listens to every defaults change. The engine layer reaches into the settings store (wrong direction). Fix: pass the settings in.
- Engine.swift:4-5: the doc says "rp-ffi will provide the real implementation; until then MockEngine". It is stale.
- LANEngine.swift:238: "in-app pairing comes later". Stale.
- `MockEngine` (Engine.swift:59-60, 204-215) copies the engine's reconnect timings (6 s wait, 40 s give-up). Library.swift:611-614 `reconnectGrace = 60 s` restates the same engine policy ("every 6 s, none past 30 s"). If the engine changes its timings, the backstop and the mock keep the old ones.
- LANEngine.swift:65-69 uses `discoverConsoles(target:)` for `probe`, but `probeConsole` for `measure` (:87) and for `answersHere` (:143). There are two ways to ask one console.
- crates/rp-ffi/src/pairing.rs:209-215: `pair_console_psn` makes a `stop` that is never set, so the app cannot cancel a pairing that can take two minutes. This is a parameter only the stream workflow uses.
- StreamView.swift is 1954 lines and mixes session options, PiP, pointer handling, background hold and refresh logging (RefreshLog :1874) in one View.

## Special cases kept
- crates/rp-ffi/src/lib.rs:344-346: the video sink is made first so Android always takes over the window reference (ANativeWindow ownership rule).
- lib.rs:299-302: a `stop` that arrives during session start is re-applied (race with the PSN thread).
- crates/rp-ffi/src/remote.rs:218-237 (`OPENING`, 50 ms poll) and :140-154 (`wait_left`, `LEAVE_WAIT` 3 s): PSN allows one open session per attempt. Needed.
- remote.rs:172: `Status(401)` and `Store(_)` map to SignInNeeded. Sony protocol behaviour.
- crates/rp-ffi/src/pairing.rs:225-226 and remote.rs:233: a poisoned lock is taken over. Nothing is kept under the lock.
- RustEngine.swift:49: `psnWaitLeft(timeoutMs: 1000)` at quit, so Sony's session is left.
- LANEngine.swift:14-31: the iOS sweep exists because there is no multicast entitlement. An OS quirk.
- RustEngine.swift:186-197: tunnels skipped for the link type. OS quirk (but see F9).
- Swallowed errors, kept but noted:
  - lib.rs:415: `let _ = enc.push`. A frame dropped inside the encoder.
  - lib.rs:421: `let _ = enc.reset()`. Should at least log.
  - pairing.rs:267: `let _ = file.save_aside`. The error is still reported as NotSaved.
  - remote.rs:71: `let _ = TOKEN_STORE.set`. Called once.
  - crash.rs:26: `let _ = fs::write` inside a panic hook.
  - nat.rs:32: any error becomes `Blocked`. This hides a socket error as "UDP blocked" and is questionable.
  - LANEngine.swift:18 and 143: `try?` on the sweep and probe.
  - Library.swift:757-760: a refused passcode is only logged.
  - Pairing.swift:23 and 27: `try?` on the keys dir and the backup flag. This one is questionable: a failed exclude-from-backup is silent.
- `#[cfg(target_vendor = "apple")]` tests at lib.rs:1002 and 1026 run only on Apple because the headless sink exists only there.
- PS4/PS5 special-casing in this area:
  - lib.rs:897-902: touch max.
  - StreamView.swift:286 and 907: HDR.
  - Models.swift:467-476: error copy per model.
  - Models.swift:145: account pairing PS5 only.
  - Library.swift:207: an internet-only console is assumed `.ps5`.

  The rules are scattered, see F3 and F6.

## Restating comments
- crates/rp-ffi/src/lib.rs:532 ("The 1 Hz report goes to the app as log lines.")
- lib.rs:759 ("Forwards rp-core events to the app in FFI shape.")
- lib.rs:885 (`vec3` doc)
- crates/rp-ffi/src/remote.rs:114 ("Counts one PSN session in OPEN for as long as it lives.")
- remote.rs:30 and lib.rs:203 and 218 ("The id/keys stay out of logs.") are borderline. They state the reason, so keep them.
- apps/apple/Sources/Engine/RustEngine.swift:576 ("Unmute.")
- RustEngine.swift:584 ("Mute: releases the microphone until resume.")
- RustEngine.swift:605 and 664 ("On queue.")
- apps/apple/Sources/App/Library.swift:843 ("Saves the picture every frameSaveInterval while streaming, until cancelled.")
- Library.swift:725 ("The window's visibility, forwarded to the engine on change.")
- apps/apple/Sources/Engine/LANEngine.swift:83 ("Times a real discovery round trip to the console.")

## Weak tests
- crates/rp-ffi/src/lib.rs `diagnostics_has_engine_video_and_audio_lines`: it repeats the implementation, copying the format string's tail, so it pins wording rather than behaviour. It cannot catch a wrong value in a field.
- lib.rs `converts_the_dropped_frame_split`, `streaming_carries_hdr`, `converts_the_verdict_with_its_fix`: they repeat the implementation, each checking a field-by-field copy. They would not catch a new `SessionStats` field that was never forwarded. A field-count check would.
- crates/rp-ffi/src/pairing.rs `redirect_url_matches_rp_psn`: cannot fail, since it compares a pass-through with its source.
- lib.rs `stop_ends_the_session` and `settings_and_stop_made_before_the_session_reach_it_once_it_starts`: sleep and poll for up to 15 s against TEST-NET. Timing-dependent and slow.
- crates/rp-ffi/src/remote.rs `one_attempt_opens_at_a_time_and_quit_waits_for_open_sessions`: tied to internals (the statics), with 60 to 120 ms sleeps as the "must wait" proof. Flaky under load.
- apps/apple/Tests/SessionSummaryTests.swift and apps/android/.../SessionSummaryTest.kt: duplicated tests of duplicated logic (F5). Each copy can only catch drift in itself.
- apps/apple/Tests/DiagnosticsReportTests.swift:90: a hard-coded engine log line, tied to Rust's format rather than to report behaviour.

## Skipped (not read; turn cap)
apps/apple/Sources/App: ButtonMap.swift, PadFocus.swift, Platform.swift, CouchjetApp.swift, DiagnosticsReport.swift, InstallCount.swift, PostHog.swift, UpdateNotice.swift, Updater.swift, Intents.swift, LocalNetworkAccess.swift, BluetoothBattery.swift, LastFrames.swift, Feedback.swift, OrientationLock.swift. Controllers.swift was only partly read.

apps/apple/Sources/Views: everything except parts of StreamView.swift, including SettingsView.swift, TouchPad.swift, QuickMenu.swift, ConsoleDetail.swift, Sheets.swift, Gloss.swift, LibraryView.swift and PSNSignIn.swift.

Also skipped: apps/apple/Widget, most of apps/apple/Tests, the full Swift-to-Kotlin comparison (its subagent had not returned), deslop-please, and git co-change analysis beyond file touch counts.
