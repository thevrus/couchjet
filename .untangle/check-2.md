# check-2: rp-core / rp-cli / rp-psn / rp-ffi claims vs `git diff 8077a09..HEAD`

Scope read-only; no cargo/xcode/gradle run. Accepted/logged items not re-flagged:
`rp play --width` removal and `RP_MEDIA_*=off` honoured on Apple (W2b). `--width`
checked separately below: no references remain.

## `rp play --width` residue check (accepted removal)

CONFIRMED clean: search for `--width` over crates/, apps/, docs/, site/ returns
nothing. Current usage uses `--res` (`crates/rp-cli/src/main.rs` play line:
`rp play [CONSOLE] [--fps 60] [--res 1080] [--bitrate-kbps N]`).

## W1c — rp-cli / rp-psn (log lines 45, 52-54; commits 62af128, 36f439f, ccd2b18, fe08a5d, cf8df5d)

- Ctrl-C ignored during PSN wait — CONFIRMED. One shared interrupt flag now feeds
  the PSN wait: `crates/rp-cli/src/psn_cmd.rs:98-101` installs `session::interrupt`
  and passes `&interrupt::HIT` to `link()`/`register_remote()`;
  `crates/rp-cli/src/psn_cmd.rs:162` passes `stop` into `account.remote(console, stop)`,
  and rp-psn's single `remote(console, stop)` is at `crates/rp-psn/src/account.rs`
  (`Remote::open(..., stop)`).
- CLI/ffi disagreed on sign-in-again errors — CONFIRMED. One predicate owns it:
  `crates/rp-psn/src/lib.rs:57` `Error::needs_sign_in()` (NotSignedIn/SignInExpired/
  Store/Status(401), recursing through `At`). CLI uses it at
  `crates/rp-cli/src/psn_cmd.rs:172` (`login_hint`); ffi uses it in
  `crates/rp-ffi/src/remote.rs` `failure()` (`e if e.needs_sign_in() => SignInNeeded`).
- Two SIGINT handlers — CONFIRMED (session side). The duplicate headless/stream
  handlers are gone; one remains at `crates/rp-cli/src/session/mod.rs:145-162`,
  used by both `session/headless.rs:56`, `session/live.rs` and `psn_cmd.rs:98`.
  Nuance: `session/passcode_prompt.rs:150` still installs its own
  SIGINT/SIGTERM/SIGHUP handler while echo is off (terminal restore); pre-existing
  design, not one of the two merged session handlers.
- Dropped interrupt-thread error — not separately verifiable from the current tree
  (the thread is gone); no `let _ = thread::spawn`-style swallow found in the new
  session driver (`session/mod.rs` `Run`). CONFIRMED as far as diff inspection goes.
- R4 psn side: `Join` (ask PS5 by id / wake primary PS4) — CONFIRMED at
  `crates/rp-psn/src/remote.rs:372-405`; STUN IO in `crates/rp-psn/src/stun_io.rs`
  (new file in diff). One atomic writer for consoles/screenshot — CONFIRMED:
  `crates/rp-cli/src/consoles.rs` `save()` now calls `rp_sys::atomic_file::write(..., Existing::Replace, 0o600)`;
  screenshot path moved the same way in the diff (fe08a5d).
- Carried-to-W2 items (Reach accepts PSN link, save_new_pairing, CLI frame deadline)
  — all landed later; see W2a/W2b/W2c below.

## W1d — Button + Console storage (log line 67; commit 654dbbf)

- `rp press` names/bits from rp-proto `Button` — CONFIRMED:
  `crates/rp-cli/src/press_cmd.rs:43-64` builds the list from `Button::Cross..Touchpad`
  and parses via `Button::from_name(name)`; `pressed()` tests use `Button::Cross.bit()` (line 192).
- Consoles `Entry` stores `Console`, disk format unchanged — CONFIRMED:
  `crates/rp-cli/src/consoles.rs:24` `pub console: Console`; load maps trailing
  ` ps4` to `Console::Ps4` else `Ps5` and save writes the same ` ps4` suffix
  (lines 76-99) — on-disk consoles record format byte-identical for existing files.
- `check_new_name` no longer imports press/screenshot (7f57c4f) — CONFIRMED:
  `consoles.rs:48` takes a `reserved: impl Fn(&str) -> bool`; `main.rs:236-238`
  `reserved_word()` supplies button/output-file checks, passed at `main.rs:176`.

