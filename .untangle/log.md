# Untangle decision log

Problems and per-area fixes, with file:line evidence: problems-1..6.md (1 rp-proto, 2 rp-core/rp-net, 3 rp-media/rp-audio,
4 rp-cli/rp-psn, 5 rp-ffi/apple, 6 android). "p2.F3" means problems-2.md fix F3, including every problem listed under it.
Each root fix below solves the per-area fixes nested beneath it.

## Root fixes

- R1. One console type answers every PS4/PS5 question. `Target` becomes the only generation value (model plus firmware), with methods for the takion/input/mic versions, request paths, rp version and keys. `discovery::Host::console()` returns it, bools and numeric-order comparisons go away, and the PSN path learns it from rp-psn.
  - p1.F1, p2.F1 (PSN hard-codes Ps5_1), p4.F10, p6.F6
- R2. One codec type, in rp-proto, used by rp-core, rp-media, rp-ffi.
  - p1.F6, p2.F5, p3.F8
- R3. rp-proto owns the wire: the packet layout in packet.rs only, named DATA channels and flags, one HTTP/C-number parser, ctrl framing, and IO conventions kept out of the sans-IO crate.
  - p1.F2, p1.F3, p1.F4, p1.F5, p2.F10
- R4. The reach path is chosen once. `Reach` (LAN, PSN) is one trait in rp-core, with shared session-init, ctrl-config and a single ctrl loop. rp-psn hands back a ready link and owns its error classes, its console pick and STUN.
  - p2.F1, p4.F3, p4.F4, p6.F4
- R5. Failures are typed end to end: one `Fail -> SessionError` mapping owned by `Fail`, typed errors over FFI, and the wording in Rust. Apps never match on text.
  - p2.F2, p5.F2, p6.F1 (wording part), p4.F3 (error classes)
- R6. One picture/quality table in rp-core (heights, widths, bitrates, the step-down ladder), plus validation and defaults owned by rp-core. rp-cli and rp-ffi and the apps stop re-deriving them.
  - p2.F3, p4.F2, p5.F3
- R7. One typed media settings value, parsed once (env and debug.rp.* overrides), carried in config rather than globals.
  - p2.F4, p3.F3, p5.F8, p6.F3
- R8. rp-media internals: a counter table per sink, a codec-neutral decode module, one framegen driver, one Android output loop, one audio device sink, and haptics apart from audio. The public surface is narrowed.
  - p3.F1, p3.F2, p3.F4, p3.F5, p3.F6, p3.F7, p3.F9
- R9. Session state owners replace the `Inner` pub fields (Lifecycle, MicLine, InputLine, per GLOSSARY).
  - p2.F7
- R10. Network facts (VPN, wired, subnet) have one owner, and the platform helpers are shared with rp-media.
  - p2.F8, p2.F9, p5.F9
- R11. The console library has one owner in Rust: pairing returns a RegistFile whose format owns the target encoding, name matching and ids live in one Rust fn, the config dir and pairing layout are defined once, one atomic writer, and one save policy.
  - p2.F6, p4.F5, p4.F6, p4.F7, p5.F4, p5.F7, p6.F5
- R12. rp-cli has one headless session driver, uses rp-media's window, and drops its help and button-name copies.
  - p4.F1, p4.F8, p4.F9
- R13. Session presentation lives in rp-ffi: SessionSummary and the verdict and failure wording.
  - p5.F5, p6.F1
- R14. The controller vocabulary (button bits, remap model, chords) is defined in rp-proto and exported over FFI.
  - p1.F7, p5.F6, p6.F2
- R15. Apps use FFI types and a session handle directly, not hand copies of the engine API. The crash file format is owned by Rust, and sign-in state has one owner.
  - p5.F1, p6.F7, p6.F8
- R16. Shrink the public surfaces (rp-proto wide-directory, shallow modules).
  - p1.F8, p3.F9

