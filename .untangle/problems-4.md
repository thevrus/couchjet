# Problems, area 4: rp-cli, rp-psn (rp-mic, rp-bench not read, see end)

Read in full: rp-cli main.rs, args.rs, consoles.rs, named_cmd.rs, status_cmd.rs, rest_cmd.rs, play_cmd.rs, headless.rs, stream_cmd.rs, psn_cmd.rs, press_cmd.rs, screenshot_cmd.rs, passcode_prompt.rs, hevc_refs.rs (analysis half). rp-psn lib.rs, http.rs, store.rs, account.rs (non-test), remote.rs (non-test), devices.rs, nat.rs (non-test), psn_api.rs (non-test). Skimmed: app_window.rs, holepunch.rs (outline only), hevc_refs/tests.rs (names). Compared against rp-ffi remote.rs, pairing.rs, lib.rs Picture, nat.rs; rp-core engine.rs, lib.rs, passcode.rs; rp-media apple/window.rs; apps/apple Pairing.swift.

## Fixes

### F1. One headless-session driver in rp-cli (`session.rs`): open, wait for Streaming, passcode, interrupt, stop-and-drain
rp-cli runs the same "start a session, pump events, answer the passcode, handle Ended/Disconnected, stop and drain" loop four times. Proposed: one `cli_session::Run` with `open(target, Profile) -> Run`, `wait_streaming()`, `pump(d)`, `close()`, owning the event channel, the `passcode_prompt::Prompt`, the interrupt flag and the console-state precheck. `Profile` is a named preset (Headless1080, Rest540, Live(Opts)) instead of four `SessionConfig` literals. rest, screenshot, press, stream and play become callers.
- rp-cli/src/rest_cmd.rs:74-94, headless.rs:116-132, stream_cmd.rs:170-199, headless.rs:142-161: four copies of the `recv_timeout(50ms)` + `PasscodeNeeded` + `Disconnected => "session engine went away"` loop. A new SessionEvent variant, or a change to how the passcode is answered, has to be made in all four.
- rest_cmd.rs:55-66 and headless.rs:93-104: two near-identical `SessionConfig` literals (H265, no HDR, no mic, 30 fps). Only `height` differs. A new `SessionConfig` field needs both edited.
- rest_cmd.rs:45-54 and headless.rs:86-92: two copies of "probe first, Standby or silent means do not start". `const SILENT` is the same string at rest_cmd.rs:18 and headless.rs:18.
- rest_cmd.rs:69 and headless.rs:108: two copies of `Tuning { no_audio: true, no_wake: true, .. }`.
- headless.rs:47-76 and psn_cmd.rs:191-214: two `interrupt` modules, each with its own `static HIT` and SIGINT handler. play --psn installs one and headless the other. Whichever ran `install()` last owns SIGINT. Editing one handler leaves the other silently different.
- rest_cmd.rs:21 `NullSink` is used by headless.rs:41 (non-macOS). A sink lives in a command module and another command reaches into it.
- stream_cmd.rs:6 "`parse_opts` and `drive` are shared with `rp play`": play_cmd.rs imports `stream_cmd::{parse_opts, config, config_with_keys, tuning, events, drive, CliEvents}`. Shared session plumbing sits in one command file, so changing `rp stream` risks `rp play`.
- stream_cmd.rs:42 `parse_opts(rest, dump_required: bool)` is a flag only one caller sets, with three `if` branches (105-113) to police it. stream_cmd.rs:149 `no_audio = !o.dump.is_empty()` is a hidden link: "has a dump file" stands in for "is rp stream". An empty string `dump` is the sentinel (stream_cmd.rs:44). Split into `LiveOpts` plus `DumpOpts { path }`.
- stream_cmd.rs:159 `let _ = ...send(ev)`: an event the CLI can't deliver is dropped silently (acceptable once the receiver is gone, but the reason isn't written there).
- play_cmd.rs:86 `let _ = thread::Builder::new()...spawn`: if the interrupt thread fails to spawn, Ctrl-C never reaches the session and nobody is told.

