# Check-1: rp-proto, rp-media, rp-audio, rp-net, rp-sys — 8077a09..HEAD

Read-only diff review against `.untangle/log.md`. No builds run (per brief).
Windows-only code (`crates/rp-media/src/windows/*`, COM paths) is diff-only: it cannot
compile on this host, matching the log's own W1b "UNVERIFIED" note (log.md:64).

## Claimed bug fixes, one per claim

### W1a (log.md:57) — rp-proto

1. **RP-Application-Reason took last duplicate header (others first)** — CONFIRMED.
   One parser now serves session/ctrl/regist (`5e78bb5`): `Headers::bytes` is
   `find` (first wins) at `crates/rp-proto/src/control/http.rs:91-94`, `reason()`
   goes through it at `http.rs:108-110`, and the doc at `http.rs:5` states the rule.
   Test asserts first-wins at `http.rs:186`.

2. **Reason code truncated in regist vs saturated in session** — CONFIRMED.
   Single implementation `saturate_u32(c_strtoul(v,16))` at `http.rs:108-110,114-116`,
   used by both paths: regist `crates/rp-proto/src/console/regist.rs:347`,
   session `crates/rp-proto/src/control/session.rs:158`.

3. **Mic header ignored AV version** — CONFIRMED.
   `crates/rp-proto/src/pad/mic.rs:39-40,66`: `header_len(target.av_version())`
   now sizes the header per AV version (was fixed).

4. **Invalid Takion version failed only at runtime** — CONFIRMED, with nuance.
   Version is now typed end-to-end: `Target::takion_version()` derives 7/9/12 from
   `AvVersion` at `crates/rp-proto/src/console/target.rs:145-153`, and
   `TakionConfig::new(tag, version: AvVersion)` at
   `crates/rp-proto/src/media/takion.rs:731` makes a bad `u8` unrepresentable.
   Nuance: base already returned `InvalidData` at connect
   (`8077a09:takion.rs:949`), so the gain is fail-at-construction, not a new check.

5. **Logged behaviour changes (log.md:58)** — CONFIRMED in code:
   bare CR/LF line splitting and empty-line skip (`http.rs:69-78`);
   non-UTF8 value = absent (`http.rs:98-101`); empty value is an error
   (`http.rs:84-86`); one-write regist request (`Request::bytes()` concat at
   `regist.rs:333-336`, single `write_all(&req.bytes())` at `crates/rp-core/src/pair.rs:86`).
   The log itself flags this one "unchecked on a console — LIVE CHECK NEEDED".

### W1b (log.md:62-64) — rp-media / rp-audio

6. **SinkStats::since silently carried totals for unlisted fields** — CONFIRMED.
   `since` is generated from the `sink_stats!` table (`942315b`):
   `crates/rp-media/src/lib.rs:235-276` — every field must be declared with a
   kind (`sum` subtracts, `now` keeps); an unlisted field cannot compile.
   `now`-kind retention is documented at `lib.rs:372-378`.

7. **Apple vs Windows/Android drop sums differed** — CONFIRMED (diff-only for Windows).
   One sum in `SinkCounters::snapshot`: `crates/rp-media/src/counters.rs:147-155`
   (`frames_dropped = waiting_idr + by_decoder + no_drawable + superseded`,
   where superseded includes `dropped_handover`), replacing Apple's private sum
   removed in `942315b`. Apple-only skips feed the same counter via
   `counters.rs:124-130` (`skip()` adds real drops to `DroppedNoDrawable`).

8. **AAudio->cpal fallback silent (now counted)** — CONFIRMED (`ecdf6fa`).
   `crates/rp-audio/src/device.rs:44`: `device_fallbacks.fetch_add(1)` before
   trying each later output; output openers are now only `Output::open`
   (`device.rs:14-18`, `aaudio.rs` AAudio impl). Display side honours the logged
   "only when N>0" at `crates/rp-audio/src/lib.rs:294-295`.

