# Problems: rp-media and rp-audio (dispatch 3)

Read-only pass, cut short by the turn cap. Files read in full or in their relevant parts: rp-media `lib.rs`, `skip.rs` (1-120), `windows/mod.rs` (1-420), `apple/mod.rs` (505-570, 740-900), `apple/present.rs` (40-135, 685-700, 1275-1310), `apple/framegen.rs` (1-200, 705-759), `android/framegen.rs` (1-200, 280-345, 595-718), `android/mod.rs` (340-430, 600-630), and every module's doc header. rp-audio: `lib.rs`, `output.rs`, `aaudio.rs`, `haptics.rs`. Not read: see the skipped list in the reply. Git history here is shallow: `rp-media/src/lib.rs` has 8 commits, and 7 of them also touch `rp-ffi/src/lib.rs`.

## Fixes

### F1. One counter table per sink kind, with the snapshot, `since`, the sums and the log line generated from it
Today a new `SinkStats` field has to be added by hand in up to seven places. Instead, declare each counter once, with its kind (`sum`, `last`, `max`, `percentile`, `flag`), its log key and the platforms that fill it. One macro, or a small `Counter` enum indexed like `SkipCounts`, would then generate:
- the struct
- `since` (kind `sum` subtracts, the other kinds carry over)
- one `impl Display for SinkStats` (the video log line, as `AudioStats` already has)
- the `frames_dropped` sum

The backend `Counters` become one shared `SinkCounters` type in a neutral module (see F2). Apple adds only its extras (skips, claim histogram, handover). Do the same for rp-audio's `Shared`/`AudioStats`. This crosses into rp-ffi, which drops its hand-written `video ...` format string, and its test.
- **P1** `crates/rp-media/src/lib.rs:409` `SinkStats::since` lists about 30 fields by hand, with `..*self` as the fallback. A new counter that is left out of the list carries its total forward silently, so per-interval reports show cumulative values, and no compile error flags it.
- **P2** `crates/rp-media/src/windows/mod.rs:330-406` (`Counters::snapshot`) and `crates/rp-media/src/apple/mod.rs:813-866` both compute `frames_dropped = waiting_idr + by_decoder + no_drawable + superseded`. The rule itself is defined only in a doc comment, at `lib.rs:249`. If one backend changes its sum, the platforms silently disagree. Apple also folds `dropped_handover` into `dropped_superseded`, and the other backend does not.
- **P3** Two `Counters` structs (`windows/mod.rs:~300` and `apple/mod.rs:756`) duplicate 25 of the same atomics with different names (`sessions` against `sessions_created`, `on_glass` against `frames_on_glass`), and each has its own `record` helper (`windows/mod.rs` `Counters::record`, `apple/mod.rs:868`). The Android sink and its framegen reuse the Windows one.
- **P4** `crates/rp-ffi/src/lib.rs:746-753` formats the `video ...` log line field by field, and `rp-ffi/src/lib.rs:1112` (test `diagnostics_has_engine_video_and_audio_lines`) pins its exact text. The co-change data shows 7 of the 8 commits to `rp-media/src/lib.rs` also edit rp-ffi. `AudioStats` already owns its own `Display` (`rp-audio/src/lib.rs:163`), so the two sinks follow two conventions.
- **P5** `crates/rp-media/src/skip.rs:107-116` `log_fields` leaves out `Settling` only so that positional log fields keep their places. rp-ffi then prints `skip_settling` separately (`rp-ffi/src/lib.rs:751`). That is a hidden ordering contract between the two crates.
- **P6** `crates/rp-media/src/apple/mod.rs:849-850`: `snapshot` writes `layer_probes: 0` and `layer_recoveries: 0`, and `stats()` overwrites them afterwards (`apple/mod.rs:557-561`). A caller of `Counters::snapshot` other than `stats()` gets zeros: an order of calls that callers just have to know.
- **P7** `crates/rp-audio/src/lib.rs:306-410`: each audio counter is listed four times (the `Shared` field, `Shared::new`, `snapshot`, the `AudioStats` field) and a fifth time in `Display`. `device_fast` is a magic `AtomicU8` (0 unknown, 1 denied, 2 granted), decoded at `lib.rs:404-407` and encoded at `aaudio.rs:304`.
- **P8** `SinkStats` (`lib.rs:239-370`) carries many fields that hold only on Apple, or on Apple and Android ("Apple; 0 elsewhere", 12 of them). Platform-specific facts leak into the neutral type, and every consumer prints zeros for the other platforms.

