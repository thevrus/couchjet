# Problems: apps/android (Kotlin) and its use of crates/rp-ffi

PARTIAL. Read in full: NativeWindow, LiveSession, CouchjetApp, Tv, MainActivity, StreamActivity, StreamStats, SessionSummary, AppSettings, PadState, Gamepad, ButtonMap, MenuButtons, Library, KeystoreTokenStore, Diagnostics, Count, the Pairing object in SetUp.kt, networkNote in Settings.kt, test/ParityTest.kt. Also read rp-ffi lib.rs, discovery.rs, crash.rs and remote.rs (store and wait_left). Compared against Swift Models.swift, SessionSummary.swift, ButtonMap.swift, Controllers.swift, LastCrash.swift and DiagnosticsReport.swift. The files not read are listed at the end.

## Fixes

### F1. Session presentation lives once, in rp-ffi: a `SessionSummary` object and engine-side wording for failures and verdicts
Today SessionSummary, the failure copy, the route titles, the picture summary, the rtt label and the net-notice rule are written twice: once in Kotlin and once in Swift, word for word. The fix: rp-ffi exports a `SessionSummary` uniffi Object that is fed `EngineEvent`s and exposes `line()`, `cause()` and `is_worth_showing()`. `EngineFailure` gains a `message(console_name, model, over_internet)` function, or `Ended` carries the words, like `EngineNetCheck.advice` already does. `Streaming` carries a `summary` string, and `NetCheck` carries `notice: Option<String>` and `status_line`. The apps keep only the layout. This crosses into area 5 (rp-ffi + apps/apple): Swift deletes its copies too.
- apps/android/.../SessionSummary.kt:11-131 is a line-for-line port of apps/apple/Sources/Engine/SessionSummary.swift:5-100. It has the same LOSSY_PCT=2.0, MINIMUM_SECONDS=10, rank table, duration format and five cause sentences. Any change to the rule needs both edits, and only parity by eye stops drift.
- StreamActivity.kt:974-995 `failureMessage` says it is "As the Apple app words them", but it has already drifted from Models.swift:463-485:
  - CannotWake on Android is generic. Swift gives PS4- and PS5-specific Settings paths.
  - RemotePlayOff on Android always gives the PS5 path. A PS4 player is told the wrong menu.
  - ConnectionLost and PsnUnavailable carry different text.
  - SignInNeeded says "in Settings" on Android only.
  - Result: Android players get worse or wrong instructions.
- StreamStats.kt:131 `pictureSummary` = Models.swift:305 `VideoFormat.summary`. Diagnostics.kt:72 rebuilds the same string a third time instead of calling pictureSummary.
- StreamStats.kt:148-152 `PlayRoute` titles = Models.swift:393-399.
- StreamStats.kt:158-162 `linkLabel` thresholds (10 and 25 ms) = Models.swift:50-56 `Quality(rttMs:)`. Library.kt:575-580 also hard-codes "Excellent/Good/Fair connection", like Swift's `headline`.
- StreamStats.kt:165-179 `connectionStatus` and `netNotice` (which fixes suggest Light, and the " Or set Picture to …" suffix) = StreamView.swift:~380-386. This is policy about `EngineFix` that rp-core owns, re-derived in each app.
- StreamStats.kt:155 `NetVerdict` exists only because the generated type can't be built in tests. It is a shadow type to keep in step with `EngineNetCheck`.
- Settings.kt:368-377 `networkNote` copies SettingsView.swift:560-575 word for word, for `NetworkMapping`. rp-ffi words NetCheck advice in Rust but leaves NetworkCheck to each app, so the copy placement is inconsistent.
- LiveSession.kt:43-44 `liveStatus` ("Playing now"/"Connecting…") = Library.swift:879. Home.kt:446-449 `primaryTitle` = ConsoleDetail.swift:190-194.