### F2. Validation and defaults live in rp-core, not re-derived in rp-cli and rp-ffi
- stream_cmd.rs:101-104 computes the frame-assembly deadline default `2 * SECOND_US / fps` itself. rp-core already does the same at rp-core/src/engine.rs:1039 with the negotiated fps (`cfg.fps.max(1)`). Because the CLI always passes `Some`, rp-core's default never applies to the CLI. A tuning change in rp-core silently skips `rp play` and `rp stream`. Fix: drop the CLI default and pass `None`.
- Picture heights are defined in four places with four different sets: stream_cmd.rs:64-72 `--res` (360..2160), rp-core/src/lib.rs:70 doc (540..1440), rp-core/src/lib.rs:295 `PICTURE_HEIGHTS` (540..2160), rp-ffi/src/lib.rs:866 `matches!(540|720|1080|1440)`. The CLI also allows any `--height` with no check. Fix: rp-core exposes `Resolution` (or `SessionConfig::validate`), and both shells parse into it.
- stream_cmd.rs:117-126 `record_path` repeats rp-core's `.rprec` check (Tuning::record doc, rp-core/src/lib.rs:221-226). The CLI's comment admits it. Two error texts for one rule.
- stream_cmd.rs:139-140 maps the `h264|h265|h265hdr` codec to `hdr` and `codec_pref`. rp-ffi Picture::config (rp-ffi/src/lib.rs:868-881) hard-codes H265 instead. The "H265Hdr implies hdr" rule is copied, not owned by rp-core. Fix: a `rp_core::Codec` choice that carries HDR, or `SessionConfig::with_codec`.
- passcode_prompt.rs:8-13 `is_passcode` and the text "The passcode is 4 digits (0-9)." are verbatim copies of rp-core/src/passcode.rs:15-19. The CLI copies the rule because `submit_passcode` returns a stringly `SessionError::Other` that can't separate "badly formed" (ask again) from "not asking" (give up). Fix: a typed `PasscodeError::{Malformed, NotAsking}` in rp-core. The CLI then drops its own check (crosses into area 2).
- named_cmd.rs:90-95 `wake_credential` is a copy of rp-core/src/engine.rs:512-516 (its own comment says so). If the derivation changes, `rp wake <name>` and the app wake different consoles. Fix: make `rp_core::wake_credential` (or `RegistFile::wake_credential()`) public and delete the CLI copy (crosses into area 2).

### F3. rp-psn hands out a ready-made link and owns its own error classes, so rp-cli and rp-ffi stop re-implementing them
- psn_cmd.rs:157-186 `link()` and rp-ffi/src/remote.rs:259-294 `link_to()` both copy six fields from `Remote::regist_secret()` and `Punched` into `rp_core::RemoteLink` and box a `punch_data` closure over `remote.punch`. A new field in RegistSecret or RemoteLink needs both edited. Fix: `rp_psn::Remote::into_link(self, first: Punched) -> LinkParts` (or a small adapter crate). rp-core keeps no PSN dependency.
- psn_cmd.rs:30-33 and 158-161 (two copies in one file) treat `NotSignedIn | SignInExpired` as "sign in again". rp-ffi/src/remote.rs `failure()` (tests at :310) treats `NotSignedIn | SignInExpired | Store(_) | Status(401)` as `SignInNeeded`. The two shells disagree on which errors mean "sign in again". Fix: `rp_psn::Error::needs_sign_in()`.
- psn_cmd.rs:163-169 (match by name, `eq_ignore_ascii_case`, check `remote_play`), rp-ffi/src/remote.rs:211-216 `pick` (by duid) and rp-ffi/src/pairing.rs:205-208 (by duid again, other error type): three "find the linked console that can play" checks. Fix: `Account::playable(&self, by: ConsoleRef) -> Result<PsnConsole, Error>`.
- psn_cmd.rs:117-138 `save_pairing` + :141-153 `refuse_existing` and rp-ffi/src/pairing.rs:236-269 `register_and_save` + `save_new` are the same policy: refuse by name before PSN, re-check by MAC after, save aside on a clash, drop the link only after saving. The CLI adds `--replace`. rp-ffi swallows the aside error (pairing.rs:267 `let _ = file.save_aside(dir)`) where the CLI reports it. Fix: `rp_core::RegistFile::save_new_pairing(dir, ReplacePolicy) -> SaveOutcome { Saved(path), KeptAside(path), Lost(err) }`. Both shells map the outcome to their own words (crosses into areas 2 and 5).
- rp-psn/src/account.rs:263-274 `remote` vs `remote_until`, and remote.rs:120-127 `open` vs `open_until`: each pair differs only in a stop flag. `remote` has one caller (rp-cli), and that caller has a stop flag (`interrupt::HIT`) it doesn't pass. So Ctrl-C during `rp psn` waits can't stop the PSN wait. Fix: one `remote(console, stop)`.
- account.rs:131-144 `sign_in` (CLI) vs `sign_in_as` (FFI) and lib.rs:201-208 `fetch_account_id` vs `fetch_signed_in`: one function per caller. `sign_in_as` turns a store error into a `bool` (`.is_ok()`, :142).

