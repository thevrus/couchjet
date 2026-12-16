# Check 3 — wave-3 apps, comments pass, tests pass

Reviewed only in worktree `/Users/vr/Developer/couchjet-untangle` (branch `refactor/untangle`), diff `8077a09..HEAD -- apps/apple apps/android crates/rp-ffi/src/summary.rs docs AGENTS.md crates/rp-core/src/regist_file.rs`. Main checkout ignored. No builds run.

## (a) Logged app changes present in the diff?

- **SessionHandle — CONFIRMED.** Protocol `apps/apple/Sources/Engine/Engine.swift:6`; `connect` returns `(SessionHandle?, AsyncThrowingStream<...>)` at `Engine.swift:46`, `LANEngine.swift:131`; `RunnerSlot: SessionHandle` fills when the runner starts (`LANEngine.swift:135`, `:209`, fill at `:213`); `EngineSessionRunner: SessionHandle` (`RustEngine.swift:14`); `StreamSession` holds `handle` (`Library.swift:588`, `:649`) and routes rest/mic/sound/visibility/picture/passcode/lastFrame through it (`Library.swift:680`, `:709`, `:719`, `:729`, `:736`, `:756`, `:858`). No by-id runner map remains.
- **pictureFor / EnginePicture adoption — CONFIRMED.** Rust `EnginePicture` (`crates/rp-ffi/src/lib.rs:39`), `picture_for` (`lib.rs:989`); Swift `StreamView.swift:901` asks `pictureFor(...)`, `Models.swift:355` builds `EnginePicture`; Kotlin `AppSettings.kt:145-146` (`choose = ::pictureFor`, injectable for JVM tests), `StreamActivity.kt:572`.
- **failureText — CONFIRMED.** Rust `failure_text` (`lib.rs:1004`); Swift `RustEngine.swift:470`; Kotlin `StreamActivity.kt:993` (`failureText(f, consoleName, isPs5, internetId != null)`).
- **SessionSummary object — CONFIRMED.** Rust object `crates/rp-ffi/src/summary.rs:169` (`new` :176, `add_stats` :181, `line` :196, `cause` :201, `is_worth_showing` :206). Swift `SessionSummary.swift` and Kotlin `SessionSummary.kt` deleted in diff; Swift uses generated type (`Library.swift:55`, `:621`), Kotlin `StreamActivity.kt:88` import + `:203` `SessionSummary()`. Swift call sites use `game.line()`/`game.cause()` (QuickMenu diff), matching FFI methods.
- **Button bits — CONFIRMED.** Rust `button_bit` (`lib.rs:1121`, mapping to `rp_proto::controller::Button`); Swift `Controllers.swift:428-443` (`buttonBit(button: .cross)` … `.ps`, replacing `1 << n` constants in diff); Kotlin `PadState.kt:16-23` (`bit(EngineButton.CROSS)` … from generated enum ordinals, with the JVM-test rationale in the comment at `PadState.kt:16-18`).
- **sameConsoleName / configDir / manualConsoleId delegation — CONFIRMED.** Rust `same_console_name` (`lib.rs:1157`), `config_dir` (`lib.rs:1164`), `manual_console_id` (`lib.rs:1177`), `internet_only_id` (`lib.rs:1184`). Swift: `Library.swift:161` `sameName`, `Models.swift:119` `manualID`, `Models.swift:126` `internetOnlyID`, `Pairing.swift:12` `configDir()`; plus `psnAccount()` fallback `Pairing.swift:53`, `:65`, tunnel names `VPN.swift:43` (`isTunnelInterface`), sweep clamp `LANEngine.swift:58` (`clampSweepSubnets`), `lastPanic()` `LastCrash.swift:38`. Kotlin: `Library.kt:104` `internetOnlyId`, `Library.kt:110` `sameName`, `Library.kt:423` `manualConsoleId`, `SetUp.kt:98`, `:101` `psnAccount()`, `Diagnostics.kt:242` `lastPanic()`.
- **PS4-over-PSN entry (id `ps4-main`) routing — CONFIRMED.** `MAIN_PS4_ID = "ps4-main"` (`crates/rp-ffi/src/remote.rs:36`); `psn_consoles` pushes it last with `is_ps5: false` (`remote.rs:117`, `:127`); `link()` special-cases it to `PsnConsole::main_ps4()` (`remote.rs:298`); `pair_console_psn` special-cases it (`crates/rp-ffi/src/pairing.rs:205-207`). App side: Swift mock `Engine.swift:117`, generated `isPs5` mapped to `.ps5`/`.ps4` at `LANEngine.swift:99`, `Library.swift:210`; Kotlin `Library.kt:411` (`isPs5 = l.isPs5`), threaded to the stream via `EXTRA_PS5` (`Home.kt:477`, `:492` diff).

## (b) Generated bindings vs rp-ffi Rust API

