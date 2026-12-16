# Problems: crates/rp-core and crates/rp-net (area 2)

Read in full: rp-core `lib.rs`, `engine.rs`, `engine/{policy,resilience,remote,probe,live_io,read_timeout}.rs`, `stream/{mod,io,link,media_rx,loss_watch,ref_gate,recording}.rs`, `idr.rs`, `pipeline.rs`, `events.rs`, `netcheck.rs`, `input.rs`, `mic.rs`, `passcode.rs`, `qos.rs`, `pair.rs`, `regist_file.rs`, `rudp_channel.rs`, and rp-net `lib.rs`. Lines 1-180 of `engine/tests.rs`. Cross-checked against rp-ffi `lib.rs` and `pairing.rs`, rp-cli `main.rs`, `named_cmd.rs` and `stream_cmd.rs`, rp-media `apple/mod.rs`, and Swift `VPN.swift` and `LANEngine.swift`.

## Fixes

### F1. One "attempt opener" with the LAN and PSN transports behind a trait. The console kind and the reach path are chosen once.
LAN and PSN repeat the same session request, the same ctrl setup and the same pump loop. PSN is special-cased with `cx.remote.is_some()` checks in about ten places. New interface: `trait Reach { fn open(&mut self, cx, codec) -> Result<Opened, Fail>; fn can_restart(&self) -> bool; fn console(&self) -> Console; fn unmeasured(&self) -> SenkushaResult }`, with `LanReach` and `PsnReach` implementations. It goes in `engine/reach/{lan,psn}.rs`. `session_init(io, target, host, port, key)` and `ctrl_config(target, host, key, codec)` become shared helpers. One `CtrlLoop` (write `take_outgoing`, then `read_within`, then `feed`) serves login, `pump` and `spawn_ctrl`.
- `engine.rs:648-690` vs `engine/remote.rs:183-215`: the session-init loop is written twice: target guess, nonce, version mismatch, IN_USE, the "session init failed: HTTP ..." text and "too many version mismatches". A change to init handling (for example a new reason code mapped to Busy) has to go into both. The PSN copy also skips the busy retry, silently.
- `engine.rs:694-707` vs `engine/remote.rs:218-230`, plus `stream/link.rs:106`: `CtrlConfig { enable_dualsense: true, enable_keyboard: false }` and `HandshakeConfig.enable_dualsense: true` are set separately in three places. They must agree, or the PS5 stops sending haptics and trigger effects.
- `engine.rs:758-832` (login_loop), `engine.rs:852-914` (spawn_ctrl) and `engine/remote.rs:364-382` (pump): three copies of "send outgoing, `read_within`, WouldBlock or TimedOut counts as idle, `feed`, log the events but not heartbeats". A fix to ctrl IO error handling has to be made three times.
- `engine/remote.rs:128-132` copies `Want::codec` (`policy.rs:60-67`) without the PS4 arm. `remote.rs:185` and `:256` hard-code `Target::Ps5_1`, and `cx.console` is never set on the PSN path. As a result, `Inner::ps4`, the mic packetizer and `input_version` stay PS5. Commit 4e14a64 added PS4 internet play to rp-psn, so a PS4 reached through PSN would ask for H.265 with a PS5 target and send PS5 input. Nothing ties the two crates together.
- The LAN/PSN branches are spread out: `engine.rs:449`, `:917`, `:935`, `:992`, `:1012-1023`, `:1030`, `:1056`, `:1077`, plus `lib.rs:410,560` (`Session::remote`) and `engine.rs:1124-1135` (`Halts::lan`). The rule "PSN cannot change picture or restart" lives in three places: `lib.rs:560`, `engine.rs:935` and `engine.rs:1135`.
- `engine/remote.rs:92-118`: the `CtrlIo` trait sits in the PSN module, yet the LAN path (`engine.rs:78,741,852`) implements and uses it. The dependency points the wrong way.
- `engine/probe.rs:14,57` (`PSN_FIRST_ANSWER_CAP`, `run_on`) and `remote.rs:37-45` (`PSN_MTU`, `unmeasured`): the PSN path's own values are split across two modules.
- Crosses into rp-psn: the PSN reach has to learn the console kind from `rp_psn` (it already knows it for PS4).

