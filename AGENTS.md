<!-- harness:commands:start -->
## Commands

Maintained by harness-factory from `.harness/config.json`. Edit the config and re-run the installer instead of editing this table.

| Task | Command |
| --- | --- |
| Setup | `cargo fetch` |
| Build | `cargo build --workspace && xcodebuild -project apps/apple/Couchjet.xcodeproj -scheme Couchjet build` |
| Test | `cargo test --workspace` |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` |
| Typecheck | `cargo check --workspace` |
| Run | `cargo run -p rp-cli -- play` |
<!-- harness:commands:end -->

<!-- harness:context:start -->
## Things you cannot find in the code

<!-- Written once by harness-factory and never overwritten. Answer briefly; delete a prompt you cannot answer yet. Do not describe what the code already shows. -->

- Pairing keys live in `~/.config/rp`. Never print them, and never overwrite the existing pairing. Pairing a new console needs a person to read the PIN off the PS5 screen.
- The test PS5 (address in the `ps5-test-console` memory, or `rp discover`) takes one client at a time. It returns 403 (busy) for 10 to 14 s after any client disconnects (measured 2026-11-28), so wait 15 s before reconnecting; `rp` itself retries busy for 14 s. Ask before connecting when other sessions are active.
- The PS5, the iPad and the phone are one queue: one session at a time drives any of them (connects, or launches over `devicectl`/`adb`, which force-quits another session's run). Get a slot from the session that holds the queue before using any of them, and tell it when you're done.
- Use `RP_MEDIA_MAX_DRAWABLES=3` for live runs until a 2-drawable run proves 0 drops over 30 s.
- Several Claude sessions often work here at once, each owning crates (rp-media/rp-net; rp-proto/rp-cli/rp-core/rp-psn/docs; rp-ffi/rp-mic/apps/apple). Check with the owner before editing another session's files.
- Controller-in-hand checks (rumble, adaptive triggers, mic) and visual picture checks need a person.
- Before building or changing UI in `site/`, read `site/DESIGN.md`.
<!-- harness:context:end -->

## Code structure

- Run `deslop-please --allow .harness/deslop-allow.txt` (needs `rustup component add rust-analyzer`) so only new errors fail. The baseline lives in `.harness/deslop-allow.txt` (44 diagnostics on 2026-12-01). It isn't a hook or a build check yet.
- These field leaks are kept on purpose because the accessor is the right interface: `Ctrl::out` (`take_outgoing` is the sans-IO output drain), `RudpChannel::read_timeout` (mirrors `TcpStream` and implements `CtrlIo`), `VtMetalSink::synchronous` (example-only mode toggle), `Inner::link` and `Inner::ps4` (single-writer atomic flags set by the shell), `rp_audio::Shared::muted` (`AudioControl::set_muted` is the cross-thread mute switch).
- Fix what it flags from first principles; don't make mechanical moves just to hide an error.
    - `module-cycle` and `tangle`: what is the intended layer of abstraction? Which module belongs on which layer?
    - `field-leak` and `shallow-module`: why do these fields or functions exist at all, and how are they used? Can they hide behind a narrow interface? Fix the leaks of one type together, not one at a time.
    - Draw a diagram of the current and proposed structure for the user.
