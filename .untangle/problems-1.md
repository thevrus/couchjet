# rp-proto: should these pieces change together?

Area: `crates/rp-proto` (plus duplication with other crates and apps). Read-only pass.
Git history covers only 15 commits touching rp-proto (no file changed more than 4 times), so co-change data says little. The evidence below comes from reading the code and from grep across `crates/` and `apps/`.

Read in full or in part: lib.rs, target.rs, packet.rs, ecdh.rs, discovery.rs, session.rs, regist.rs (code; tests skimmed), stream.rs, proto.rs (skimmed), rpcrypt.rs (code), gkcrypt.rs, takion.rs (code 1-1420; tests listed only), av.rs, mic.rs, ctrl.rs, rudp.rs (to line 440), plus the heads of controller.rs, feedback.rs and senkusha.rs.

## Fixes

### F1. One console-generation value, decided once, from which every PS4/PS5 wire choice comes
The same "which console and firmware" fact is carried in at least eight forms: `discovery::Console`, `target::Target`, `is_ps5: bool` parameters, `Takion` version `u32` vs `u8`, `AvVersion`, `controller::StateVersion`, the mic header length, and `Inner::ps4`. Each consumer re-derives its own form with its own `if`.
Root fix: make `Target` (renamed to something like `Console { model, firmware }`) the only input. It gets methods `takion_version() -> AvVersion`, `input_version() -> StateVersion`, `mic_header_len()`, `request_path(Endpoint)`, `rp_version()`, `search_probe()`, `launch_spec_extras()`. Callers stop passing bools. `discovery::Host::console()` returns that type. This crosses into rp-core (engine.rs, pair.rs, policy.rs) and rp-ffi (discovery.rs, touchpad corner).
- crates/rp-proto/src/discovery.rs:17 `Console {Ps4, Ps5}` and crates/rp-proto/src/target.rs:9 `Target` describe the same thing. rp-core/src/engine.rs:650 turns Console into Target (`Ps5_1` or `Ps4_10`), and rp-core/src/pair.rs:90 turns it into Target another way (`from_system_version(.., console()==Ps5)`). Two different mappings: adding a model means editing both, and they can disagree.
- crates/rp-proto/src/discovery.rs:59 `Host::console()` treats every protocol version that isn't PS5's as PS4, including `None` and future values. That bad default then flows into every derived choice.
- crates/rp-proto/src/target.rs:36 `from_system_version(&str, is_ps5: bool)` and crates/rp-proto/src/session.rs:142 `rp_version_parse(&str, is_ps5: bool)` take a bool that only discovery understands.
- crates/rp-proto/src/stream.rs:50 `takion_version(target) -> u32` (12 or 9) is cast to `u8` at rp-core/src/engine.rs:1049 and rp-core/src/engine/tests.rs:75. `TakionConfig.version: u8` (takion.rs:830) is then turned into `AvVersion` (av.rs:27). A version outside 7/9/12 only fails at `Takion::new`, at run time.
- rp-core/src/engine.rs:1058 picks `StateVersion` with `target.is_ps5() || takion_version > 9`. That is a third rule for the same generation; it belongs next to `takion_version`.
- crates/rp-proto/src/mic.rs:33 `header_len(is_ps5) = 19 + is_ps5` repeats the v9/v12 audio header sizes in av.rs:9,11 (`0x12+1`, `0x13+1`). `MicPacketizer::new(bool)` is called as `new(true)` at rp-core/src/engine.rs:428 and rp-core/src/mic.rs:209, then rebuilt at engine.rs:462. Change the v12 audio header and mic breaks with nothing to flag it.
- Request paths are chosen by three separate `match target` blocks with different arms: session.rs:106 `init_path` (`is_ps5()`), ctrl.rs:215 `ctrl_path` (`is_ps5()`), regist.rs:120 `request_path` (lists `Ps5Unknown | Ps5_1` by name). A new Target variant has to be added to all three, and regist already handles `Ps5Unknown` differently from the other two.
- The `target < Ps4_10` / `>= Ps4_9` / `is_ps5()` comparisons are scattered: regist.rs:139, 187, 216, 335; rpcrypt.rs:65, 109, 117, 138, 148, 227; ctrl.rs:326, 329, 348, 361; stream.rs:51, 70; regist.rs:90, 99, 410. target.rs:3 says outright that "the numeric order matters". That is a convention callers have to know.
- rpcrypt.rs:225 `hmac_key`: `Ps5Unknown` silently uses the PS4 key, while `aeropause` and `table_key` (rpcrypt.rs:120, 138) treat `Ps5Unknown` as PS5. Within one module, the same Target counts as PS5 for one derivation and PS4 for the next.
- rp-ffi/src/discovery.rs:15 re-exports this as `is_ps5: bool`, rp-core `Inner::ps4` is an atomic bool, and rp-cli/src/named_cmd.rs:105 stores `ps4: bool`. These are three more encodings, in other areas.