## Waves (each worker in its own worktree branched off refactor/untangle, merged back after gates)
1. W1a rp-proto: R1 (proto side + callers compile), R2 (proto side), R3, R14 (proto side), R16 (proto).
   W1b rp-media/rp-audio: R8 (no FFI shape change).
   W1c rp-cli/rp-psn: R12, the R4 psn side (error classes, STUN, link), R11 atomic writer.
2. W2 rp-core: R4, R5 (Rust side), R6, R7 (Rust side), R9, R10, R11 (Rust side), R1/R2 consumer side.
3. W3 rp-ffi + apps: R13, R14, R15, R5/R6/R7/R11 app side. BLOCKED on the uncommitted apps/apple work in the main checkout (asked the user).
4. Comments, then tests. Then check subagents (step 5), repeating until clean.

## Rulings
(rejected or deferred findings, one line each, with the reason)
- W1c merged (rp-cli/rp-psn). Bugs fixed: Ctrl-C ignored during PSN wait; CLI/ffi disagreed on sign-in-again errors; two SIGINT handlers; dropped interrupt-thread error.
  Carried to W2 (rp-core): Reach accepts the PSN link (rp-cli psn_cmd::link, rp-ffi link_to stop copying fields); RegistFile::save_new_pairing used by rp-cli save_pairing and rp-ffi register_and_save; CLI's own default frame deadline in session/live.rs (p4.F2).
  Carried to rp-media: window::run_app gets a done/quit poll, then delete rp-cli session/app_window.rs (p4.F8).
  Product decision: PsnConsole::main_ps4 has no caller outside tests (PS4 internet play unreachable) — ask user.
  Ruling: `rp rest` exit code kept at 1 (help says 3): behaviour preserved, flag to user.
- W1a merged (rp-proto). Bugs fixed: RP-Application-Reason took last duplicate header (others first); reason code truncated in regist vs saturated in session; mic header ignored AV version; invalid Takion version failed only at runtime.
  Behaviour changes: parsers accept bare CR/LF; non-UTF8 header value = missing; `Key: \r` now an error; pair.rs sends regist request in one TCP write (unchecked on a console — LIVE CHECK NEEDED).
  Carried: rp-media drop own Codec (rp-core to_media goes); rp-core Inner::ps4 -> Console; rp-cli press_cmd BUTTONS table -> rp_proto Button::from_name/bit; named_cmd ps4:bool -> Console; rp-ffi/apps export Button + Console::touchpad_max (W3).
  Deferred: rp-proto wide-directory regroup (after W2); DropStrategy::Begin (tests wave); init_rpcrypt wrapper, dead Takion::send_feedback_*, enable_keyboard (cleanup pass).
  Merged tree: 900 passed, 0 failed, 12 ignored; clippy clean.
- W1b merged (rp-media/rp-audio). Bugs fixed: SinkStats::since silently carried totals for unlisted fields; Apple vs Windows/Android drop sums differed; AAudio->cpal fallback silent (now counted); NotMade counts index by hand-kept order; real_drop docs.
  Behaviour/log changes: debug framegen lines reworded; audio line gains fallbacks=N only when N>0; Android cpal device looked up at sink build.
  UNVERIFIED: windows target not installed — windows/decode.rs, present.rs edits reviewed by diff only. Apple never calls pace::fits (VT enforces).
  Carried: rp-core Inner now has haptics: HapticsControl; SinkStats Apple-only fields (needs rp-core/ffi/apps); F3 settings + F8 codec -> W2.
- Wave 1 merged: 903 passed/0 failed/12 ignored, clippy clean, deslop ok with 10 allowed (from 44). Shared::muted kept (AGENTS.md).
- W1d merged: press_cmd uses rp_proto Button; consoles Entry stores Console (disk format and --json unchanged).
  Ruling (p4.F8, deferred to cleanup): rp-cli session/app_window.rs is the real play window (full screen, 16:9, drawable tracking, Cmd+Q -> quit flag, done timer); rp-media apple/window.rs serves only examples/play_clip.rs. Fix = move the CLI window into rp-media as THE window and have play_clip use it; not a done-poll bolt-on.