### F4. STUN and route IO in one rp-psn module; nat.rs and remote.rs both use it
- remote.rs:383 and nat.rs:64: the same "resolve the STUN host to its first IPv4" code. remote.rs:386-389 and nat.rs:99-103: the same "connect a throwaway UDP socket to learn the route's local address" code, with the same comment.
- nat.rs:16 `use crate::remote::stun_query`: the NAT check depends on the PSN-session module only for STUN IO, which adds to the account/http/remote tangle (deslop `module-cycle rp_psn::account,http,remote`).
- Fix: `stun_io.rs` with `resolve(host) -> Option<SocketAddr>`, `query(socket, server)` and `route_local(server)`. holepunch::stun keeps the wire format.
- rp-ffi/src/nat.rs:8-20 `NetworkMapping` copies `NatMapping` with renamed variants (`OneServer` becomes `Unknown`, `NoAnswer` becomes `Blocked`), plus the mapping match at :35-41. A new variant fails to compile there, which is fine, but the doc texts are kept twice. Note only.

### F5. Storage must not import commands: consoles.rs and command predicates
- consoles.rs:54 `check_new_name` calls `crate::press_cmd::is_button` and `crate::screenshot_cmd::is_out_path`, so the storage layer depends on two command modules. The same predicates drive `args::split_spec_unless` and `args::check_collision` (main.rs:121-131). Fix: one `args::Positional::classify(&str) -> {Ip, Button, OutPath, Name}`. consoles.rs takes a `reserved: impl Fn(&str) -> bool` or the rule moves to named_cmd.
- args.rs:120-123 `Resolved` drops `Entry::ps4`. Only `wake_for` (named_cmd.rs:105) reads it, so `rp use <name> ... ps4` affects wake and nothing else. `Spec::Explicit` can't express ps4 at all. The PS4 flag leaks into one command.

### F6. Config directory and pairing-file layout: one definition shared by rp-cli and the apps
- consoles.rs:142-154 uses `$XDG_CONFIG_HOME/rp`, else `~/.config/rp`. apps/apple/Sources/Engine/Pairing.swift:10 hard-codes `~/.config/rp`. With XDG_CONFIG_HOME set, `rp` and the Mac app read different pairings, while the comment at consoles.rs:142 says they match. Fix: rp-core (or rp-ffi) exposes `default_keys_dir()`, and Swift calls it on macOS (crosses into area 5).

### F7. One temp-file-then-rename writer
- consoles.rs:217-238 (`tmp_name`, create_new 0600, rename) and screenshot_cmd.rs:72-100 (same random tmp name via `RandomState`, create_new, rename or hard link) are two copies of "atomic write without following symlinks". rp-core RegistFile::save probably has a third (not checked). Fix: `rp_core::fsutil::write_new(path, bytes, Replace::{No, Yes})`.

### F8. The CLI window and the rp-media window
- rp-cli/src/app_window.rs (252 lines, its own NSApplication delegate, drawable sizing, Cmd+Q handling) duplicates rp-media/src/apple/window.rs. That module's doc says it is "for the CLI and examples", but the CLI doesn't use it. A fix to drawable sizing (Retina, display moves) has to be made twice. Fix: delete app_window.rs and use `rp_media::apple::window::{Window, run_app}`, adding a done-poll there (crosses into area 3).