9. **NotMade counts indexed by hand-kept order** — CONFIRMED (`3df796d`).
   `crates/rp-media/src/pace.rs:188-236`: `NotMade` enum + `ALL` table with a
   compile-time-order assert (`pace.rs:235-236`); counts keyed by the enum cast
   at `pace.rs:244-251`.

10. **real_drop docs** — CONFIRMED.
    `crates/rp-media/src/skip.rs:69-87`: `is_real_drop`/`real_drops` defined once,
    used by snapshot (`counters.rs:126-130,147-155`); tests at `skip.rs:135-156`.

### W2b/W2c items touching these crates (log.md:75-76, 81-83)

11. **rp-media overrides parsed once; FRAMEGEN/UPSCALE=off honoured on Apple;
    debug.rp.* on Android** — PARTIAL. Parsing is unified and platform-neutral:
    `crates/rp-media/src/overrides.rs:79-89` (`off` -> `FrameGen::Off`/`upscale=false`),
    `debug.rp.*` lookup at `overrides.rs:120-126` (`7145335`). Consumption of
    `Overrides` by the Apple sink was not traced within budget — the "honoured on
    Apple" half rests on the commit, not on a line checked here.

12. **Windows on_physical_lan always false -> never woke** — CONFIRMED as written,
    edge case suspected (see defects). `crates/rp-net/src/path.rs:52-55`:
    `ifaddrs::list()` returning `None` now reads as on-LAN (`return true`), used by
    rp-core wake gate at `crates/rp-core/src/engine/reach/lan.rs:129` (`0645936`).
    Diff-only for Windows (no Windows compile here).

13. **Regist tmp file followed planted symlink -> random create-new** — CONFIRMED.
    `crates/rp-sys/src/atomic_file.rs`: `stage()` opens `create_new(true)` (`b8f92a4`),
    tmp name is `<name>.<pid>.<random>.tmp` (`tmp_path`), `Replace` renames over a
    symlink without following it (test in same file).

### W4 (log.md:87-90) — deferred cleanup

14. **Drop init_rpcrypt wrapper, dead Takion feedback senders, CtrlConfig::enable_keyboard,
    DropStrategy::Begin** — CONFIRMED (`1120d19`).
    `init_rpcrypt` and `SessionError::RpCrypt` gone from
    `crates/rp-proto/src/control/session.rs`; `enable_keyboard` field/branch gone from
    `ctrl.rs`; public `Takion::send_feedback_state/history` gone, internal
    `LocalCrypt` versions remain at `crates/rp-proto/src/media/takion.rs:792,799`
    behind `FeedbackTx` (`takion.rs:821,826`) — that is the surviving implementation,
    not a leftover copy. `DropStrategy` deleted and queue rewritten drop-new-only
    (test expectations updated in the same commit; log.md:101 closes it as moot).
    Grep for all four names across the five crates + callers: no hits outside the above.

15. **same_console_name rp-core -> rp-proto::discovery; rp-psn no longer ASCII-only** —
    CONFIRMED (`e947781`). Defined once at
    `crates/rp-proto/src/console/discovery.rs:14`; rp-core imports it
    (`crates/rp-core/src/regist_file.rs:6`), rp-psn playable uses it
    (`crates/rp-psn/src/devices.rs:69`). No second definition remains in rp-core.

16. **Every poison-tolerant lock -> rp_sys::lock (rp-media latency, android framegen,
    windows mailbox; own lock()s deleted)** — CONFIRMED for the named sites (`65f27c2`):
    `crates/rp-media/src/latency.rs` (record/percentile_us), `android/framegen.rs`
    Signal::raise/wait, `windows/mod.rs` Mailbox (diff-only) all call
    `rp_sys::lock` (`crates/rp-sys/src/lib.rs:10-12`); latency/mailbox `lock()`
    methods deleted in that commit. rp-proto keeps `lock_local` at
    `takion.rs:806-807` as the log states. Residuals: see defects F3.