- W2a merged (rp-core R4 + R1/R2 consumers). Bugs fixed: PS4 over PSN treated as PS5 (target, codec, registration, Session::console); PSN path never set console model; rp-ctrl send failure was silent.
  Ruling: rp-core -> rp-psn dependency accepted (rp-psn 11 commits since Oct vs rp-core 58: depends on less volatile).
  Ruling: PSN busy retry stays 0 (behaviour unknown in the 10-14 s refusal window).
  Behaviour/log: ctrl log lines unified "[ms] ctrl ..."; login no longer logs heartbeats; rp-ctrl sends queued cmds before its 20 ms read.
  Carried to W2b: R5 hand Fail->SessionError in reach::psn::one_attempt_end, session() find-error mapping, register_remote; R6 Tuning::width + height>1080 in stream(); R9 ConsoleCell fold into Lifecycle; probe.rs PSN_FIRST_ANSWER_CAP/run_on -> reach/psn.rs.
  Merged tree: 903/0/12, clippy clean, deslop ok.
- W2b merged (R5 Fail::end, R6 Height table + PasscodeError, R7 MediaKnobs + rp_media::overrides). Bugs fixed: FFI start refused 2160/360 while change_picture took 2160 and CLI took any height (4 height sets -> Height::ALL); bitrate preset and step-down ladder had to agree by hand; width override only applied to first attempt; CLI deadline bypassed rp-core default.
  Behaviour: `rp play --width` removed (unused anywhere; width = height*16/9); --height limited to 360/540/720/1080/1440/2160; RP_MEDIA_FRAMEGEN/UPSCALE=off now honoured on Apple (matches the doc comment in apple/present.rs); every RP_MEDIA_* has a debug.rp.* on Android; NoVideo text "no video from the console"; Passcode text = the policy one.
  Kept: rp-cli --bitrate default 30 Mbps (not per-height) to keep behaviour.
  Carried to W3 (ffi/apps): export Height/picture_for; typed PasscodeError/BadHeight over FFI; EngineConfig codec instead of hdr bool; Overrides into sinks as config; Apple CALayer flags + Android JNI statics -> typed setter.
  Carried to cleanup: SECOND_US x3 (engine.rs, stream/mod.rs, stream/loss_watch.rs); stream no_video_us two meanings.
  Merged tree 911/0/12, clippy clean, deslop ok.
- W2c merged (R9 state.rs owners; R10 rp-net path.rs + new rp-sys crate (qos, lock, atomic_file); R11 RegistFile::save_new_pairing, config_dir, same_console_name, target_text; wake_credential in rp-proto; SECOND_US once).
  Bugs fixed: Windows on_physical_lan always false -> never woke (cfg-only, NOT COMPILED); regist tmp file followed planted symlink (now random create-new); target written via Debug; Rust name matching stricter than apps; pair_console dropped keys on save failure (now side file).
  Behaviour: `rp regist` prints to_text() (single spaces); name lookup folds accents/curly apostrophe; stop flag reads SeqCst.
  New dep: unicode-normalization in rp-core (CI checks advisories only).
  Carried to W3: export config_dir, same_console_name, internet_only_id/manual_id, subnets/path_to, target_text; apps drop sameName/~/.config/rp/localSubnets/VPN.swift. rp-psn playable name match ASCII-only (needs matcher lower). Tests wave: side-file-on-failure branch lost its test.
  Ownership: rp-sys owner undecided (AGENTS.md crate list).