### F2. Controller vocabulary exported from rp-ffi: button bits, the remap model, and the Create+Options chord
Today the rp-proto button bits are re-typed in Kotlin and in Swift, and the remap model is written twice and has already diverged. The fix: rp-ffi exports `EngineButton` (a uniffi Enum with `bit()`), or `EngineController.buttons: Vec<EngineButton>`. It also exports a `ButtonMap` Record and `apply(map, physical) -> Mapped` in Rust, with the saved names as the enum's string form. The apps keep only what is platform-specific: the key-code-to-PadButton tables. Crosses into area 1 (rp-proto) and area 5.
- PadState.kt:13-30 `Btn` has 16 bit values copied from crates/rp-proto/src/controller.rs:15-30. Controllers.swift:428-443 is a third copy. If one bit changes, the console gets the wrong button on two platforms with no compile error. `EngineController.buttons: u32` is untyped (rp-ffi lib.rs:239-241).
- ButtonMap.kt:14-166 (PadButton, PSButton, apply, Nintendo swap, the "controls.buttons.pad.a" saved keys) duplicates apps/apple/Sources/App/ButtonMap.swift. It has drifted:
  - Swift has `stickUp/Down/Left/Right`, Xbox `share` and the paddles. Kotlin lacks them.
  - Kotlin saves `View` as "options" and `Menu` as "menu", matching Swift raw values only by hand-made convention (ButtonMap.kt:8-9, 27-28).
  - The comment claims the saved names "match the Apple apps", but nothing reads one platform's prefs on the other. The matching is an invisible rule with no consumer.
- StreamActivity.kt:1300-1302 holds SONY_VENDOR_ID and the DualSense product ids. StreamActivity.kt:523 has "Create and Options" vs "View and Menu" chord copy. Both are pad identity facts kept inside an Activity, apart from Gamepad.kt.

### F3. One Android engine handle instead of three side channels (JNI statics, NativeWindow.init order, packed status bits)
rp-ffi lib.rs:604-636 explains why "Smoother motion" and "Sharper picture" sit in JNI statics rather than `EngineConfig`: it avoids changing the Swift bindings. That trades a visible field for a hidden global. The fix: add `#[uniffi(default)] smoother_motion: bool, sharper_picture: bool` to `EngineConfig` and `EngineRemoteConfig`. The defaults keep Swift compiling. Apple can honour or ignore them. Replace `upscaleStatus(): Long` with an `upscale: Option<UpscaleStats>` Record in `EngineStats`. Make `init(context)` part of `CouchjetApp.onCreate`, which is the only process entry. Crosses into area 3 (rp-media android) and area 5.
- NativeWindow.kt:12-14 + StreamActivity.kt:710-711 call `smootherMotion()`/`sharperPicture()`, which set process globals (`jni::SMOOTHER_MOTION`/`SHARPER_PICTURE`, lib.rs:607-635). `video_sink` reads them at start (lib.rs:586-587). Hidden call order: the calls must come before `EngineStream.start`, and a change made in between leaks to the next stream.
- StreamStats.kt:192-198 `UpscaleStatus.of` decodes a bit layout (bit 63 on, 62 failed, 61 unfit, low 32 = µs+1) that rp-media/src/android/mod.rs:162 packs. Two languages share one undocumented ABI. Changing either side gives silent wrong readings. StreamActivity.kt:868 polls it on every Stats event instead of reading it from the event.
- `NativeWindow.init` must run before any PSN call or "the first PSN request aborts the process" (lib.rs:653-657). It is called from MainActivity.kt:42 and again from StreamActivity.kt:349. CouchjetApp.kt:16 registers the token store earlier without it. Every new entry point (a widget, a deep link) has to know this rule.
- NativeWindow.kt:6 loads the library inside the object. CouchjetApp catches `Throwable` at :15-20 because loading may fail. Library.kt:299 and :270 each catch "a library that failed to load". One load failure is handled in three places.