### F9. Remove the help text and button-name copies
- press_cmd.rs:27 `NAMES`, the `button()` match at press_cmd.rs:49-73, `USAGE` at main.rs:40-41 and SKILL.md all list the buttons by hand. The test at press_cmd.rs:181 checks only NAMES ⊆ button(), so a new button that is missing from NAMES or USAGE passes. Fix: one `const BUTTONS: [(&str, Button)]` table, with NAMES and the usage line built from it.
- main.rs:89-90 `KNOWN` repeats the command names of the `match` in `run`. A new command left out of KNOWN gets "unknown command" instead of "wrong arguments".
- main.rs:93-94 `takes_json` and the error text at main.rs:98 both list the JSON commands by hand.
- `"screenshot needs macOS"` is checked three times: press_cmd.rs:125, screenshot_cmd.rs:134, headless.rs:165.

### F10. PS4 handling in rp-psn is scattered and unreachable
- devices.rs:41 `PsnConsole::main_ps4()` has no caller outside rp-psn tests (grep over crates and apps). So the PS4 branches at remote.rs:208-214 and 222-233, account.rs:225-240 `wake_ps4`, psn_api.rs:56-87 and http.rs:33-36 (`UserProfile`, `WakePs4`) are dead in production. http.rs:48-50 `DEVICES_URL ... platform=PS5` makes PSN list PS5s only. The PS4 rules sit in 5 files. Fix: either wire `main_ps4` into one caller, or move every PS4 rule behind one `Platform`-keyed strategy (`JoinPlan::{Start, WakePrimaryPs4}`) in remote.rs, so one file decides.

## Unattached problems
- rp-psn/src/lib.rs:105-106 `let _ = getrandom::fill(&mut bytes)`: if random fails, every sign-in gets the same duid, all zeros after the prefix. A sign-in may then be refused at the push socket (see the comment at :86-87) with no error. remote.rs:48-51 turns the same failure into an error. Pick one policy.
- rp-psn/src/psn_api.rs:27 `HTTP_TIMEOUT = 10 s`, "How long an HTTP call may take", but the ureq agent uses 20 s (lib.rs:183, http.rs:2-3). HTTP_TIMEOUT applies only to the push WebSocket (push.rs:152-163). The name and the doc are wrong, and there are two timeouts for "a PSN request".
- rp-psn/src/account.rs:147-149 `Account::signed_in()` has no caller outside tests. Dead.
- rp-psn/src/lib.rs:170 `account_id_from_user_id` and :206 `fetch_signed_in` are `pub` but have no callers outside the crate. nat.rs:61 `nat_check(socket, servers)` is `pub` but only `nat_check_default` is called from outside.
- rp-psn/src/remote.rs:120-127 `Remote::open(.., stun_servers: Option<Vec<..>>)`: a parameter only the tests set ("replaces the built-in list (tests)").
- rp-psn/src/account.rs:313-333 `impl Signal for Account` is five pass-throughs to `create_session`, `start_session`, `wake_ps4`, `send_session_message` and `leave_session`, which have no other callers besides tests. The wrapped methods could be the trait impl.
- rp-psn/src/psn_api.rs:96-102 and 136-142: JSON bodies are hand-built with `format!` and an `escape` that handles only `\` and `"` (psn_api.rs:126-128), while serde_json is already a dependency. Today only fixed-format values go in, but the escape and the template have to change together.
- rp-cli/src/hevc_refs/tests.rs:9-14, 60: the tests read fixtures from `../rp-media/testdata` and `../rp-proto/testdata`. Moving those files breaks rp-cli tests, a hidden cross-crate link. hevc_refs/tests.rs:1-5 also says these tests guard rp-proto's hevc reader used by rp-core's loss concealment, so tests for rp-proto live in rp-cli.
- rp-cli/src/hevc_refs.rs (491 lines plus a 555-line test file) is a developer analysis tool in the user-facing `rp` binary. It is what makes `crates/rp-cli/src/` wide (deslop wide-directory). Candidate to move into rp-bench or a `tools/` binary.
- rp-cli/src/args.rs:31-38: the doc comment "Takes every `--json` out of the arguments" sits on `plain()`, and `strip_json` has no doc.
- rp-cli/src/main.rs:182-190 `wake()` vs `wake_saved()` (main.rs:175-180): two copies of `discovery::wakeup` + "wake sent".
- rp-cli/src/main.rs:192-204 and play_cmd.rs:35, rest_cmd.rs:43, stream_cmd.rs:292: `ip.parse().map_err("bad ip")` repeated after `args::resolve` has already parsed the IP. `main.rs` passes `r.ip.to_string()` (main.rs:107, 141, 145), which the commands parse back.
- rp-cli/src/psn_cmd.rs:162 and :171 build `Account::keychain()` twice in one call.