### F2. One HTTP/C-number parsing module for the three console HTTP exchanges
Session init, ctrl and registration each speak the same HTTP-over-TCP dialect, but parsing is split into two parsers and three C-style number readers.
Root fix: add `http.rs` containing one header parser that produces `HttpResponse` (code, headers in wire order, `header_len`), with lookup by name and an explicit "first on the wire wins" rule. Add one `c_strtoul(bytes, radix)` and use it for `atoi` too. Add one request builder that writes the shared lines (`User-Agent: remoteplay Windows`, `Content-Length`, buffer-size check). session, ctrl and regist then supply only their own headers.
- session.rs:175 `parse_http_header` and regist.rs:474 `parse_http_response` + regist.rs:496 `http_header_parse` are two HTTP header parsers with different rules: CRLF only vs CR or LF; wire order vs reversed (regist.rs:548); different treatment of empty values. A console quirk fixed in one is not fixed in the other.
- session.rs:246 `strtoul_hex`, regist.rs:573 `c_strtoul` and target.rs:55 `atoi` are three copies of C number parsing with different overflow rules (saturate at u32 vs u64::MAX vs i64).
- `RP-Application-Reason` is parsed twice: session.rs:262 (`strtoul_hex`) and regist.rs:360-363 (`c_strtoul(v,16) as u32`).
- The `"User-Agent: remoteplay Windows"` line appears three times (session.rs:126, regist.rs:135, ctrl.rs:334). The 512-byte limit is `session::HTTP_BUF_SIZE` (session.rs:31), reused by ctrl.rs:358 and ctrl.rs:494, while regist uses its own `HEADER_BUF_SIZE` 0x100 (regist.rs:38) and `RESPONSE_BUF_SIZE` 1500 (regist.rs:31).
- session.rs:162 `HttpResponse::get` documents "matching a last-assignment-wins scan of the reversed header list", and ctrl.rs:504 walks `.rev()` to get the same effect by hand. Every caller has to know this ordering convention.
- `PORT = 9295` is defined twice: session.rs:19 and regist.rs:22. The other ports are spread out too: session::STREAM_PORT 9296 (session.rs:21), senkusha::PORT 9297 (senkusha.rs:50), discovery 987/9302 (discovery.rs:10-11). These could live in one `ports` table.

### F3. The Takion packet layout lives in `packet.rs` and nowhere else
GMAC and key_pos offsets, base types, codec numbers and header sizes are defined in takion.rs/av.rs, then copied by hand into mic.rs and into the feedback sender.
Root fix: `packet.rs` (already "a leaf module") owns `mac_offset`, `key_pos_offset`, base types, `AUDIO_CODEC`, the AV header sizes per version, and one `seal(base, header, payload, key_pos, crypt)` used for feedback, mic and congestion packets. mic.rs and takion.rs import from it instead of copying values.
- mic.rs:24 `BASE_TYPE_AUDIO = 3` copies packet.rs:7 `PACKET_TYPE_AUDIO`. mic.rs:25 `CODEC_OPUS = 5` copies av.rs:17 `AUDIO_CODEC`. mic.rs:27 `GMAC_OFFSET = 10` and mic.rs:29 `KEY_POS_OFFSET = 14` copy takion.rs:157 and takion.rs:167 (`0xa`, `0xe` for audio). mic.rs:11 says this is deliberate, to keep mic independent of the transport. Because they are copies, a layout change in takion silently breaks mic.
- takion.rs:869-888 `send_feedback` hard-codes its own header layout (`HEADER = 0xc`, key_pos at 4..8, MAC at 8..12) and its own seal order (encrypt at `key_pos+16`, then GMAC). mic.rs:87-98 `MicPacket::seal` writes the same sequence again, and takion.rs:1185 `handle_av` decrypts at `key_pos + 16`. That is three places holding one "AV-style seal" rule.
- stream.rs:22 `MIC_AUDIO_HEADER` encodes 48000 Hz (`0xbb80`) and 480 samples (`0x01e0`) as raw bytes. These are mic.rs:17-18 `FRAME_SAMPLES` and `SAMPLE_RATE`. Change the mic Opus settings and the STREAMINFO announcement goes stale.
- takion.rs:23-27 and gkcrypt.rs:19 re-export packet.rs items (`pub use crate::packet::{...}`). This pass-through means callers import the same constant from three paths.
- Dependency direction: gkcrypt.rs:201 implements `takion::PacketCrypto`, so the crypto primitive imports the transport. takion.rs:501 `CongestionControl::poll` takes `av::PacketStats`. The trait belongs in packet.rs, or with the crypto.