### F4. One config builder for LAN and internet streams
The fix: one `StreamRequest` Record in rp-ffi holding the picture fields plus `target: Lan{host,keys} | Psn{console_id}`, with one constructor. Kotlin then builds the request once. Crosses into area 5.
- rp-ffi lib.rs:27-59 defines `EngineConfig` and `EngineRemoteConfig` with the same six picture fields copied. lib.rs:854 `Picture` is a third internal copy.
- StreamActivity.kt:713-734 builds both configs field by field from the same `picture`. A new field such as `bitrate_kbps` must be added twice, and Android already omits `bitrateKbps` in both.
- `microphone = false` is hard-coded at StreamActivity.kt:719 and :731. Android never calls `pushMicPcm`/`setMicMuted`, yet rp-ffi always builds rp-mic for Android. That is dead surface on this platform.
- AppSettings.kt:139-143 has a TODO: Apple gates HDR on a PS5, and Android doesn't because `Console.isPs5` isn't passed to the stream screen. The PS4/PS5 rule is scattered (see F6).

### F5. Console library and discovery policy shared in Rust
Today the console list rules (id conventions, rest grace, name matching against the account, subnet search) are written separately on Android and Apple, and the two use different discovery calls. The fix: rp-ffi gains a `ConsoleLibrary` (or pure functions) that owns `merge(found, known, linked)`, `same_name`, `internet_only_id`, `manual_id` and the rest grace. Android calls `sweep_consoles` with the subnets from `LinkProperties`, as Apple does, or rp-ffi offers `discover_lan(subnets)` that does both broadcast and sweep. Crosses into area 5.
- The "manual-<address>" id convention appears at Library.kt:45, :431 and :446, StreamActivity.kt:374, and Models.swift:120-121. A typo in one place splits one console into two.
- `keys` dir is built three times: Library.kt:132, StreamActivity.kt:378 and SetUp.kt:132. Only Pairing creates it (mkdirs). Move it into one `Paths.keys(context)`.
- Library.kt:106-118 `internetOnlyId` (SHA-256, first 8 bytes) and `sameName` (NFD, curly apostrophe) are rules that must agree with the Mac's routing, or one account console lists twice. Their Swift equivalents in Library.swift were not cross-read, so this is likely but unverified.
- Library.kt:395-427 `route()` (pair LAN consoles to the account by unique name) and :527-537 REST_GRACE_MS = 20 s are session-policy copies from the Mac ("as on the Mac" comments).
- Library.kt:590-637 computes subnet broadcasts and calls `discoverConsoles(target)` once per broadcast address. Apple uses `sweepConsoles(subnets)` (LANEngine.swift). That gives two discovery strategies for one problem, and `sweep_consoles` is unused on Android.
- Library.kt:439 calls `consoleKeys()` (a disk read in Rust) for every discovery reply just to learn `isPaired`. Pairing state is derived by probing key files, so the app depends on the internals of the key layout.

### F6. PS4/PS5 handled in one place
Each place below makes its own PS4/PS5 decision. The fix: carry the model (`FoundConsole.is_ps5` → `Console.model`) into the stream intent and `EngineConfig`, and let rp-core or rp-ffi decide what is allowed (HDR, account pairing, failure copy).
- Library.kt:53 defaults `isPs5 = true`, and :504 uses `optBoolean("ps5", true)`, so a PS4 with no saved field becomes a PS5.
- Library.kt:75 `canPairThroughAccount` requires a PS5.
- AppSettings.kt:139-141 has the HDR TODO.
- StreamActivity.kt:981-983 always uses PS5 copy (see F1).
- MAX_ROWS = 1080 at AppSettings.kt:6-7 says "A PS5 Pro refuses 1440p … as on the Apple apps". It is a console rule kept as an app constant, and Swift `StreamQuality` has its own copy. The fitRows set {540, 720, 1080} at AppSettings.kt:36 copies what rp-ffi accepts (lib.rs:31, 483).