### F2. One `Fail` → `SessionError` mapping, owned by `Fail`
- `engine.rs:452-459`, `engine/remote.rs:133-141`, `engine/remote.rs:282-291` and `engine/policy.rs:145-189` each translate `Fail` to `SessionError` by hand, and their texts already differ: NoVideo is "no video" at `engine.rs:457` but "no video from the console" at `remote.rs:137` and `policy.rs:189`. Passcode gives a different message in `remote.rs:140` than in `policy.rs:158`. Adding a `Fail` variant means editing four matches, two of them with `unreachable!` or "not raised here" arms (`engine.rs:458`, `remote.rs:139,288`).
- `engine.rs:114`: `Fail::why` writes "no video within 3 s", which copies `NO_VIDEO_US` (`engine.rs:50`) as text.
- New interface: `impl Fail { fn terminal(self) -> Result<(), SessionError> }`, used by `session`, `remote::session` and `register_remote`. `Policy::after` uses it for every arm that ends the session.

### F3. A single `Picture`/quality table: heights, widths, bitrate presets and the step-down ladder
- `lib.rs:295` `PICTURE_HEIGHTS = [540,720,1080,1440,2160]`, `lib.rs:70` doc "540 | 720 | 1080 | 1440", `rp-ffi/src/lib.rs:865` accepts `540|720|1080|1440` (no 2160), and `rp-cli/src/stream_cmd.rs:64-71` accepts 360 to 2160 with its own width table. With these values, an FFI session can't *start* at 2160 but may `change_picture` to 2160, and rp-cli can start at 360, which `change_picture` refuses.
- `policy.rs:26-34` `bitrate_preset` (1080 → 30 Mbps, 720 → 10, 540 → 6, ≤360 → 2) vs `resilience.rs:24-25` `LADDER` (1080 → 15, 720 → 10, 540 → 6). These are two bitrate-by-height tables that must agree at 720 and 540, or a step-down lands *above* the start. The comment at `policy.rs:24-25` ("asks 30 Mbps instead of 15") points at the other table.
- The "above 1080p" rule is split three ways: `engine.rs:49,1054` (arms `no_video_us` only when `height > 1080`), `policy.rs:176-182` (falls back to 1080 when `height > 1080`), and `stream/mod.rs:78-80,319-325,425` (announce timing is keyed on `no_video_us.is_some()`). The `no_video_us` parameter carries two meanings: a deadline, and when to announce `Streaming`.
- `lib.rs:200` `Tuning::width` plus `engine.rs:971` (`.filter(|_| height == cfg.height)`): every caller passes `height*16/9` (`rp-cli/src/stream_cmd.rs:64-71,150`). This is an extension point that never varies, and it is special-cased so it applies only before a fallback.
- New interface: a `quality` module with `enum Height { P360.., P2160 }`, `Height::width()`, `Height::preset(high_quality)`, `Height::announce_on_first_frame()` and `ladder()`. rp-ffi and rp-cli validate against it. This crosses into rp-ffi and rp-cli.

### F4. MediaRx knobs defined once
- `Tuning::{deadline_us, drop_frame_every, idr_wait_on_loss}` (`lib.rs:198-220`), `MediaConfig` (`stream/media_rx.rs:23-36`), `recording::Media` with `Media::of`/`Media::config` (`stream/recording.rs:64-98`), the Start record encode and decode (`recording.rs:167-173,484-494`) and rp-cli `Opts` (`stream_cmd.rs:31-35`). Adding one knob means editing six places. A missed copy makes replays silently diverge from live runs.
- `recording.rs:186-195` and `:507-524` hand-serialize `rp_proto::av::AvHeader` field by field. A new header field in rp-proto is silently dropped from recordings, and replays then differ. `codec_byte` (`:212`) and its inverse (`:485-490`) are two separate tables.
- New interface: `MediaConfig` becomes `pub` and `Copy` with a `to_bytes`/`from_bytes` pair. `Tuning` holds a `media: MediaKnobs`. `AvHeader` gets its own stable `encode_le`/`decode_le` in rp-proto. This crosses into rp-proto.

