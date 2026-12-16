# Glossary

Domain terms for the Couchjet engine. Protocol terms (Takion, Senkusha, Ctrl, IDR) are defined in `docs/protocol/`.

- **Stream**: one streaming attempt after the session handshake: from the UDP bind to the DISCONNECT. An rp-core module (`stream/`) with no IO and no clock of its own: `step(now_us, input)` takes a `Tick`, a `Datagram` or a `Halt` and returns the next wake time or `Ended`, and every exit goes through one close (input stopped, DISCONNECT if owed, Takion closed, last sample). It calls out only through a `StreamIo`. It has two layers:
  - **Link**: Takion, the stream handshake, heartbeats, congestion control and the DISCONNECT. It delivers decrypted AV and STREAMINFO upward. Unrelated to the public `Link` enum (wired or Wi-Fi).
  - **MediaRx**: frame assembly, FEC, loss concealment, audio, haptics, IDR pacing and the stream's network counters, fed with decrypted video and audio messages. Corrupt-frame reports and IDR requests leave as asks, which Stream passes to Link. Merging the counters with sink stats is the live adapter's job.
- **StreamIo**: the trait Stream calls out through. Eleven methods: `transmit`, `frame`, `audio`, `haptics`, `configure`, `event`, `sample`, `connected`, `closing`, and the inbound `needs_idr` and `mic`. The controller's way in is the input handle given in `connected`, so three things come in: `needs_idr`, `mic` and that handle. The live adapter sends to the socket and the decoder; rp-bench's `CountIo` counts. No copies or allocation on the per-packet calls.
- **Recording**: a capture for `rp-bench`, taken where Link hands messages to MediaRx: the media settings, STREAMINFO, the connect time, each decrypted AV packet, the `needs_idr` edges, the asks MediaRx raised and the live totals, with µs timestamps from the stream's start. Never raw datagrams, MACs or key material. Made only with `rp play --record <file>` (`Tuning::record`); it holds the user's game video and audio, so it stays local (`*.rprec` is git-ignored). Format: `stream/recording.rs`.
- **Replay**: `recording::replay` drives a MediaRx from a Recording on the recording's own time, with no clock and no network. Corrupt asks must match the live ones one for one; IDR asks match in count only, because the live Tick times are not recorded. `rp-bench count` runs it; CI replays a seeded synthetic recording against golden counters.
- **IdrGate**: the pure rule on the Apple submit thread for when to drop access units until an IDR arrives and when to ask the console for one.
- **DrawableLedger**: the pure count of Metal drawables in flight. It decides Draw, Wait, Drop or probe a stuck layer. Only the link and direct present modes remain.
- **DueVerdict**: the pure framegen show-time rule next to `pace.rs`. It decides whether to present a due frame or drop it as late, a handover, hidden or superseded.
- **Lifecycle**, **MicLine**, **InputLine**: the owners of rp-core's cross-thread session state, behind `Inner`'s methods (`state.rs`):
  - Lifecycle: stop and ended. Stopping also wakes the InputLine, and ending pushes `Ended`.
  - MicLine: the mic state, its lock-free open flag and the frame queue.
  - InputLine: the controller queue and its condvar.