### F7. Crash file and report redaction as one Rust-owned format
Today Rust writes the panic file and both apps parse it, and both apps carry the same redaction rules. The fix: rp-ffi exports `last_panic(path) -> Option<PanicRecord>` instead of making each app parse the file, and `redact(text, secrets) -> String`. Crosses into area 5.
- rp-ffi crash.rs:41 writes `at=/thread=/location=/message=`. Diagnostics.kt:246-253 `panicText` and LastCrash.swift:54-55 each parse it. If a key is renamed, both reports silently say "unknown".
- Diagnostics.kt:164-191 `Redactor` (word rule, IPv4/IPv6/MAC/hex/home/UUID patterns) is copied from DiagnosticsReport.swift:131-161. This is a privacy rule. A pattern fixed on one side leaks on the other.
- Diagnostics.kt:78-85 re-serializes `EngineStats` field names into a log line by hand. A new stats field is missing from the report until someone notices.

### F8. Sign-in state has one owner
Today the sign-in is kept in two places, and a Kotlin flag guards a race inside Rust. The fix: rp-ffi exports `psn_sign_out()` and `psn_account() -> Option<PsnAccount>`, which read the token store. The app keeps no `accountId` copy, and rp-psn refuses to save after sign-out itself. Crosses into area 4 (rp-psn).
- The PSN sign-in lives in two stores: the Kotlin prefs "psn/accountId,onlineId" (SetUp.kt:93-121) and the Rust token blob via KeystoreTokenStore. Library.kt:261 throws `SignInNeeded` itself when the prefs lack the id: "don't ask, or a refresh could bring the old sign-in back".
- KeystoreTokenStore.kt:68-70 and :108-118 add a `signedOut` flag that guards a refresh race inside rp-psn. Callers must call `reopen()` before `psnSignIn` (SetUp.kt:115), which is a call order they just have to know.
- Settings.kt:315 `isKept()` checks that the file exists. It is a third view of the same state.

## Unattached problems
- StreamActivity.kt (1432 lines) holds the stream lifecycle, input routing, rumble motors, failure copy, the passcode dialog and the Vortex animation (:1316-1432). Only Settings changes touch it (7 commits, the most churned file), so one file changes for many reasons. Split the rumble output (:897-971), the Vortex (:1316-1432) and the input dispatch (:278-345).
- Haptics setting split: "Vibration off" needs both `setHapticsEnabled(false)` (StreamActivity.kt:766) and Kotlin zeroing the `Rumble` events (:900-901). Strength also needs both `setHapticsGain(scale)` (:767) and `VibrationStrength.apply` (:900). One setting is applied in two layers, and only a comment ties them.
- `psnWaitLeft` is never called on Android. rp-ffi remote.rs:130-137 says a session that is not left stays open until PSN times it out. StreamActivity.onStop → `destroy()` leaves it to the background thread, so if the process dies first, the session stays open.
- Live (LiveSession.kt:19-40) and `Library.restedAt` (Library.kt:517-545) are process-wide singletons that Activities write to so Home can read. This is a global mutable channel between screens.
- `AppSettings.of(this)` is re-read and re-constructed in StreamActivity.kt:351, 541, 548, 574, 691 and 872. The settings key is also written mid-stream (switchPicture/switchHdr, :542, :549) with an undo lambda. Persisted settings double as session state.
- MainActivity.kt:47-51 and StreamActivity.kt:362-364 both run the debug "preview" check (FLAG_DEBUGGABLE + extra). The rule is copied.
- Count.kt:40 ENDPOINT and body shape duplicate PostHog.swift:8 and :47-49. The PostHog key is hard-coded in app/build.gradle.kts:28 and also used by the site. These are values that have to change together across three products.