## W2a — Reach, PS4-over-PSN target, ctrl send failure (log lines 69-73; commits 5d9b259, 1ea19a2, 1562ef9)

- PS4 over PSN treated as PS5 / PSN never set console model — CONFIRMED:
  `crates/rp-core/src/engine/reach/psn.rs:100-104` `RemoteLink::console()` derives
  `Console` from `rp_psn::Platform` (Ps4→Ps4, Ps5→Ps5); registration uses
  `link.console().newest_target()` (line 224) instead of a hard-coded Ps5 target.
  `RemoteLink::new(session, first)` (line 91) is what CLI (`psn_cmd.rs` `link()`)
  and ffi hand over — no field copying left.
- One ctrl round; send failure no longer silent — CONFIRMED:
  `crates/rp-core/src/engine/ctrl_io.rs` `round()` flushes (sends) before the read
  and maps write failures to `RoundError::Send` (propagated with `?`), and logs
  `[ms] ctrl ...` for every event except heartbeats — matching log lines 72
  (unified log lines, login heartbeats not logged, queued cmds sent before read).
- No-restart rule answered by `Reach::can_restart` alone — CONFIRMED:
  `crates/rp-core/src/engine/reach.rs:41` trait method; PSN impl at
  `reach/psn.rs:149`, LAN at `reach/lan.rs:77`.

## W2b — Fail::end, Height table, deadline default (log lines 75-80; commits dac8a97, 495d575, 415b7be)

- One Fail→SessionError mapping (`Fail::end`) replacing four hand mappings —
  CONFIRMED: `crates/rp-core/src/engine.rs:112-120` (`Fail::NoVideo => Other("no video from the console")`,
  `Fail::Passcode => PasscodeNotEntered`); callers use `r.or_else(Fail::end)` (line 470).
  NoVideo text claim CONFIRMED at engine.rs:117.
- Four height sets → `Height::ALL` — CONFIRMED: `crates/rp-core/src/engine/quality.rs:38`
  `ALL = [360,540,720,1080,1440,2160]`, `TryFrom<u32>` rejects others with `BadHeight` (lines 99-103).
  ffi `start` and `change_picture` both go through it
  (`crates/rp-ffi/src/lib.rs:528`, `:878`), so the start-vs-change_picture disagreement is gone.
- Width override only applied to first attempt — CONFIRMED fixed structurally:
  width now derives from `Height::width()` (quality.rs:123 test iterates ALL heights)
  and CLI `Tuning.width` is gone from the new `session/live.rs` options (height is `Height`).
- CLI deadline bypassed rp-core default — CONFIRMED fixed: old
  `o.deadline_us.get_or_insert(2 * SECOND_US / fps)` deleted in the stream_cmd diff;
  `session/live.rs` leaves `deadline_us: None` unless `--deadline-ms` given, so the
  core default applies. Bitrate default 30 Mbps kept as ruled: `live.rs` `bitrate_kbps: 30_000`.
- Passcode text = policy one — CONFIRMED via the new typed variant (see Wave 3).

## W2c — state owners, atomic regist save, name matching, save policy (log lines 81-86; commits 44ad716, b8f92a4, c52466d, 0d94ac0)

- Regist tmp followed a planted symlink → random create-new — CONFIRMED:
  `crates/rp-core/src/regist_file.rs:248,270` use `rp_sys::atomic_file::stage(...)`
  (stage-then-put); consoles save uses the same writer (see W1c).
- Target written via Debug → `target_text` — CONFIRMED: `regist_file.rs:97-99`
  `target_text()` maps each `Target` to its file text (`Ps5_1` etc., table at lines 90-95);
  `to_text()` uses it at line 232. Note the text values are the same strings Debug
  produced, so existing `.regist` files still parse — no on-disk format break.
- `save_new_pairing` one policy + side file instead of dropping keys — CONFIRMED:
  `regist_file.rs:292-300`: clash under `Saved::Keep` → `AlreadyPaired { aside: save_aside }`;
  in-place save failure → `NotSaved { error, aside }`. CLI consumes both arms at
  `crates/rp-cli/src/psn_cmd.rs` `save_pairing()` and prints the aside path/instructions.
  Branch tests claimed in log line 101 exist: `regist_file.rs:597,610,629,645`
  (clean Keep, clash→aside `.regist.new` loadable, Replace, bad MAC→NotSaved with aside Err).