### F5. Codec enums: one mapping site
- There are three enums: `rp_core::Codec` (`lib.rs:59`), `rp_proto::stream::Codec` and `rp_media::Codec`. They are mapped at `engine.rs:136-142` (`to_media`), `stream/mod.rs:442-446` (`announce`), `policy.rs:60-67` and `remote.rs:128-132` (pref → proto), and `rp-ffi/src/lib.rs` `convert` (`hevc: codec == H265`). HDR is a separate bool in `SessionEvent::Streaming` and `SessionConfig`, while proto folds it into the codec. Adding a codec (AV1) needs five edits.
- Fix: rp-core re-exports `rp_proto::stream::Codec` for the console side, with `From` impls next to the enum. Delete `rp_core::Codec` or make it `{H264, H265, H265Hdr}`.

### F6. Pairing returns a `RegistResult`/`RegistFile`, and the file format owns the target encoding
- `pair.rs:13-19,112`: `Pairing` is a lossy copy of `RegistResult`. Then `rp-ffi/src/pairing.rs:109-117` rebuilds a `RegistFile` by hand, duplicating `RegistFile::from_result` (`regist_file.rs:87-95`). `rp-cli/src/main.rs:227-231` hand-prints the `.regist` text that `RegistFile::to_text` already writes.
- `regist_file.rs:89` and `rp-ffi/src/pairing.rs:109` store the target as `format!("{:?}", target)`. The file format depends on the derived `Debug` of `rp_proto::target::Target`, so renaming a variant breaks the stored pairings.
- The registration feature is split across `pair.rs` (LAN), `engine/remote.rs:247-292` (PSN `regist_on` and `register_remote`) and `regist_file.rs`, which three callers glue together.
- The wake credential is duplicated: `engine.rs:512-516` and `rp-cli/src/named_cmd.rs:90-95`, whose comment even says "the way the app derives it". Move it to `RegistFile::wake_credential()` or rp-proto.
- New interface: a `registration` module with `pair(...) -> RegistFile`, `register_remote(...) -> RegistFile`, `RegistFile::{target(): Target, wake_credential()}`, and `Target::{as_str, from_str}` in rp-proto. This crosses into rp-ffi, rp-cli and rp-proto.

### F7. Session state owners instead of `Inner` pub fields (already planned in GLOSSARY: Lifecycle/MicLine/InputLine)
- `lib.rs:307-329`: 12 `pub` fields. `stop` is read directly in `engine.rs:466,504,541,657,709,764,987,1133`, `remote.rs:178,305`, `live_io.rs:257` and `probe.rs` via a parameter. `ended`/`stop` are paired by convention (`Inner::over`). The stop+`pad.wake()` pairing (`lib.rs:579-580`) is a call order: every stopper must also wake the input thread, and `InputGuard` (`live_io.rs:205-207`) repeats it.
- `pipeline.rs:214,229`: `Pipeline::new` takes the whole `Arc<Inner>` only to read `video_visible`, so the decode hand-off depends on all session state. Pass `Arc<AtomicBool>` or a `Visibility` handle instead.
- `lib.rs:323,481` + `netcheck.rs:16-22` + `live_io.rs:131`: `Link` travels as `u8` through `AtomicU8`, with `as u8` on one side and `from_u8` on the other. They must change together, and an unknown value silently becomes Unknown. `PathFacts.link` is built as `Link::Unknown` at `engine.rs:1078` and patched on every sample.
- `.harness/deslop-allow.txt` is stale: it lists `Inner::{cmd_tx, controller, input_cv, mic_q}`, `RudpChannel::read_timeout` and `Pipeline::shared`, and none of these exist any more. AGENTS.md's "kept on purpose" list also names `RudpChannel::read_timeout` and `Inner::link/ps4`.