## Special cases kept
- StreamActivity.kt:322-325: a pad's own Back is treated as Create, so the stream doesn't end. Android OS quirk.
- StreamActivity.kt:338-345: the hid-playstation touchpad arrives as a Sony pointer device. Kernel quirk.
- Gamepad.kt:76-78: a stick dead-zone floor, because hid-playstation reports flat = 0. Measured driver quirk.
- Gamepad.kt:84-86: BRAKE/GAS read as triggers. Driver variance.
- StreamActivity.kt:928-937: vibrator 0 is the strong motor and 1 the weak one (EventHub). OS fact.
- AppSettings.kt:68-74: smoother motion on by default on TV. Measured on a Shield (75% vs 99%).
- StreamActivity.kt:622-623: `runCatching` around getNetworkCapabilities, because of a SecurityException on some builds. OS quirk.
- StreamActivity.kt:563-569 and :779-784: `catch Exception` for an engine panic surfacing as InternalException. Needed while panics cross UniFFI.
- Library.kt:586-606: the subnet broadcast fallback, because a MediaTek phone drops 255.255.255.255. Measured. Keep it, but see F5.
- KeystoreTokenStore.kt:54-58: `dropped()` on a bad tag or invalidated key. The person signs in again.

Swallowed errors (recorded):
- CouchjetApp.kt:15-20 catches Throwable.
- Library.kt:269-272 catches Throwable and logs.
- Library.kt:311 and :366 `runCatching { probeConsole }.getOrNull()`. Network errors are indistinguishable from silence.
- Library.kt:439 `runCatching { consoleKeys }.getOrDefault(false)`.
- Diagnostics.kt:223 `runCatching { keepPanics }`.
- Count.kt:76 and :109.
- KeystoreTokenStore.kt:111, :140 and :164.
- StreamActivity.kt:1246-1248 catches FfiException and only logs: a refused passcode gives the user no feedback.

Sleeps and retries:
- StreamActivity.kt:436-447 runs a 50 ms resend loop because the console treats silence as release. Protocol fact.
- Library.kt:206-212 polls every 5/15/30 s.
- StreamActivity.kt:604 `delay(4_000)` for the notice.

## Restating comments
- AppSettings.kt:57 `/** 60 or 30. */` restates the getter.
- AppSettings.kt:113 `/** Game volume, 0..1. */` restates coerceIn.
- StreamActivity.kt:519 is an orphaned KDoc ("Smoother motion was asked for…") that sits above `menuHint`, not `tellFramegenBehind`. It is misplaced and duplicated.
- StreamActivity.kt:804 `/** Stops and frees the stream, if there is one. Safe to call twice. */` restates the body.
- StreamActivity.kt:850 `{} // logged in onEvent` is acceptable, but onEvent already returns early, so the branch is dead.
- LiveSession.kt:25 `/** A token for one stream screen, to pass to the calls below. */` restates newOwner.
- PadState.kt:105 `/** True while anything is held, so the owner keeps resending. */` is half restating (the second half is useful).

## Weak tests
- ParityTest.kt `each picture choice has its note`: checks only that the notes are distinct plus one literal. It repeats the implementation and catches no wrong note.
- ParityTest.kt `settings copy follows the account` and `the main button goes back to an open game`: string literals copied from the implementation. They fail on any copy edit and catch no behaviour bug. The real risk, drift from the Swift copy, is not tested.
- ParityTest.kt `no user-facing copy here uses a semicolon or an em dash`: covers six strings. It skips failureMessage, netNotice, SessionSummary.cause and networkNote, so the house rule is unchecked where most copy lives.
- ParityTest.kt `a stream screen ends only its own session`: tests the process-global `Live` and resets it in @After. It is tied to the singleton (fine as a behaviour test, but order-dependent if a test fails before `lastOwner` is set).
- SessionSummaryTest.kt and StreamStatsTest.kt (not read in full) test Kotlin copies of logic that Swift tests separately (SessionSummaryTests.swift). Two suites guard two copies, and neither checks they agree.

## Skipped (not read)
Home.kt (except primaryTitle), SetUp.kt (except Pairing), Settings.kt (except networkNote), StreamMenu.kt, StreamReadout.kt, TouchControls.kt, Updates.kt, UpdatePrompt.kt, ButtonsSettings.kt, Gloss.kt, Theme.kt and Licenses.kt. All tests except ParityTest. scripts/build-rust.sh. rp-ffi pairing.rs and orientation.rs. No deslop-please or cargo run. The turn cap was reached.