17. **rp-proto regrouped console/ control/ media/ keys/ pad/ via #[path];
    module paths unchanged** — CONFIRMED (`e1a7bd3`).
    `crates/rp-proto/src/lib.rs:8-48` declares every module with `#[path]` and no
    folder modules; deslop wide-directory entry gone (only
    `long-file .../media/takion.rs` remains, `.harness/deslop-allow.txt:16`).

### Leftover duplicates claimed removed (log.md:59, 101; R2/R8)

18. **rp-media's own Codec** — CONFIRMED gone: `crates/rp-media/src/lib.rs:61`
    `pub use rp_proto::stream::Codec;` (`5c09fe6`).
19. **Windows decode copy** — CONFIRMED on host paths: shared
    `crates/rp-media/src/decode.rs` gated `windows|android|test` at
    `lib.rs:47-50` (`8f1f4f0`); Windows-side use is diff-only.
20. **Old rp-proto packet.rs / per-caller HTTP parsers** — CONFIRMED:
    `src/packet.rs` deleted, layout now `crates/rp-proto/src/media/packet.rs`;
    all `crate::packet::` uses point at the new module.

## Unlogged behaviour changes

- U1. **HTTP parser drops an unterminated last line and stops at first NUL**
  (`http.rs:69-78`). The W1a log lists only bare-CR/LF, non-UTF8, empty-value.
  A header block whose final line lacks a terminator now loses that header silently.
- U2. **`SessionError::RpCrypt` public variant (and its `From` impl) removed**
  in `1120d19` alongside the logged `init_rpcrypt` wrapper removal. Public API
  break; in-tree callers compile per the log's gate runs, but log.md never names it.
- U3. **atomic_file `Keep` fallback rename**: on filesystems without hard links,
  `Staged::put(Keep)` renames if the target is absent at that instant
  (`crates/rp-sys/src/atomic_file.rs`, `put` Keep arm) — a check-then-rename race
  the code comment itself acknowledges ("a file appearing in this gap is the only
  loss"). Not mentioned in log.md's W2c entry.
- U4. **`Counters` -> table counts on Apple**: snapshot now derives
  `frames_dropped` including handover in the shared formula (claim 7). Logged as
  the drop-sum fix; noted here only because Apple's reported `frames_dropped`
  total changes value for existing users (that is the intended fix).

## Suspected defects

- F1. **W4 "every poison-tolerant lock" overstates** (minor): `lock_briefly`
  (try_lock + retry, poisoned -> inner) remains hand-rolled at
  `crates/rp-media/src/apple/present.rs:1260-1270`, and condvar `wait_timeout`
  poison handling remains at `present.rs:1144`, `apple/framegen.rs:291,393`.
  The log carves out condvar waits explicitly; `lock_briefly` is not mentioned.
  Semantics differ from `rp_sys::lock`, so this is a claim-precision issue,
  not a behaviour bug.
- F2. **on_physical_lan Windows edge** (suspected, diff-only): `path.rs:52-55`
  returns `true` only when `ifaddrs::list()` is `None`. A successful-but-empty
  list on Windows would still read as off-LAN and refuse the wake — the exact
  bug `0645936` claims to fix. Whether Windows `ifaddrs` returns `None` or an
  empty list cannot be verified without a Windows target (not installed, log.md:64).
- F3. **Claim 11 half unverified**: Apple consumption of `Overrides`
  (FRAMEGEN/UPSCALE=off actually reaching the Apple sink) not traced; only the
  unified parser at `overrides.rs:79-89` was verified.
- F4. **U3 race** above doubles as a (documented-in-code, unlogged-in-log) defect
  candidate for the `Keep` path used by pairing saves.
- F5. **U1 silent header drop**: if a console ever sends a final header without
  trailing CRLF inside the 512-byte header window, it is now ignored rather than
  erroring — parser leniency asymmetry worth a conscious decision.

No wrong cfg, dropped error handling, or changed on-disk/wire constants were
found in the host-compiled crates within this budget; Windows files
(`windows/mod.rs`, `windows/decode.rs`, `windows/present.rs`) were reviewed by
diff only and carry the log's existing UNVERIFIED status.

VERDICT: 5 findings