## Special cases kept
- rest_cmd.rs:80-84: a session that ends with an error while the console reads Standby counts as "already in rest mode". The console can fall asleep between the probe and the session.
- rest_cmd.rs:95-102: poll discovery every 500 ms for 30 s. The console takes about 5 s to report standby (measured, comment at :15).
- headless.rs:187-196 stop_and_drain: wait up to 5 s so DISCONNECT goes out. Otherwise the console holds the slot (AGENTS.md busy window).
- press_cmd.rs:133-137: release all buttons and sleep `RELEASE` on error. A button must never stay held on the console.
- press_cmd.rs:20-25 SETTLE, RELEASE and DRAW sleeps: the console and the game need time to see the input. These are timing facts, but the values aren't backed by a measurement note.
- screenshot_cmd.rs:89-91: rename fallback when hard links aren't supported (exFAT). This is an OS quirk.
- screenshot_cmd.rs:98 `let _ = remove_file(tmp)`: removing a tmp file that is already gone is expected after a rename.
- consoles.rs:192-202: retry `flock` on EINTR. Required by POSIX.
- consoles.rs:236 `let _ = fs::remove_file(&tmp)`: best-effort cleanup.
- passcode_prompt.rs:198-200: keep SIG_IGN (nohup).
- account.rs:166-172 and 196: retry once on 401. Sony can revoke a token early.
- account.rs:287-297: on SignInExpired, re-read the store. The app and `rp` can race on refresh-token rotation.
- account.rs:304 `Status(400|401)` means SignInExpired. This is Sony behaviour.
- account.rs:236-238 Status(404) during PS4 wake means "no primary PS4". Sony behaviour, kept if the PS4 path lives (F10).
- remote.rs:157 `let _ = tx.try_send(Err(e))` and :161-163: if the notice queue is full, the notice is dropped. This bounds memory, see the comment at :146-147.
- remote.rs:222-233: a PS4 is identified by the first 64-hex duid that joins. PSN gives a PS4 no duid before it joins.
- remote.rs:400 Drop `let _ = signal.leave()`: best-effort leave.
- remote.rs:451, 486, 491 `let _ = socket.send*`: candidates may be unroutable (LAN address seen from outside).
- remote.rs:497 sleep 10 ms on a socket error: avoids a busy loop.
- remote.rs:407 two STUN tries of 1 s: gets past one lost packet (comment at :92).
- store.rs:66-80 non-Apple Keychain stub: there is no secure store off Apple platforms. Android passes its own store instead.
- lib.rs:259 and store.rs:89: `#[ignore]` network and real-keychain tests, which can't run in CI.
- passcode_prompt.rs:250 `#[ignore]` pty harness child: run only by an external harness.