### F4. Name the Takion DATA channels and chunk flags
- stream.rs:121,125,129,137,247,330,331,340 send on channels `1`, `2` and `9` as bare numbers. senkusha.rs:71-72 names `CHANNEL_CONTROL = 1` and `CHANNEL_SENKUSHA = 8` privately. stream.rs:117 hard-codes `chunk_flags: 1`, and senkusha.rs:73 `CHUNK_FLAGS = 1` repeats it. A shared `channel` module in takion would tie these together.
- `EXPECT_TIMEOUT_US = 5_000_000` is defined twice, at takion.rs:63 and senkusha.rs:56. `RESEND_TRIES_MAX = 25` is defined at takion.rs:69 and rudp.rs:29. rudp.rs:21 `EXPECT_TIMEOUT` reuses the name with a `Duration` type and a different value (1 s), so the shared name hides that the values differ.

### F5. Separate the IO and clock conventions from the sans-IO protocol crate
ADR-2 says this crate is sans-IO (takion.rs:3, senkusha.rs:3), but parts of it are not.
Root fix: move the socket loops (`discover`, `probe`, `discover_sweep`, `wakeup`, `bind`, `next_port`) to rp-net, as discovery.rs:296 already suggests. Keep only `srch_packet`, `wakeup_packet`, `parse_response` and `Subnet` here. Make rudp take `now_us: u64` like Takion and Senkusha. This crosses into the rp-net area.
- discovery.rs:141-392 opens UDP sockets, sleeps on read timeouts and reads `Instant::now()` inside rp-proto.
- rudp.rs:15 uses `std::time::Instant` (`Link::ctrl`, `resend`), while takion and senkusha take `now_us: u64`. Callers have to know two clock conventions inside one crate.
- discovery.rs:213-233 and 346-362 copy the same receive-and-merge loop (find by addr, replace or push; the same ignored error kinds, including the Windows `ConnectionReset` note) in two functions.

### F6. Codec has one definition
- stream.rs:26 `Codec {H264, H265, H265Hdr}` and rp-media/src/lib.rs:48-55 `Codec` (whose doc says "variant for variant the same as rp_proto::stream::Codec") are duplicates. rp-core keeps a mapping between them. Adding a codec (for example AV1) touches both enums and the mapping.
- Root fix: rp-media depends on nothing protocol-specific. Put a small codec enum in a crate both can import, or have rp-proto own the enum and rp-media take `is_hevc`/`color` from it. This crosses into the rp-media area.

### F7. Controller button bits are defined once and exported over FFI
- controller.rs:15-30 `BUTTON_*` bits are repeated in Swift at apps/apple/Sources/App/Controllers.swift:428-443 and in Kotlin at apps/android/app/src/main/kotlin/dev/couchjet/android/PadState.kt:13-29. Literal `1 << 5` and `1 << 4` also appear at apps/apple/Sources/Engine/RustEngine.swift:323-332. rp-ffi passes a raw `buttons: u32` (rp-ffi/src/lib.rs:240). Renumbering a bit in Rust breaks both apps without any build error.
- Root fix: rp-ffi exports a `PsButton` enum (uniffi) or a constants table, and both apps use the generated values. This crosses into the rp-ffi and apps areas.
- Touchpad size per console sits in rp-ffi/src/lib.rs:899-900 (1920x942, 1919x1079) and is described again at apps/apple/Sources/App/Controllers.swift:385. It belongs with F1's console type, next to `TOUCHES_MAX` (controller.rs:38).