- `config_dir` defined once in rp-core — CONFIRMED: `regist_file.rs:107-118`;
  CLI's copy deleted (`consoles.rs` `config_dir()` delegates to `rp_core::config_dir()`).
- Name matching folds accents/curly apostrophe — CONFIRMED at the time (0d94ac0 in
  rp-core), then moved in W4 (below).
- Stop flag reads SeqCst — CONFIRMED: `crates/rp-core/src/state.rs:61,76,82,169,251-262`.
- `rp regist` prints `to_text()` — CONFIRMED: `crates/rp-cli/src/main.rs:271`.
- State owners (`Lifecycle`/`MicLine`/`InputLine`/`Visibility`) — CONFIRMED present:
  `state.rs:162` Lifecycle, `:187` Visibility, used from engine.rs.
- Carried item "rp-psn playable name match ASCII-only" — resolved in W4 (below), as logged.

## W4 — same_console_name to rp-proto; rp_sys::lock sweep (log lines 88-90; commits 947781 (947781? e947781), 65f27c2)

- `same_console_name` in rp-proto, rp-psn playable uses it, rp-core re-export removed —
  CONFIRMED: `crates/rp-psn/src/devices.rs:69` `rp_proto::discovery::same_console_name(&c.name, name)`;
  `crates/rp-core/src/regist_file.rs:6` imports it from rp-proto; no re-export in
  `crates/rp-core/src/lib.rs` (grep: only `target_text`/`config_dir` re-exported from regist_file, line 47).
- Every poison-tolerant lock via `rp_sys::lock` — PARTIALLY WRONG / leftover (Finding 1):
  CLI (`stream_cmd.rs:57,99,153`, `session/mod.rs:74`, `passcode_prompt.rs:172,209`)
  and ffi pending/pad (`rp-ffi/src/lib.rs:342,356,508`) and summary (`summary.rs:182-207`)
  do use it. But `crates/rp-ffi/src/crash.rs:104,114` still does `SEEN.lock().unwrap()`
  (new Wave-3 code), and `crates/rp-ffi/src/remote.rs:273` hand-rolls try_lock poison
  recovery in `opening()` instead of the shared helper.

## Wave 3 — rp-core / rp-psn (log lines 93-95; commits 08f1cf3, ac3a9f7)

- `SessionError::PasscodeNotEntered`, Display keeps old sentence — CONFIRMED:
  `crates/rp-core/src/lib.rs:161,173`; `Fail::Passcode` ends with it (engine.rs:120);
  policy test at `engine/policy.rs:374`.
- `POOR_LOSS_PCT` pub — CONFIRMED: `crates/rp-core/src/netcheck.rs:56`, re-exported
  `lib.rs:48`, used by ffi `summary.rs:43`.
- Token blob keeps online_id, v1 optional key, old saves read back None — CONFIRMED:
  `crates/rp-psn/src/account.rs:29,56,62-63` (write only when present), `:76` (read
  tolerates absence/empty), `:89-91` (filled at exchange). Blob `v` stays 1 — format
  is backward compatible both ways. Test at account.rs:493-500, 750-762.
- `saved_account()` with no network — CONFIRMED: `account.rs:150-156` (store load only).
- Refresh landing after sign-out not saved back — CONFIRMED: `account.rs:300-315`
  `refresh_with` re-checks `store.load()?.is_some()` before saving, still returns tokens.
- One `sign_in` (sign_in_as merged) — CONFIRMED: `account.rs:133-140` returns
  `(SignedIn, Result<(), Error>)`; CLI propagates kept-error at `psn_cmd.rs:23-26`,
  ffi maps to `kept: kept.is_ok()` at `crates/rp-ffi/src/pairing.rs:54-58`.

## Wave 3 — rp-ffi surface (log line 95; commits ac3a9f7, 55ec99e, d2b0e7e, 051b684, 69e50e4, c3cdb15)

- `EnginePicture` + `EngineCodec` (hdr bool gone) in both configs — CONFIRMED:
  `crates/rp-ffi/src/lib.rs:29-57,75`; `codec_of()` at :892-896 maps all three codecs.