### F2. Move the codec-neutral decode pieces out of `windows` into a neutral module
Create `crate::decode` (or `annexb::rewrite`, `gate`, `counters`, `mailbox`) for `mf_input_au` (renamed `annexb_input_au`), `Step`/`step` (the IDR gate), `Counters`, `fourcc` and `Mailbox`. `windows` then compiles only on Windows, and tests run the neutral module on every host. Android and Windows depend on the neutral layer, not on each other.
- **P9** `crates/rp-media/src/lib.rs:38-43` compiles `pub mod windows` on Android and in tests, with `#[cfg_attr(target_os = "android", allow(dead_code))]`, because `android/mod.rs:51` and `android/framegen.rs:64` import `crate::windows::{Counters, Step, fourcc, mf_input_au, step}`. A change to a Media Foundation helper ripples into Android, and the `allow(dead_code)` hides real dead code on Android.
- **P10** The IDR gating rule is in `windows/mod.rs:87-104` (`Step`/`step`), and Apple has its own `IdrGate` (GLOSSARY: "IdrGate on the Apple submit thread"). There are two implementations of "drop non-IRAP while waiting for an IDR", and they can disagree on what counts as an IDR. (Apple's gate was not read in full; see uncertainties.)

### F3. One typed media-settings value for every switch, set through one API, with the env and `debug.rp.*` overrides parsed in one place
Add `rp_media::Settings { framegen: Off|Game30|Always, upscale: Off|Auto|Forced, deband, chroma, sharpen, max_drawables, present_mode, refresh_hz, ... }` and `Settings::with_overrides()`, which reads `RP_MEDIA_*` (or the Android properties) once, with one vocabulary for all platforms. The sink receives it through `VideoSink::apply(settings)`. Apple stops reading CALayer key-value strings (KVC). The Swift app and the Android app call one rp-ffi setter. This crosses into apps/apple (`VideoLayer.swift`) and rp-ffi.
- **P11** The CALayer KVC keys `"rpFrameGen"`, `"rpSharpen"`, `"rpUpscale"`, `"rpDeband"`, `"rpChroma"` and `"rpRefresh"` are string literals on both sides: `crates/rp-media/src/apple/present.rs:741,742,786,981,1515,1522` and `apps/apple/Sources/Views/VideoLayer.swift:61,63,64,120,121,127`. A typo or rename on either side silently turns a feature off. The value types (Bool, and Double for `rpRefresh`) are also a convention only.
- **P12** The same setting reaches the sink through two channels: frame generation and upscaling are layer KVC on Apple but typed calls on Android (`McSink::set_frame_generation` and `set_upscale`, through rp-ffi). Adding a setting means a change in two shapes.
- **P13** `RP_MEDIA_FRAMEGEN` is parsed twice, with different vocabularies. `apple/framegen.rs:159,163` accepts `1` and `always`. `android/framegen.rs:104-110` also accepts `off`. Each file declares its own `const ENV` (`apple/framegen.rs:68`, `android/framegen.rs:67`).
- **P14** `RP_MEDIA_UPSCALE` means `metalfx` on Apple (`apple/present.rs:130,631`) and `sgsr`/`off` on Android (`android/mod.rs:651`). It is one variable with values per platform, documented only in `docs/android-upscaling.md:141`.
- **P15** Env vars are read at about 12 call sites spread over `apple/present.rs` (49-130, 576, 626-631, 1654-1664), `apple/mod.rs:120,522`, `apple/hud.rs:50,153` and `apple/framegen.rs:73,392`. Only Android has a `setting()` helper (`android/mod.rs:195`). Some are read once per sink and some per frame, and a reader cannot see which.

### F4. One frame-generation driver shared by Apple and Android
Both drivers already share `Pacer` and `Detector`. Lift the rest into `pace`:
- the format-fit rule (`fits(&VideoFormat)`)
- the mode parse (via F3)
- the `Report` counters, and one `Display` for the progress line
- `NotMade`'s counts, as `[u32; NotMade::COUNT]` with a `name()` per variant, as `skip.rs` does

The platform modules keep only the picture making and the threads.
- **P16** The "can generate" rule (8-bit SDR, at most 1920x1080) is code on Android (`android/framegen.rs:113-115`, `fits`) but on Apple appears only in a doc comment (`apple/framegen.rs:16-17`). Raising the limit on one platform leaves the other out of step.
- **P17** Two `Report` structs (`apple/framegen.rs:710-759` and `android/framegen.rs:599-718`) count the same things under different names (`paused` against `rests`). They print different progress lines (stderr against logcat), with `REPORT_EVERY = 300` duplicated (`apple/framegen.rs:87`, `android/framegen.rs:84`).
- **P18** `android/framegen.rs:618` `why: [u32; 7]`, indexed by `why as usize` (line 674) and destructured as `[unable, off, resting, gap, cut, still, after_repeat]` (line 701), silently depends on the declaration order of `pace::NotMade` (`pace.rs:186-202`). A new variant breaks the index or shifts every label.

### F5. One Android decoder output loop, parameterised by what happens to a decoded buffer
- **P19** `android/mod.rs:359-430` (`drain`) and `android/framegen.rs:289-339` (`drain`) duplicate the dequeue loop: the EOS branch, the decoded and software counters, the format-changed width and height, the `dead` latch and the `Err(_) => sleep(OUTPUT_WAIT)` back-off. The second points at the first in a comment ("As in `super::drain`"). A fix to error handling has to be made twice.

### F6. One shared audio device sink; the Android and cpal back-ends supply only "open a stream that calls `mixer.fill`"
- **P20** `rp-audio/src/output.rs:80-111` (`CpalSink`) and `rp-audio/src/aaudio.rs:162-200` (`AAudioSink`) repeat the same configure skeleton (parse, drop the stream, new ring, `Playout::new`, open, store `tx`) and identical `control`/`stats` bodies. `push_packet` (`output.rs:115`) was already pulled out to share. `AAudioSink` also wraps a whole `CpalSink` as its fallback (`aaudio.rs:142,178`), so `push` dispatches twice.
- **P21** `rp-audio/src/aaudio.rs:177` `Err(_) =>` swallows why AAudio failed to open and falls back to cpal. Nothing is counted or logged, so a device that never gets the low-latency path cannot be told apart in the stats (`device_fast` stays `None`, which looks like "not Android").

### F7. Separate haptics state from the audio `Shared`
Give haptics its own `HapticsControl` (switch, gain, watcher handle). The engine hands out both handles, and `AudioControl` stops carrying haptics.
- **P22** `rp-audio/src/lib.rs:309-315,221-238`: `Shared` (the audio counters) holds `haptics_on`, `haptics_gain_bits` and `haptics_watcher`, and `AudioControl` exposes haptics setters. `haptics.rs:242,310,543` reach in through `control.0.haptics_watcher` and `control.0.wake_haptics()`. Audio and haptics change for different reasons but share one struct and its tuple field.

### F8. Let rp-media take rp-proto's codec, or let rp-proto own one codec type
The doc at `rp-media/src/lib.rs:18-19` says rp-media deliberately avoids depending on rp-proto. If that is to stay, move `Codec` (and `AUDIO_HEADER_SIZE` plus the audio header parse) into a tiny shared `rp-types` crate that both use. This crosses into rp-proto and rp-core.
- **P23** `rp-media/src/lib.rs:51-70` `Codec` duplicates `rp-proto/src/stream.rs:25-34` variant for variant, with the predicates named differently (`is_hevc` against `is_h265`). The mapping is `rp-core/src/engine.rs:136`. A new codec (for example AV1) needs edits in three crates.
- **P24** `rp-audio/src/lib.rs:54` `AUDIO_HEADER_SIZE = 14` duplicates `rp-proto/src/stream.rs:16`. rp-audio's own copy has no users outside the crate. `AudioFormat::parse` (`rp-audio/src/lib.rs:75`) is the only reader of the layout, and `MIC_AUDIO_HEADER` (`rp-proto/src/stream.rs:22`) encodes the same layout by hand.

### F9. Narrow rp-media's public surface
Make `pace`, `dedup`, `motion`, `latency`, `upscale`, `color` and `sps` `pub(crate)`. Keep public only what callers use: `annexb::ParamSets` (rp-cli `stream_cmd.rs`), `skip` (rp-ffi; replace that use via F1), and the sinks. Do the same for rp-audio's `haptics` internals.
- **P25** `crates/rp-media/src/lib.rs:24-33`: these 7 `pub mod`s have no user outside the crate (grep over `crates/`, apps and examples). Their pub structs and consts (`pace::MAX_DUE`, `GENERATED_LATE`, `REAL_WAIT`, `EXTRA`, and others, `pace.rs:541-565`) are API in name only. Every tuning change is a "public API change".
- **P26** `rp-audio/src/haptics.rs:38-57,68,74`: `HAPTICS_RATE`, `PREFILL`, `MAX_QUEUED`, `ACTUATOR_CHANNEL`, `Frame`, `frames`, `is_dualsense` and `Renderer` are `pub`. The only external use is `HapticsOut` (rp-core `engine.rs:1079`, `live_io.rs:11`).
- **P27** `rp-audio/src/lib.rs:56` `pub const MAX_PACKET` has no external user. The same goes for `pub use output::CpalSink` and `AAudioSink` (`lib.rs:48-51`): rp-core uses only `open_default` and `NullAudioSink`.

## Unattached problems
- **P28** `crates/rp-media/src/android/mod.rs:216,223` writes `framelog decoded pts=.. ns=..` and `framelog queued pts=.. desired=..`, which `tools/android-glass/glass.py:36-37` parses with regexes. That is a cross-language format link with no shared definition or test.
- **P29** `crates/rp-media/src/apple/pip.rs:35-37`: a process-wide `static RENDERER` and `GENERATION`, set by rp-ffi (`rp_media::apple::pip::set_renderer`) and read by every sink. It is a global set by another module, and its own doc admits the global exists to avoid threading the value through rp-core. Two sinks at once (the CLI and tests) would share it.
- **P30** `crates/rp-media/src/skip.rs:81,125`: `self.0[reason as usize]` depends on the order of `Skip::ALL` (line 39) matching the enum's declaration order, by hand. Reordering either silently mislabels counts. A test or `const` assert is missing.
- **P31** `crates/rp-media/src/skip.rs:84-85` (doc of `real_drops`) and `lib.rs` (doc of `dropped_no_drawable`, about line 256) say "every reason but `GeneratedLate`", but `is_real_drop` (`skip.rs:70-72`) also excludes `Settling`. The docs repeat the rule by hand and have drifted.
- **P32** The Android minimum API level is restated in three manifests: `rp-media/Cargo.toml` (`api-level-30`, "the app's minSdk"), `rp-audio/Cargo.toml` (`api-level-28`, "minSdk is 30") and the app's Gradle file. Raising minSdk needs edits in three places that nothing checks.
- **P33** `crates/rp-media/src/apple/mod.rs:522-523`: `RP_MEDIA_LAZY_SESSION` decides whether `configure` builds the decoder early, and the error is dropped with `let _ = self.ensure_session()`. It is a parameter for one diagnostic workflow inside the general `configure`.
- **P34** `crates/rp-media/src/apple/present.rs:64-70` `default_present` reads the layer's `rpFrameGen` once per sink to pick `link` or `direct` on iOS. Frame generation therefore couples to the present mode, and toggling it mid-stream takes effect only on the next stream (documented, but hidden from the Swift side that sets the flag).
- **P35** `crates/rp-audio/src/lib.rs:257-267` `open_default`: on Android the sink never falls back to `NullAudioSink` (AAudio, then cpal, then a configure error), while on desktop a missing device yields `NullAudioSink` at construction. The platforms behave differently on "no device", and the difference is inside one function under `cfg`.

## Special cases kept (needed by the system, with reason)
- `rp-audio/src/aaudio.rs:111-133` `OwnedStream::drop` waits up to 200 ms, then leaks the stream instead of closing it: ndk 0.9 unwraps the close result and a release build aborts on panic (a documented OS and library quirk).
- `rp-audio/src/aaudio.rs:307` `let _ = wait_for_state_change(Starting, 2 s)`: a best-effort wait; the stream runs either way.
- `rp-audio/src/haptics.rs:215` `let _ = self.tx.push(f)`: the ring is full only when the device stopped pulling, so dropping is correct (commented).
- `rp-audio/src/haptics.rs:264` `park_timeout(POLL)` every 2 s while no pad is open: needed to pick up a pad plugged in mid-session, as there is no hot-plug event in cpal.
- `rp-audio/src/haptics.rs:306-311` `try_lock` in the device callback, else silence: a real-time callback must not block.
- `rp-audio/src/haptics.rs:315-319` error callback ignores `Xrun`: a glitch, not a lost device.
- `rp-media/src/apple/present.rs:1281-1290` `lock_briefly`, 20 tries of 100 µs sleep: the decode callback must not block on the presenter lock; it gives the frame up instead.
- `rp-media/src/apple/present.rs:1300,1574`, `apple/mod.rs:921` `catch_unwind` around Metal and VideoToolbox callbacks: a panic must not unwind into a system thread.
- `rp-media/src/apple/present.rs:1644` `sleep(LINK_POLL)` when no run-loop source is attached: avoids spinning.
- `rp-media/src/android/mod.rs:413-425` and `framegen.rs:329-337` `Err(_)`, count once, then `sleep(OUTPUT_WAIT)`: backs off on a dead codec; `submit` restarts at an IDR. (Kept, but duplicated: P19.)
- `rp-media/src/android/mod.rs:374,394,422,429` `let _ = release_output_buffer(.., false)`: dropping a frame we do not render; a failure there has no recovery.
- `rp-media/src/android/mod.rs:618-624` `flush` polls `eos` every 1 ms for up to 2 s: there is no completion callback, and `AMediaCodec_flush` would cancel the output thread's dequeue (commented).
- `rp-media/src/windows/decode.rs:309-310` `let _ =` on FLUSH and END_STREAMING during teardown: best effort on drop.
- `rp-media/src/windows/present.rs:306` `let _ = MakeWindowAssociation(NO_ALT_ENTER)`: cosmetic.
- `rp-media/src/apple/present.rs:695` `.ok()` on the copy pipeline: the upscale path is optional; without it the plain path draws.
- `#[ignore]` benchmarks: `apple/present.rs:1757,1802,2267`, `apple/hud.rs:358`, `rp-audio/src/playout.rs:984,1050`. These are timings and slow simulations, run by name; they are not checks.
- `rp-audio/src/lib.rs:212,233` NaN handling for volume (to 0) and haptics gain (to 1): deliberate, documented defaults.
- `rp-media/src/apple/present.rs:64-70` iOS defaults to `link`, the Mac to `direct`: a measured iPad result (12.5 % drops on `direct`), recorded in the comment.

## Restating comments (file:line list)
- `rp-audio/src/lib.rs:53` "Size of the audio header in bytes." (restates the const name).
- `rp-audio/src/lib.rs:327,329,331,333,335` "f32 bits." repeated five times; a wrapper type would say it once.
- `rp-audio/src/lib.rs:249` "Mute and volume handle for any thread." on `control()`: it now also carries haptics, so it is stale as well as restating.
- `rp-audio/src/output.rs:16` "Device buffer to ask for, in frames (5 ms at 48 kHz)." repeats `request_device_buffer`'s own doc at line 41.
- `rp-audio/src/aaudio.rs:26` doc of `burst_or_fallback` restates the body.
- `rp-audio/src/aaudio.rs:252` "Buffer tuning: one burst more per new underrun" restates `grown_buffer_frames`' doc (aaudio.rs:39).
- `rp-media/src/windows/mod.rs:73` `break; // cannot happen: convert_au wrote both` is fine. The comment at `windows/mod.rs:70` "`convert_au` wrote 4-byte big-endian lengths; each becomes a 4-byte start code" restates the loop.
- `rp-media/src/lib.rs:285-288` "Time the caller spent inside `submit`: last call, sum..." and the similar triples at 289-296: these restate the field names (`last_`, `_sum`, `max_`).
- `rp-media/src/apple/mod.rs:765-783` `/// [`SinkStats::xxx`].` doc lines on Counters fields (`max_claim_to_shown_us`, `framegen_uncounted`, `framegen_left_out`, `replaced_held`, `generated`, `framegen_behind`): pointers that only say "same as the field name".
- `rp-media/src/android/framegen.rs:83` and `apple/framegen.rs:86` "Real frames between two lines of the progress report" (restates `REPORT_EVERY`).

## Weak tests (file:test name, which kind, why)
- `rp-media/src/lib.rs` `codec_maps_to_colour_and_pixel_format`: **repeats the implementation**. It asserts the two-arm `match` and the `bit_depth > 8` branch literally; it cannot catch a real decode or colour bug.
- `rp-media/src/lib.rs` `stats_averages_and_windows`: **tied to internals and incomplete**. It checks `since` for 3 hand-picked fields. It would not catch a new counter missing from `since` (P1), which is the bug that actually happens there.
- `rp-ffi/src/lib.rs:1112` `diagnostics_has_engine_video_and_audio_lines`: **tied to the format**. It pins the exact positional log text, so every new counter edits the test. It checks no behaviour beyond the string.
- `rp-audio/src/lib.rs` `sinks_are_send`: **cannot fail at run time**. It is a compile-time check written as a test, and `output.rs:62-65` already has the same `const _` assert for `CpalSink`.
- `rp-audio/src/lib.rs` `control_clamps_and_mutes` and `haptics_gain_defaults_to_full_and_clamps`: **repeat the implementation** (the `clamp` and NaN arms, value for value).
- `rp-audio/src/lib.rs` `stats_line_splits_app_and_platform_latency_on_aaudio_only`: **tied to the format**. It pins the exact log suffix.
- `rp-audio/src/haptics.rs` `names`: **repeats the implementation**. It is the two `contains` strings back again, and it does not cover the DualShock 4 rejection by channel count that the doc describes.
- `rp-audio/src/haptics.rs` `takes_frames_only_while_the_device_runs_and_haptics_are_on`: **tied to internals**. It flips `state.active` and `state.failed` directly instead of driving the watcher, so it tests the flags' conjunction, not the behaviour.
- `rp-audio/src/haptics.rs` `the_watcher_keeps_the_device_closed_while_haptics_are_off`: **timing-based**. `sleep(100 ms)` plus `eventually` polling is slow, and the "0 opens" assertion passes trivially if the watcher simply has not run yet.
- `rp-audio/src/aaudio.rs` `queued_and_buffer_ms`: **repeats the implementation** (one-line arithmetic, value for value).