- W4 merged (deferred Rust cleanup, finished after the rate-limit cut-off: step 3 verified and committed as found, steps 4-5 done in the resumed session).
  Step 3: same_console_name moves rp-core -> rp-proto::discovery (unicode-normalization dep follows); rp-psn playable uses it (name match no longer ASCII-only). rp-core's re-export removed.
  Step 4: every hand-rolled poison-tolerant lock now calls rp_sys::lock (rp-cli x6, rp-ffi x3 + new rp-sys dep, rp-media latency/android-framegen/windows-mailbox; latency's and mailbox's own lock() methods deleted). Condvar waits keep their own handling; rp-proto takion lock_local stays so the sans-IO crate gains no platform dependency.
  Step 5: rp-proto files grouped console/ control/ media/ keys/ pad/ via #[path] in lib.rs — module tree and all rp_proto::<module> paths unchanged (folder modules were tried first and rejected: they renamed every path, broke deslop allow matches, and tripped shallow-module/module-cycle). wide-directory allow entry removed; takion long-file entry repointed to media/takion.rs; session doc link fixed to crate::rpcrypt::RpCrypt::init_auth (broken since W4 step 2).
  Merged tree: HARNESS_GATES: PASS (test,lint,typecheck,build,swifttest); deslop ok.
- Wave 3 DONE (rp-ffi + both apps; user approved editing apps/apple in the untangle worktree and wiring PS4-over-internet into the apps).
  rp-core: SessionError::PasscodeNotEntered (Fail::Passcode ends with it; Display keeps the old sentence); POOR_LOSS_PCT pub for the summary.
  rp-psn: online_id kept in the token blob (v1, optional key; old saves read back None); Account::saved_account() with no network; refresh_with does not save back over a sign-out (store cleared under it reads None at save time).
  rp-ffi: EnginePicture + EngineCodec (hdr bool gone) in both configs; smoother_motion/sharper_picture config fields (Android JNI statics deleted, Apple ignores); pictureFor/pictureHeights; failureText (Swift wording incl. per-model paths, curly apostrophes, passcode/not-linked now typed EngineFailure cases); connectionStatus/linkLabel/netNotice/videoFormatSummary; EngineButton+buttonBit; consoleTouchpadMax; sameConsoleName; configDir; manualConsoleId/internetOnlyId (psn- digest unchanged, known-answer test); clampSweepSubnets (rp-proto Subnet::parse_clamped, rp-net 4096 cap); isTunnelInterface; SessionSummary object (summary.rs, Swift/Kotlin logic + shared POOR_LOSS_PCT); typed BadHeight/BadPasscode/PasscodeNotAsked; EngineStats From<SessionStats> + field test + upscale decoded (decode_upscale, Android-only via EngineStats.upscale); lastPanic/PanicRecord; psnAccount/psnSignOut; PsnLinkedConsole.isPs5 + main-PS4 entry id ps4-main in psn_consoles, link() and pairConsolePsn special-case it (register_remote over PSN for a PS4 still unverified live, noted in psn_consoles doc; failure wording per model flows through failureText). PsnError kept for psn_consoles (2 cases sourced from failure()); pairing From<EngineFailure> gained NotLinked.
  Swift: generated EngineStats/EngineNetCheck/EngineTrigger in SessionEvent (StreamStats/NetCheck/TriggerEffect mirrors + mappings deleted; small EngineStats extension for fps/receiveMs/displayMs); SessionSummary.swift + tests deleted for the FFI object; SessionHandle protocol (connect returns handle+stream; LANEngine RunnerSlot fills when runner starts; Known runner map gone; StreamSession holds handle, dropped console/library params); StreamView options via pictureFor; buttons via buttonBit; sameName/manualID/internetOnlyID delegate to FFI; keysDirectory macOS via configDir(); LastCrash via lastPanic (at=0 now "unknown time"); VPN via isTunnelInterface names; Account identity: Pairing falls back to psnAccount() until forgotten in-app (Keychain left for rp, deliberate existing choice); InternetConsole.isPs5 -> routing model ps4, mock list gains a PS4; localSubnets formats interfaces for clampSweepSubnets.
  Kotlin: same adoption (StreamStats.kt is now extensions+Readout on EngineStats; Readout/upscale from EngineStats.upscale; SessionSummary.kt+test deleted; NativeWindow JNI setters deleted; configs carry picture+smoother/sharper; AppSettings.picture -> EnginePicture via pictureFor with injectable chooser for JVM tests; failureMessage -> failureText (notice suffix now Rust's "Light", was Kotlin's own title); Pairing reads psnAccount, signOut calls psnSignOut, KeystoreTokenStore signedOut flag deleted; LastCrash via lastPanic; Library sameName/ids via FFI, route() isPs5 from account console, PsnAccount enum renamed SignInState (generated PsnAccount clash); Btn bits from generated EngineButton ordinals (buttonBit FFI call unusable in JVM unit tests, no JNA natives there); fitRows returns raw rows to cover.
  Verified: cargo test+clippy, xcode build + Swift tests, gradle compileDebugKotlin + testDebugUnitTest all pass; HARNESS_GATES: PASS.
  Not done, recorded: F4 rotation quartet (OrientationListenerNative/rotation terms absent from this tree's history -- nothing to export); F6 redactor unification (no Rust redact(secrets) exists; Rust regex lacks lookahead the app patterns use -- Swift/Kotlin redactors stay); Android config_dir (filesDir stays; HOME unset on Android); VPN/link monitors not merged into one observer (VPN answer unified via rp-net names; watchLink link-kind still type-based); touchpad grid already normalized in both apps (consoleTouchpadMax exported, unused).
- Comments pass (0457403): stale rp-proto paths after regroup (console/discovery.rs in LANEngine, media/proto.rs, media/stream.rs x2, console/regist.rs); regist.md PS5-only sentence corrected (engine asks console's newest_target, PS4 included, unverified live); rp-core-api.md SessionError +PasscodeNotEntered and change_picture now used by rp-ffi/apps; AGENTS.md deslop baseline 44 -> 9 (2026-12-16); stale HDR TODO block removed in AppSettings.kt picture().
- Tests pass (2cdeb5f): save_new_pairing branch coverage in rp-core regist_file tests (clean Keep save in place; Keep clash -> AlreadyPaired + aside .regist.new loadable, old file untouched, no .bak; save() fails in place -> NotSaved + aside loadable; bad MAC -> NotSaved with aside Err). DropStrategy::Begin deferred item closed as moot: W4 deleted the never-chosen variant (1120d19, queue always End/drop-new); reorder_queue_16 covers full-drop-new and far-jump-drop.
- Step 5 checks (.untangle/check-1..3.md): all logged bug fixes CONFIRMED in diff; no wrong cfg/dropped errors/format breaks found in host crates. Dispositions:
  - Fixed: regist.md "PS5 only" section line + engine/remote.rs path (now engine/reach/psn.rs); video-loss-concealment.md hevc/frame paths; StreamActivity comment naming deleted SessionSummary.kt; rp-net unix getifaddrs failure now None (unknown -> wake tried) matching the doc and the Windows stub (which always returns None, so W2c's Windows wake fix does hold); rp-ffi push_mic_pcm and crash test locks now rp_sys::lock (poison no longer drops mic audio forever).
  - Claim corrections (no code change): W4 lock sweep covers plain blocking locks; bounded try-lock loops stay (apple present lock_briefly, rp-ffi opening() stop-polling) and condvar waits keep their poison handling. Apple Overrides consumption traced: framegen.rs:146, present.rs:566/1595 read Overrides, so FRAMEGEN/UPSCALE=off on Apple confirmed.
  - Logged now: SessionError::RpCrypt variant removed in 1120d19 with the init_rpcrypt wrapper; http parser's unterminated-last-line/NUL rules unreachable (parse_response bounds input at the CRLFCRLF terminator, as base required); atomic_file Keep fallback (rename when no hard links) tiny race accepted — target filesystems have hard links; rp psn login save-failure wording; --json usage text generated from JSON_COMMANDS; rp stream --res accepts 540 (its old error text listed it but the match lacked it).
  - Accepted as documented: psn_account() reads a store failure as signed-out (doc comment now says so; apps show signed-out state, no keys at risk).
- Final tree (5194ee3 + this log): HARNESS_GATES: PASS (test,lint,typecheck,build,swifttest); gradle :app:compileDebugKotlin + :app:testDebugUnitTest BUILD SUCCESSFUL.