- `smoother_motion`/`sharper_picture` config fields (Android JNI statics deleted,
  Apple ignores) — CONFIRMED in configs; Swift passes `smootherMotion: false, sharperPicture: false`
  (`apps/apple/Sources/Engine/RustEngine.swift:79,92`), Kotlin threads settings values
  (`StreamActivity.kt:722-742`). No `set_picture_in_picture_renderer`-style JNI setter
  remains for these (only the PiP renderer registration at lib.rs:612).
- `picture_for`/`picture_heights` ladder + HDR gate — CONFIRMED: `lib.rs:978,989-994`
  (caps at 1080, HDR only when want+screen+PS5, sharpest→high_quality); tests :1457-1467.
  Swift caller: `StreamView.swift:901-903`; Kotlin: `AppSettings.picture` via injected chooser (per log).
- `failure_text` wording + typed NotLinked/PasscodeNotEntered — CONFIRMED: `lib.rs:1004-1033`,
  `EngineFailure::NotLinked` at :197/:1033; pairing maps it typed at
  `crates/rp-ffi/src/pairing.rs:165` (`EngineFailure::NotLinked => Self::NotLinked`),
  and PSN pick maps `NotPlayable::NotLinked => EngineFailure::NotLinked` (`remote.rs:256`).
  No prefix-matching on message text remains in these paths.
- `connection_status`/`link_label`/`net_notice`/`video_format_summary` — CONFIRMED:
  `lib.rs:1047-1090`, tests :1521-1547. Kotlin notice suffix now Rust's "Light" (log line 97)
  consistent with `net_notice` appending `. Or set Picture to Light.` at :1074ff.
- `EngineButton`/`button_bit`, touchpad max — CONFIRMED: `lib.rs:1098-1150`;
  every-button test :1485-1508 asserts bit equality with rp-proto for all 18.
  Swift uses `buttonBit(button:)` (`Controllers.swift:428-443`) — signature matches generated
  binding `buttonBit(button: EngineButton) -> UInt32`.
- `same_console_name`/`config_dir`/`manual_console_id`/`internet_only_id` — CONFIRMED:
  `lib.rs:1157-1184`; digest known-answer test :1513-1516 (`psn-ba7816bf8f01cfea` for "abc",
  `manual-192.168.1.20`) — psn- digest unchanged as claimed. `console_touchpad_max` at :1149.
- `clamp_sweep_subnets` — CONFIRMED via generated bindings `clampSweepSubnets` present in
  both app generated files (Swift `rp_ffi.swift:5473`) and commit c3cdb15 (`Subset::parse_clamped`
  in rp-proto + ffi dedupe + rp-net 4096 cap); LANEngine now only formats interfaces for it.
- `is_tunnel_interface` — CONFIRMED: `lib.rs:1171-1172` re-exporting rp-net's; Swift generated at :5324.
- `SessionSummary` object — CONFIRMED: `crates/rp-ffi/src/summary.rs:169-207`
  (`new/add_stats/restarted/measured/line/cause/is_worth_showing`), fed `EngineStats`/`EngineNetCheck`.
  App copies deleted: `apps/apple/Sources/App/SessionSummary.swift` and
  `apps/android/.../SessionSummary.kt` do not exist in the tree.
- Typed `BadHeight`/`BadPasscode`/`PasscodeNotAsked` — CONFIRMED: `lib.rs:309-315`;
  produced at :528, :878 (BadHeight) and :543-546 (passcode); start-path test :1228.
- `EngineStats` From + field-count test + upscale decoded — CONFIRMED: `From<SessionStats>`
  at `lib.rs:819-838`, field test :1298; `decode_upscale` :851-860 with tests :1551-1560,
  `upscale_now()` Android-only (:844-845) vs None off Android (:861), matching commit bc28128.
  Packed JNI `upscaleStatus` poll gone (commit 69e50e4); upscale arrives via `EngineStats.upscale` (:113-115).
- `last_panic`/`PanicRecord` owning crash format — CONFIRMED: `crates/rp-ffi/src/crash.rs:14-28,51`;
  Swift caller via `lastPanic()` (`LastCrash.swift:38`). `at=0` "unknown time" noted in log.
- `psn_account`/`psn_sign_out` — CONFIRMED with a caveat (Finding 2): `remote.rs:135-148`.
- `psn_consoles` is_ps5 + main-PS4 `ps4-main` last entry — CONFIRMED: `remote.rs:31,36,124-127`;
  `link()`/`pair_console_psn` special-case it (`pairing.rs:202-211` comment + pick bypass).
  Swift mock/routing uses `isPs5` (`Engine.swift:117`, `Library.swift:210`).
