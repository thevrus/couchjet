# Glossary

Domain terms for the Couchjet engine. Protocol terms (Takion, Senkusha, Ctrl, IDR) are defined in `docs/protocol/`.

- **Stream**: one streaming attempt after the session handshake: from the UDP bind to the DISCONNECT. It is planned as an rp-core module with no IO of its own: `step(now_us, input)` drives it and it calls out through a `StreamIo`. It has two layers:
  - **Link**: Takion, the stream handshake, heartbeats and congestion control.
  - **MediaRx**: frame assembly, FEC, audio, loss tracking and per-second stats, fed with decrypted video and audio messages.
- **StreamIo**: the trait that Stream calls out through: `frame`, `configure`, `audio`, `event` and `transmit`. The live adapter sends to the socket and the decoder. The replay adapter counts. No copies or allocation.
- **Recording**: a capture for `rp-bench` of the decrypted video and audio messages, with µs timestamps, taken after Takion. It never holds key material.
- **IdrGate**: the pure rule on the Apple submit thread for when to drop access units until an IDR arrives and when to ask the console for one.
- **DrawableLedger**: the pure count of Metal drawables in flight. It decides Draw, Wait, Drop or probe a stuck layer. Only the link and direct present modes remain.
- **DueVerdict**: the pure framegen show-time rule next to `pace.rs`. It decides whether to present a due frame or drop it as late, a handover, hidden or superseded.
- **Lifecycle**, **MicLine**, **InputLine**: the planned owners of rp-core's cross-thread session state, replacing pub fields on `Inner`:
  - Lifecycle: stop and ended.
  - MicLine: the mic state, its lock-free open flag and the frame queue.
  - InputLine: the controller queue and its condvar.