### F8. Shrink the public surface to what callers use (wide-directory, shallow modules)
Many `pub` items are used only inside their own file (grep across crates/ and apps/). Each one is an interface that has to stay stable for no caller.
- regist.rs:129 `request_header`, regist.rs:156 `request_payload`, regist.rs:395 `parse_response_payload`, and the `pub` fields `Request::header`/`payload` (regist.rs:244-245) next to `Request::bytes()` (regist.rs:344). The rp-core RUDP path uses `bytes()` and the TCP path uses the fields, which is two ways to send one request.
- session.rs:106 `init_path`, session.rs:97 `regist_key_hex`, session.rs:142 `rp_version_parse`, session.rs:154 `HttpResponse`, session.rs:168 `get_ignore_case`. ctrl.rs:215 `ctrl_path`, ctrl.rs:249 `parse_session_id`, ctrl.rs:22 `RECV_BUF_SIZE`, ctrl.rs:24 `SESSION_ID_SIZE_MAX`.
- takion.rs: `ReorderQueue`, `SendBuffer`, `SeqBits`, `DropStrategy`, `encode_init`, `encode_cookie`, `encode_congestion`, `congestion_report`, `mac_offset`, `key_pos_offset`, `write_message_header`, every `*_SIZE` const, and `send_buffer()` (takion.rs:977), which leaks the internal buffer type.
- mic.rs:27,29 `GMAC_OFFSET` and `KEY_POS_OFFSET` are pub (see F3). rpcrypt.rs:103 `bright_ambassador` and rpcrypt.rs:236 `generate_iv` are pub.
- takion.rs:486-488 `CongestionControl` has pub fields `packet_loss_max` and `packet_loss` next to its methods.
- Root fix: make all of these `pub(crate)`. The crate's real interface is Takion, StreamHandshake, Ctrl, Request, Senkusha, the rudp Link and FeedbackSender.

## Unattached problems

- session.rs:301 `init_rpcrypt` is a pass-through wrapper around `RpCrypt::init_auth` that only converts the error type. It is called from rp-core/src/engine.rs:690 and rp-core/src/engine/remote.rs:215.
- takion.rs:1348 and takion.rs:1353, `Takion::send_feedback_state` and `send_feedback_history`, duplicate `FeedbackTx::send_state`/`send_history` (takion.rs:919-926). Production uses only `FeedbackTx` (rp-core/src/engine/live_io.rs:250). The `Takion` methods are dead apart from tests.
- takion.rs:548 `set_drop_strategy` and `DropStrategy::Begin` are never set outside takion.rs. This is an extension point that never varies.
- stream.rs:215 `HandshakeConfig::verify_bang_sig` is always `true` (rp-core/src/stream/link.rs:107, stream.rs:402). This is config that never varies.
- ctrl.rs:129 `CtrlConfig::enable_keyboard` is always `false` (rp-core/src/engine.rs:704, engine/remote.rs:226, 484, tests). That makes the keyboard branch at ctrl.rs:434-440 and the msg consts `KEYBOARD_*` at ctrl.rs:35,40-45 dead in practice. `GO_HOME` (ctrl.rs:38) is unused anywhere.
- gkcrypt.rs:137 `gen_key_stream` is used only by tests. gkcrypt.rs:169 `encrypt` is an alias for `decrypt`. rpcrypt.rs:221 `bright()` is used only by tests in regist.rs and rpcrypt.rs.
- proto.rs:85 `EventCode` and proto.rs:159 `AudioChannelPayload` are not referenced outside proto.rs. They decode fields nothing reads.
- stream.rs:191 `impl PartialEq for GkCrypt` sits in stream.rs, only so that `StreamEvent` can derive PartialEq for tests. It compares key material, and it lives far from GkCrypt.
- ctrl.rs:198 `remote_port: Option<u16>` makes `Ctrl` branch on the transport: ctrl.rs:346 (port), ctrl.rs:361 (PS5-over-RUDP counter skip), ctrl.rs:397 (PIN counter rules). These are RUDP-only rules inside the shared ctrl state machine; a `CounterPolicy` chosen at construction would keep them in one place. (deslop already lists the `Ctrl::remote_port` field leak.)
- controller.rs:630 `FeedbackSender::set_state(&mut self, state, _now_us: u64)` takes a parameter it never reads.
- feedback.rs:6-8 and feedback.rs:10: the protocol crate shapes `RawTrigger::decode` / `TriggerEffect` around Apple's `GCDualSenseAdaptiveTrigger`. A platform API now drives a protocol type, and rp-ffi/src/lib.rs:807 maps it again. The decode belongs in rp-ffi or the app adapters. This crosses into another area.
- rudp.rs:217-224 `Want::matches` repeats the subtype bytes `0xD0`, `0xA0`, `0xC0`, which are the high bytes of `kind::INIT_RESPONSE`, `COOKIE_RESPONSE` and `FINISH` (rudp.rs:36-42). They should come from the constants, `(kind >> 8) as u8`. rudp.rs:399-419 `Link::init` and `Link::ack` are pass-throughs to `Rudp`.
- rp-core/src/rudp_channel.rs:271-282 (fake console in tests) builds RUDP frames from raw `kind` constants and byte offsets (`first.data[14..]`, `[2..]`). It is a second encoder of the frame layout. This is in the rp-core area.
- regist.rs:39 `CLIENT_TYPE` and regist.rs:40 `CLIENT_TYPE_PS4_PRE10` are chosen at regist.rs:216 by target, while regist.rs:214 hard-codes `"Client-Type: Windows"` again for the OnlineId case.
- regist.rs:56-59 `From<RpCryptError> for RegistError` throws away the variant and maps everything to the same string. session.rs:80 keeps it. The error paths are inconsistent.
- session.rs:5-11, regist.rs:5-13 and ctrl.rs:5-13 each document a "Flow driven by the caller", which is a call order callers just have to know (timeouts, `SEARCH_SLEEP`, `CTRL_CONNECT_DELAY`, retry three times). rp-core implements it twice, LAN in engine.rs and PSN in engine/remote.rs. A sans-IO `SessionDriver` state machine that emits "connect / send / wait until" would own that order.
- launch spec JSON (stream.rs:80-88) is one format string containing values that never vary (`"sessionId4321"`, `"bravia_tv"`, `"audioChannels":"5.1"`). It is fine as a wire constant, but the PS5 extras at stream.rs:70-78 are a fourth place where PS5 is special-cased (see F1).