- **CONFIRMED (spot-checked both ways).** Rust→Swift: `picture_for` (`lib.rs:989`) → `pictureFor` (`apps/apple/Generated/rp_ffi.swift:5376`); `failure_text` (`lib.rs:1004`) → `failureText` (`rp_ffi.swift:5297`); `psn_consoles` (`remote.rs:117`) → `psnConsoles`; `pair_console_psn` (`pairing.rs:202`) → `pairConsolePsn`; `last_panic` (`crates/rp-ffi/src/crash.rs:26`) → `lastPanic`; `clamp_sweep_subnets` (`crates/rp-ffi/src/discovery.rs:53`) → `clampSweepSubnets`. Each present exactly once as a `func` in `rp_ffi.swift`.
- **CONFIRMED (Swift→Rust shape).** `EngineConfig` in Swift (`rp_ffi.swift:1850`: `host`, `registKey`, `rpKey`, `picture: EnginePicture`, `microphone`, `smootherMotion`, `sharperPicture` with `= false` defaults) matches Rust (`lib.rs:53-70`) — no `hdr` bool, no passcode string. `EnginePicture` Swift (`rp_ffi.swift:2124`) matches Rust (`lib.rs:39`: height/fps/codec/high_quality/bitrate_kbps). `PsnLinkedConsole.isPs5` present in Swift (`rp_ffi.swift:2605`).
- **Kotlin bindings CONFIRMED but untracked.** `rp_ffi.kt` lives only under `apps/android/app/build/generated/uniffi/...` (gitignored build artifact, regenerated at build; not part of the diff). Spot-checks there match Rust signatures: `pictureFor` (:7027), `failureText` (:6930), `buttonBit` (:6868), `SessionSummary` (:3278), `EnginePicture` (:3802).

## (c) Stale leftovers

1. **WRONG (comments-pass claim partially incorrect).** `docs/protocol/regist.md:344` still reads "Implemented, PS5 only." — contradicting the corrected sentence at `regist.md:348` ("this path serves a PS4 as well as a PS5"). The comments pass fixed the second sentence but not the section's first line.
2. **STALE.** `docs/video-loss-concealment.md:9` cites `crates/rp-proto/src/hevc.rs` and `crates/rp-proto/src/frame.rs`; neither exists after the regroup (files are `crates/rp-proto/src/media/hevc.rs` and `crates/rp-proto/src/media/frame.rs`). This file is touched in the diff but its paths were not updated.
3. **STALE.** `apps/android/app/src/main/kotlin/dev/couchjet/android/StreamActivity.kt:202` comment says "(SessionSummary.kt)" — that file was deleted in wave 3 (now the generated FFI `SessionSummary`, imported at `StreamActivity.kt:88`).

Checked and not stale: no `EngineConfig` hdr/passcode-String shapes remain in app sources (remaining `hdr: Bool`/`passcode: String` are the apps' own settings/passcode-entry APIs, e.g. `Models.swift:43`, `Engine.swift:22`); comments-pass path fixes verified present (`LANEngine.swift:6` `console/discovery.rs`, `docs/ideas.md` `media/proto.rs`, `docs/stream-design.md` `media/stream.rs` ×2, `docs/protocol/regist.md:348` `console/regist.rs`, `AGENTS.md` deslop 44→9, AppSettings.kt HDR TODO block removed). Bare historical filenames in design docs (e.g. `takion.rs` in `docs/stream-design.md:57`, `:343`) were not counted: they are shorthand in a historical design doc, not path-shaped references.

## (d) The 4 new regist_file tests

All **CONFIRMED** — each exercises the branch the log names (`crates/rp-core/src/regist_file.rs`, impl `save_new_pairing` at `:292`):

- `new_pairing_saves_in_place_when_nothing_is_paired_yet` (`:594`): clean `Saved::Keep` save in place; asserts returned path, loadable contents, and no `.regist.new` aside (`:597-600`).
- `new_pairing_kept_aside_when_already_paired` (`:607`): `Keep` clash → `AlreadyPaired`; aside is `…regist.new` and loadable with the new key `[2;16]` (`:611-614`); pre-existing file untouched (`[1;16]`, `:618`) and no `.bak` (`:619`).
- `new_pairing_kept_aside_when_saving_in_place_fails` (`:625`): `save()` fails in place (a directory where the `.regist` belongs, `:628`) → `NotSaved` with loadable aside (`:630-633`); the directory is left in place (`:637`).
- `new_pairing_reports_when_neither_way_can_keep_the_keys` (`:643`): bad MAC `"not-hex!"` → `NotSaved` with `aside` an `Err` (`:645-646`).

## (e) Behavior changes in the diff not mentioned in the log

- **None found (behavior).** Scanned app/docs hunks outside the generated bindings: changes align with logged items (handle plumbing, `line()`/`cause()` method calls, `EngineNetCheck`/`EngineTrigger` adoption, `EXTRA_PS5` threading, `SignInState` rename, lastPanic adoption including the `at == 0` → "unknown time" guard at `Diagnostics.kt` panicText).
- One docs-only hunk in range renames `Tuning::idr_wait_on_loss` → `MediaKnobs::idr_wait_on_loss` (in `Tuning::media`) in the docs; not enumerated in the comments-pass log entry. No behavior attached.
- DropStrategy closure in the tests-pass log: variant deletion is in commit `1120d19` (in `8077a09..HEAD`); the named `reorder_queue_16` test is outside this diff's file scope and was not inspected.

VERDICT: 3 findings