## Restating comments
- rp-cli/src/rest_cmd.rs:20 "Counts frames and drops them."
- rp-cli/src/stream_cmd.rs:153 "Forwards state events to the CLI's main loop" (the second half, about the report hook, is worth keeping)
- rp-cli/src/rest_cmd.rs:72, headless.rs:114, stream_cmd.rs:173 "Dropped on every return: gives the terminal its echo back." (said three times, once per copy, see F1)
- rp-cli/src/press_cmd.rs:22 "Time for the game to draw the result of the last press before a still.": attached to `RELEASE`, so it is wrong as well as misplaced (it belongs on `DRAW`, line 25)
- rp-cli/src/consoles.rs:121 "False when no console has that name."
- rp-cli/src/consoles.rs:113 "Replaces the entry of the same name in place, or appends."
- rp-cli/src/main.rs:63 "A wrong command line: the one-line reason, then where to look."
- rp-cli/src/app_window.rs:103 "drawableSize = view bounds x backing scale."
- rp-cli/src/screenshot_cmd.rs:102 "Width and height from a JPEG's start-of-frame marker."
- rp-cli/src/screenshot_cmd.rs:199 "No temporary file is left behind,." (typo too)
- rp-psn/src/remote.rs:245 "What registration with the console needs."
- rp-psn/src/remote.rs:397 "Leaves the session, which ends it. Best effort."
- rp-psn/src/psn_api.rs:126 "Escapes text for embedding in a JSON string."
- rp-psn/src/devices.rs:1 "The account's consoles as PSN lists them."
- rp-psn/src/account.rs:353 (FakeHttp) "Answers requests from a script and records what was asked"
- rp-psn/src/nat.rs:130 "RFC 6598 shared address space, 100.64.0.0/10." (keep only if the RFC reference is wanted, since the code shows the mask)

## Weak tests
- rp-cli/src/status_cmd.rs: `text_output_has_no_control_characters` tests `args::plain`, not status output. It is in the wrong module and repeats args.rs's purpose.
- rp-cli/src/status_cmd.rs: `discover_json_shape` and `running_app_and_ps4_show_up` are golden copies of `host_json`'s literal. They repeat the implementation, and any field rename means editing the test in lockstep. They are only useful as a contract test against SKILL.md, which they don't check.
- rp-cli/src/named_cmd.rs: `consoles_json_shape_has_no_key_fields` checks the exact literal (repeats the implementation). The "no key fields" claim is true only because the struct has none.
- rp-cli/src/named_cmd.rs: `paths_the_line_format_cannot_carry_are_rejected` uses a local `tried()` that re-implements `add`'s round-trip check (named_cmd.rs:123-129) instead of calling `add`. It tests a copy of the code.
- rp-cli/src/screenshot_cmd.rs: `json_shape` repeats `result_json`'s literal.
- rp-cli/src/main.rs: `press_is_refused_without_the_opt_in` returns early (passes) when RP_ALLOW_INPUT is set in the environment, so it can't fail on such a machine.
- rp-cli/src/main.rs: `usage_lists_the_exit_codes_and_skill_has_no_addresses` and press_cmd.rs `gate_needs_exactly_1` (line 176) assert that a constant contains a substring of itself. These are copy-checks of text, though they do guard the ToS warning.
- rp-cli/src/press_cmd.rs: `every_name_maps_and_unknown_does_not` checks only NAMES ⊆ button(). A button added to the match but not to NAMES or USAGE passes (F9).
- rp-cli/src/consoles.rs: `config_dir_prefers_xdg` tests the CLI rule but not agreement with Pairing.swift, which is the real bug (F6).
- rp-cli/src/stream_cmd.rs: `drop_frame_every_needs_n_of_2_or_more_and_rp_stream` is tied to the `dump_required` bool (an internal detail, F1).
- rp-psn/src/lib.rs: `login_url_has_no_raw_spaces` asserts `u.contains(CLIENT_ID)`, the implementation's own constant.
- rp-psn/src/psn_api.rs: `*_matches_the_reference_template` tests (lines ~200-260) compare `format!` output with a string literal copied from the same template. They catch accidental edits but would not catch a template that is wrong against Sony.

## Skipped (turn cap)
- crates/rp-mic (lib.rs, 139 lines) and crates/rp-bench (main.rs, lib.rs, synth.rs, tests/golden.rs, tests/zero_alloc.rs): not read.
- rp-psn push.rs (428 lines) and holepunch.rs bodies: outline only. The deslop `shallow-module rp_psn::holepunch` entry was not analysed.
- rp-cli app_window.rs after line 140 and hevc_refs.rs render half (340-491): not read.
- Git co-change evidence (`git log` per file) was not run. The duplication claims rest on grep and reading.
- rp-core RegistFile::save atomic-write (F7 third copy) is not confirmed.