### F8. rp-net and VPN/subnet logic: one owner
- `rp-net/src/lib.rs:273-277` decides "VPN" by interface name prefix. `apps/apple/Sources/Engine/VPN.swift:39-41` decides it by `NWInterface.InterfaceType.other`. These two heuristics answer the same question differently, and the advice texts differ too (`netcheck.rs:76` vs `VPN.swift` notice).
- `rp-net/src/lib.rs:286-338` (getifaddrs enumeration) vs `apps/apple/Sources/Engine/LANEngine.swift:40-62` (`localSubnets`, `hasPrefix("en")`). Two subnet enumerators decide "on this LAN" with different rules, so the app can sweep subnets that rp-core will not wake on (`engine.rs:555`), or the reverse.
- `rp-net` repeats the `setsockopt` unsafe block three times (`lib.rs:42-55`, `70-83`, `171-184`) with identical SAFETY comments. One `setsockopt_int(sock, level, name, val)` would do.
- `rp-net/src/lib.rs:340-346`: on Windows `ifaddrs::list` returns empty. Then `on_physical_lan` is always false, which makes `engine.rs:555` refuse to wake any console on Windows, and the VPN check never fires. This platform special case is hidden behind an empty list.
- Fix: rp-net exposes `fn path_to(peer) -> Path { vpn: Option<String>, on_lan: bool, subnets }` through rp-ffi, and Swift uses it instead of its own getifaddrs walk. This crosses into apps/apple and rp-ffi.

### F9. Shared platform helpers duplicated with rp-media
- `rp-core/src/qos.rs` vs `rp-media/src/apple/mod.rs:736-748` both declare `pthread_set_qos_class_self_np` and `QOS_CLASS_USER_INTERACTIVE`. `rp-core/src/lib.rs:53` `lock()` vs `rp-media/src/apple/mod.rs:752`. Move both into a small shared crate (or rp-net renamed rp-sys). This crosses into rp-media.

### F10. Ctrl-message framing belongs in rp-proto
- `rudp_channel.rs:139-140` builds a HEARTBEAT_REP header by hand (`[0,0,0,0,hi,lo,0,0]`), and `rudp_channel.rs:189-199` parses the ctrl message layout (4-byte size, type at bytes 4..6, size+8). That layout is `rp_proto::ctrl::encode_message`'s, and a change there breaks the channel.
- `rp-proto/src/rudp.rs:134` hard-codes the switch message type `0x000D` (it collides with `msg::KEYBOARD_ENABLE`). It is copied in the `remote.rs:472` test (`SWITCH_REQUEST`) and the `rudp_channel.rs:405` test.
- The RUDP frame encoder is copied in tests: `remote.rs:420-426` and `rudp_channel.rs:218-227` (`0xC000|len`, magic `0x244F244F`), while `rp-proto/src/rudp.rs:17` owns `MAGIC`.
- `lib.rs:34`: `pub mod rudp_channel` has no user outside rp-core (grep of crates/ and apps/). It should be `pub(crate)`.