## Special cases kept

- session.rs:281-282 `"5.0"` maps to `Ps4_9`: the console replies with a nonsense RP-Version, so this is console behaviour.
- session.rs:86-94 `nibble_char` maps a..f to 'k'..'p', which is a quirk of the reference encoding. Changing it would break pairing compatibility.
- discovery.rs:153 `SILENT_SENDS` and discovery.rs:369 `WAKE_PORTS`: measured PS5 behaviour (a source port being ignored). The retry by sending from other ports is needed.
- discovery.rs:204 and 334 `let _ = sock.send_to(..)`: errors from a send to a host with no listener are expected. Replies are what count.
- discovery.rs:226-231 swallow `ConnectionReset`: on Windows an ICMP port-unreachable shows up here. This is an OS quirk.
- takion.rs:1238 and 1342 `let _ = packet_mac(..)`: the packet type is fixed and sized by the encoder, so the error cannot happen. This is acceptable, but an `expect` with that reason would say more.
- takion.rs:1111 the first remote DATA seq is the remote tag, not `initial_seq_num`. This is protocol behaviour.
- takion.rs:1119 a duplicate INIT_ACK while COOKIE_SENT is skipped. This is protocol behaviour.
- ctrl.rs:361-364: a PS5 over RUDP expects one counter skipped. ctrl.rs:396-405: the PIN uses the previous counter. Both are console behaviour (but see Unattached: these belong in one policy).
- av.rs:155-160: the v12 audio haptics byte. av.rs:224-226: v7 key_pos is written in network order.
- rpcrypt.rs:225 `Ps5Unknown` uses the PS4 HMAC key, documented as a quirk. Keep it, but make it consistent with F1.
- stream.rs:260: undecodable messages are dropped, matching the reference behaviour.

## Restating comments (remove candidates)