- `PsnError` kept for psn_consoles (SignInNeeded/Unavailable) — CONFIRMED: `remote.rs:117-127,143-148`.

## Leftover duplicates claimed removed

- App hand copies of EngineStats/NetCheck/TriggerEffect/SessionSummary: deleted as claimed
  (files absent above; Swift `Models.swift:46` mention of `NetCheck` is only a doc comment).
  `EngineEvent::NetCheck` in ffi (`lib.rs:777`) is the generated event wrapping
  `EngineNetCheck`, not a hand copy — the claimed deletions hold.
- `app_window.rs` (CLI) deleted (252 lines), objc2 deps dropped from `crates/rp-cli/Cargo.toml`;
  play uses rp-media's window (`session/live.rs` `Window::open`). No second play window in rp-cli.
- Height sets in cli/ffi: none left outside `rp-core` quality.rs (ffi computes via `Height::try_from`).
- Leftover found: crash.rs unwrap locks and remote.rs hand-rolled try_lock (Finding 1).

## Unlogged behaviour changes

1. CLI `rp psn login` failure wording changed: previously a store failure surfaced raw
   plus the single-use-code hint; now `crates/rp-cli/src/psn_cmd.rs:23-26` prints
   "Signed in, but the sign-in could not be saved: {e}". Exit code path unchanged (error).
   Not mentioned in log.md.
2. `--json` usage-error text is now generated from `JSON_COMMANDS`
   (`crates/rp-cli/src/main.rs:139-141`) instead of a fixed string. Same exit code 2.
   Not mentioned in log.md (dispatch rewrite cf8df5d is logged, wording is not).
3. `rp stream --res 540` is now accepted (Height table); the old match arm lacked 540
   even though its own error text listed it. Covered in spirit by W2b's Height
   unification, but the stream `--res` value set change itself is not spelled out.
4. `rp rest` exit code: log line 56 rules it kept at 1 though help says 3 — verified
   still 1 (`main.rs:94` documents 3; `rest_cmd` errors go through `Fail::from` code 1).
   Already flagged to user in log; not re-raised as a finding.

No unlogged change found to: consoles file format, `.regist` target text values,
PSN token blob version/keys (only additive optional `online_id`), CLI exit codes
(0/1/2/3 scheme at `main.rs:94` unchanged), or `--json` payloads for consoles.

## Suspected defects

1. **W4 lock claim incomplete (leftover).** `crates/rp-ffi/src/crash.rs:104,114` uses
   `SEEN.lock().unwrap()` — a poisoned SEEN mutex would panic, including from the
   panic-describe path itself — instead of `rp_sys::lock` as every other site now does.
   `crates/rp-ffi/src/remote.rs:273` (`opening()`) also hand-rolls poison recovery
   rather than calling the shared helper. Behaviour is not obviously broken today
   (SEEN is only written by the hook), but the log's "every hand-rolled
   poison-tolerant lock now calls rp_sys::lock" does not hold for rp-ffi.
2. **`psn_account()` swallows store errors.** `crates/rp-ffi/src/remote.rs:136`:
   `account().saved_account().ok().flatten()?` — a Keychain read failure is
   indistinguishable from signed-out, so the apps fall back to their UserDefaults/prefs
   copy (Apple `Pairing.swift:53,65`) or the no-sign-in state with no signal that the
   store itself failed. New in Wave 3; doc comment says only "None when no sign-in is kept".
3. Minor: `crates/rp-ffi/src/lib.rs:453` `push_mic_pcm` silently drops samples when the
   mic mutex is poisoned (`let Ok(..) else { return }`) — same style as Finding 1,
   pre-existing pattern, noted only for consistency.

No FFI signature mismatches found between rp-ffi exports and Swift/Kotlin callers
spot-checked (pictureFor, failureText, buttonBit, psnAccount/psnSignOut, lastPanic,
clampSweepSubnets, isTunnelInterface, manualConsoleId/internetOnlyId, configDir,
sameConsoleName all present in generated bindings with matching shapes).
No dropped error handling found in the pairing-save path (aside errors are surfaced
in both CLI and ffi messages), and no changed CLI defaults beyond the logged ones
(1080p/30fps headless preset, 30 Mbps bitrate default retained).

VERDICT: 2 findings