## Unattached problems
- `lib.rs:528-534`: the doc comment "MIC_TOGGLE (and MIC_CONNECT on the first unmute)" sits on `set_video_visible`. `set_mic_muted` has none.
- `lib.rs:255-258,329`: `Report::dropped_late` is always 0 and kept "so the CLI and FFI lines keep their columns". This is dead data that rp-ffi `diagnostics` still prints.
- `stream/link.rs:52-58`: `LinkEvent::Acked` and `LinkEvent::Sending` are dead in production (`expect(dead_code)`) and exist only so Link's tests can read them. This is a test-only seam in production code.
- `stream/link.rs:158-164`: `heartbeat` returns `Option<u32>` (the seq), and the only production caller (`stream/mod.rs:288`) discards it.
- `stream/link.rs:361`: `m.r#type == 3` is a magic number for Heartbeat. Use `PayloadType::Heartbeat`.
- `engine.rs:11-17,29-38`: `#[cfg(test)] use` lines in the production module exist for `engine/tests.rs`, so the test imports are tied to the engine's import list.
- `engine.rs:1063-1075` + `stream/mod.rs:368-375` + `live_io.rs:116`: errors from opt-in features go to bare `eprintln!`, bypassing the `log!`/verbose convention. `pipeline.rs:102,323` also prints to stderr from the rx and decode threads.
- `netcheck.rs:62`: the doc says "1454 without a probe", but the PSN fallback is 1400 (`remote.rs:40`).
- `netcheck.rs:78`: `pub fn verdict` is in a private module. Its visibility claims more than it has.
- `events.rs:155`: check `EventBatch::push_report`. Live reports go through it (`live_io.rs:143`), so it is used. No issue.
- `stream/io.rs:73`: `NetSample::net` is `pub` "for rp-bench". `stream` is `#[doc(hidden)] pub` (`lib.rs:31-33`), so rp-bench depends on internals (`MediaRx`, `NetSample`, `LinkFacts`, `recording`). The bench should get a narrow `replay` API.
- `engine.rs:1036`: `takion_version as u8` vs `engine.rs:1058`: `target.is_ps5() || takion_version > 9` picks the input layout. This PS4/PS5 rule lives in the engine, not in rp-proto.

## Special cases kept
- `engine.rs:56` `SILENT_WAIT` 25 s, `:60-61` busy retries 7×2 s, `resilience.rs:51` `RECONNECT_WAIT` 6 s: measured console refusal and rest-mode behaviour.
- `engine.rs:569-571`: wake both PS5 and PS4 with `let _ =`, because the kind is unknown until the console answers.
- `engine.rs:672`: the IN_USE (0x80108b10) busy retry. 0x80108b13 is deliberately not mapped (Pair Device screen).
- `engine.rs:692` and `remote.rs:217` `CTRL_CONNECT_DELAY`, plus `pair.rs:101` `SEARCH_SLEEP` (PS4 is not ready yet): console timing.
- `engine.rs:1098-1101`: a 50 ms linger after DISCONNECT, so it leaves before the next connect.
- `engine.rs:996-1000`: the ECDH retry loop for an out-of-range private key.
- `engine.rs:899-911`: half-close and a 300 ms drain so GOTO_BED is not lost to an RST.
- `policy.rs:62-63`: a PS4 only streams H.264.
- `probe.rs:113-117,151`: send errors and deferred ICMP are swallowed, and the step timeout covers them. `probe.rs:92,94` restore the socket best-effort.
- `stream/link.rs:237`: the best-effort DISCONNECT (`let _`).
- `rp-net/src/lib.rs:28,119`: v4-mapped IP_TOS / DF on a dual-stack socket, best effort (macOS EINVAL).
- `media_rx.rs:150,156`: `let _ =` on audio and haptics push. The receivers count their own loss.
- `pipeline.rs:330,333`: the sink counts submit errors itself, and the free channel cannot be full.
- `remote.rs:389`: drain leftover hole-punch datagrams before the stream starts.
- `rudp_channel.rs:104`: `finish` ignores a missing goodbye.
- `stream/link.rs:23` `PACKET_LOSS_MAX` 0.05 is marked "INFERRED". It is kept, but it should be measured.
- `wait_unless_stopped` (`engine.rs:501-510`) and `find_paced` (`:525-532`) are 50 ms and 250 ms sleep polls on the stop flag. Acceptable for now, but a condvar on `Lifecycle` (F7) would remove them.