- crates/rp-proto/src/ecdh.rs:48 "Local key pair."
- crates/rp-proto/src/rpcrypt.rs:30 "Crypt state: target, bright and ambassador keys."
- crates/rp-proto/src/rpcrypt.rs:46 "`bright_ambassador_ps4_pre10`. Returns `(bright, ambassador)`."
- crates/rp-proto/src/rpcrypt.rs:59 "`bright_ambassador`. Returns `(bright, ambassador)`."
- crates/rp-proto/src/rpcrypt.rs:247 and 253 (the same comment twice on encrypt and decrypt).
- crates/rp-proto/src/session.rs:105 "Init request path for a target."
- crates/rp-proto/src/session.rs:212 "Outcome of the session init request."
- crates/rp-proto/src/stream.rs:15 "Audio header size, in bytes."
- crates/rp-proto/src/stream.rs:68 "Launch spec JSON."
- crates/rp-proto/src/regist.rs:35 "Payload buffer size, 0x400 bytes." and 37 "Request header buffer size, 0x100 bytes."
- crates/rp-proto/src/regist.rs:128 "HTTP request header."
- crates/rp-proto/src/regist.rs:343 "Header followed by payload, as sent on the TCP stream."
- crates/rp-proto/src/regist.rs:470-471 (the doc comment sits above the `Headers` type alias, not above the function it describes).
- crates/rp-proto/src/ctrl.rs:214 "Ctrl request path."
- crates/rp-proto/src/takion.rs:163 "key_pos field offset for a packet base type." and 153 "MAC field offset for a packet base type."
- crates/rp-proto/src/takion.rs:220 "Byte helpers", 1003 "Starts the handshake by sending INIT."
- crates/rp-proto/src/gkcrypt.rs:168 "Identical to [`GkCrypt::decrypt`]." (remove along with the alias)
- crates/rp-proto/src/mic.rs:19 "`40 * 8 * rate / frame_size`." (restates the expression below it)
- crates/rp-proto/src/target.rs:23 "`RP-Version` header value." (borderline; the name already says it)

## Weak tests

- crates/rp-proto/src/target.rs `values_match_protocol`: repeats the implementation (asserts each enum discriminant equals the literal in the enum). The discriminants are never sent on the wire; only the order matters, and only one order assertion is meaningful.
- crates/rp-proto/src/mic.rs `bitrate_is_32k`: a constant expression check. It can fail only if the constant changes, and that is the very change it would want to allow on purpose.
- crates/rp-proto/src/stream.rs `hs(console)` test helper: `let _ = console;` (stream.rs:394) is a parameter that is never used. It is not a test, but it misleads readers of the handshake tests.
- crates/rp-proto/src/regist.rs `aeropause_ps4_pre10` and `pin_bright_ps4_pre10` (regist.rs:669, 674): they test rpcrypt internals (`aeropause_ps4_pre10`, `bright()`) from regist, and they duplicate the rpcrypt test vectors. `request_payload_ps4_pre10` already covers the behaviour. They are tied to internals.
- crates/rp-proto/src/discovery.rs `sweep_finds_fake_console_on_loopback` and `sweep_finds_a_console_that_answers_late`: they `return` silently (pass) when port 9302 is taken, so on a busy machine they can't fail.
- crates/rp-proto/src/discovery.rs `local_ports_are_tried_after_the_previous_one_wrapping`: it restates the range arithmetic with hard-coded 9303..9319 instead of checking behaviour (a fresh port is used after silence, which `probe_moves_to_another_local_port_when_one_is_ignored` already covers).
- crates/rp-proto/src/takion.rs `seqnum_16` and `seqnum_32` (takion.rs:1430, 1444): they test packet.rs functions through the takion re-export. They are not wrong, but they live in the wrong module.
- crates/rp-proto/src/ctrl.rs and session.rs request-bytes tests (`ps5_request_headers_and_counters`, `ps5_request_bytes`): they pin whole golden strings. That is valid as a wire-format check, but each one copies the `User-Agent` line separately (see F2).
- Not reviewed: tests in takion.rs 1430-2208 beyond their names, controller.rs, feedback.rs, senkusha.rs, fec.rs, frame.rs, hevc/tests.rs, tests/zero_alloc.rs, tests/input_contention.rs.

## Skipped (not read; turn cap)

- crates/rp-proto/src/frame.rs (1110 lines), hevc.rs (879), hevc/tests.rs, fec.rs (420), rpcrypt_tables.rs (tables only)
- the bodies of controller.rs (after line 60), feedback.rs (after line 40) and senkusha.rs (after line 120 except a grep)
- rudp.rs after line 440 (tests), regist.rs tests after line 700
- crates/rp-proto/tests/zero_alloc.rs, tests/input_contention.rs, testdata/*
- deslop-please and cargo check were not run