## Restating comments
- `engine.rs:109` "A line for the log."
- `engine.rs:500` "Sleeps for `d`; false if `stop()` came first."
- `engine.rs:748` "Where ctrl login is."
- `engine.rs:1102` "Dropping `io` would flush too; this makes the order ... explicit." (borderline, keep)
- `stream/link.rs:125` "Sends INIT.", `:241` "Ends Takion locally: later sends fail.", `:246` "The stream handshake has finished."
- `stream/media_rx.rs:186` "The assembler's deadline, when a frame is in progress.", `:211` "Size of the first frame's profile, once video arrived."
- `idr.rs:58` "rx: the stamp for a frame queued now."
- `pipeline.rs:147` "Decode side: nothing presented yet."
- `input.rs:98` "Wakes the input thread to look at its stop flags."
- `passcode.rs:86,96` "See [`Slot::submit`]" / "See [`Slot::take`]" (pass-through docs on pass-through methods)
- `live_io.rs:75` "Everything pushed since the last call goes to the event thread."
- `regist_file.rs:225` "The `mac`, checked to be hex: it becomes a file name." (half restating)

## Weak tests
- `engine/tests.rs: every_end_maps_to_the_fail_and_disconnect_it_had_before`. Tied to internals: it pins exact `Fail` strings "as that code built them" before `End` existed. It fails on any wording change and says nothing about behaviour the user sees.
- `engine/tests.rs: OldMeter` / `the_split_meter_composes_what_the_old_one_did` (`:176-589`). Repeats the implementation: a verbatim copy of the pre-split Meter kept as the oracle, about 400 lines that need maintenance and can never disagree with a correct refactor's intent.
- `engine/tests.rs: fatal_encoding_and_takion_failures_hang_on_the_target_alone`. Tests rp-proto (`init_rpcrypt`, `init_request`, `Takion::new`), not rp-core.
- `rp-net/src/lib.rs: dscp_is_af41`. Can't fail meaningfully: it asserts `34 << 2 == 0x88`, which restates the constant. `marks_ipv4` already covers it.
- `rp-net/src/lib.rs: dont_fragment_works_on_ipv6`. Only asserts that the setter returns Ok, with no behaviour checked. It skips silently when IPv6 loopback is missing.
- `rp-net/src/lib.rs: dont_fragment_turns_an_oversize_send_into_emsgsize` on Linux checks only that the option is accepted (by its own comment).
- `policy.rs: high_quality_raises_only_1080p`. Repeats the implementation: it restates the preset table values.
- `resilience.rs: reconnect_waits_six_seconds_and_is_bounded`. Restates constants (`RECONNECT_WAIT`, 4 tries).
- `events.rs: full_queue_drops_stats_never_state_events`, `a_batch_keeps_push_order_and_drops_only_stats`, and `mic.rs: a_frame_racing_a_mute_never_survives_it`. These depend on timing: a `sleep(20/50 ms)` hopes the other thread reached its blocking point, so they can pass without exercising the race on a slow machine.
- `events.rs` `State::wakes` (`#[cfg(test)]` field and `wake` branch): production code shaped for one test (`a_pass_flushes_in_order_with_one_wake`).
- `lib.rs: session_config_debug_hides_keys`, `pair.rs: debug_redacts_keys` and `regist_file.rs: debug_hides_keys`: three copies of the same redaction check, each asserting the absence of specific decimal renderings ("171", "205"), so other formats (hex `0xAB`, arrays) can slip through.
- `probe.rs` tests' `Console` + `fields()` hand-decode protobuf ("rp-core has no prost"). That claim is stale: `prost` is a dev-dependency (`Cargo.toml`), and `stream/fake_console.rs` is a second fake Takion console built on prost. Two fakes drift from each other.
- `media_rx/tests.rs:223` and `stream/tests.rs:381` hard-code `250_000` instead of `idr::IDR_INTERVAL_US`, so they are tied to the value rather than the rule.
- `remote.rs: register_remote_stopped_first_sends_nothing` checks only the pre-flag path (`stop` true before the call). It is cheap, but it can't catch a stop during the exchange, which the doc says is not honoured.

Not reviewed: stream/tests.rs, stream/link/tests.rs, stream/media_rx/tests.rs, stream/recording/tests.rs, stream/ref_gate/tests.rs, engine/tests.rs past line 180, and the body of stream/fake_console.rs.
