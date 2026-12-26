# Web client spike: plan and wire contract

Status: built 2026-12-19 as a LAN spike and verified offline in demo mode. The last live step (a headed run against the PS5) is still open. The agent is `crates/rp-web/`. The player is TypeScript with Vite, Zod and Hono under `web/player/`. Section 3 is the contract between them. If either side needs a change, change this file first.

Hard rules for both builders:

- Never connect to the PS5 and never run `rp play`, `rp discover` or `rp-web play` during the build. The console, iPad and phone are one queue held by other sessions. All checks use `--demo`.
- Never print, log or copy anything from `~/.config/rp`.
- Do not edit rp-cli, rp-core, rp-proto, rp-media or rp-net.
- No semicolons in UI copy or docs. Do not name other Remote Play apps in any file.

## 1. Why

The goal is to play from a college PC in Chrome with nothing installed there. A small agent on a home machine holds the pairing and speaks the console's protocol, and the browser only decodes, draws and reads a gamepad. Before any of the internet parts are built, this LAN spike answers one question: how much delay does a browser add compared with the native apps? Signalling and relay through Cloudflare come later. The facts that shape the design: Cloudflare Workers have no outbound UDP, so a Worker can carry signalling but can never be the agent. Cloudflare TURN is free for 1,000 GB a month and then costs $0.05 per GB. WebGPU has no `desynchronized` flag, so the player draws with WebGL2. `desynchronized` works for 2D and WebGL canvases in Chrome on Windows and ChromeOS only, so numbers measured on a Mac do not include that gain.

## 2. Architecture of the spike

```mermaid
flowchart LR
  PS5["PS5"] -- "Takion (UDP)" --> CORE["rp-core Session<br/>rx, decrypt, FEC, assembly"]
  DEMO["--demo file.h264<br/>60 fps pacer"] --> SINK
  CORE -- "VideoSink::configure / submit" --> SINK["ForwardSink<br/>no decode"]
  SINK -- "bounded queue (4 frames)" --> RTC["rtc task<br/>str0m + one UDP socket"]
  RTC -- "DataChannel video<br/>unordered, no retransmit" --> PLAYER["Player in Chrome<br/>WebCodecs, WebGL2"]
  PLAYER -- "DataChannel control<br/>reliable, ordered" --> RTC
  RTC -- "set_controller, IDR flag" --> CORE
  HTTP["axum: static files + /ws"] <-- "offer, answer, candidates" --> PLAYER
```

- One process, `rp-web`. A tokio runtime runs the HTTP and WebSocket server and one rtc task that owns the UDP socket and the current `str0m::Rtc`. rp-core keeps its own threads.
- `ForwardSink` implements `rp_media::VideoSink`. It never decodes. `configure` stores the header and bumps `config_id`. `submit` copies the access unit into a queue with `try_send` and never blocks rp-core's decode thread. A full queue drops the frame and asks for an IDR.
- One browser at a time. A new offer replaces the current peer.
- Demo mode feeds the same `ForwardSink` through the same trait calls, so everything after the sink is identical to a live session.
- Audio is out of scope. `play` starts the session with `Tuning { no_audio: true, .. }`.
- ADR-3 says no async runtime on the hot path. The spike accepts tokio for the forward path and measures what it costs: the `agent` stage of the readout (section 3.6) is exactly that time.

## 3. The wire contract

All integers are little-endian. All timestamps are unsigned 64-bit microseconds. "Reserved" bytes are sent as 0 and ignored on receive. A receiver ignores a message with an unknown type byte or a length shorter than its fixed part.

### 3.1 Clocks

- **Agent clock:** Unix time in microseconds, made monotonic. At start the agent takes one pair `(Instant::now(), SystemTime::now())`. Every agent timestamp is `base_unix_us + (instant - base_instant)`. The `arrival: Instant` that rp-core passes to `submit` is converted this way.
- **Browser clock:** `Math.round((performance.timeOrigin + performance.now()) * 1000)`, in both the page and the worker.
- The two clocks are related only through the ping exchange in 3.6.

### 3.2 Signalling

HTTP endpoints, served by the agent on both listeners (HTTPS on `0.0.0.0:<port>`, plain HTTP on `127.0.0.1:<http-port>`):

| Path | Answer |
| --- | --- |
| `GET /` | `index.html` from the player directory |
| `GET /<path>` | a file from the player dist directory, nested paths included (`assets/index-<hash>.js`). Each path segment must match `[A-Za-z0-9._-]+` and be neither `.` nor `..`, at most 4 segments. Anything else is 404. |
| `GET /ws?k=<token>` | WebSocket upgrade. 403 when the token is wrong. |

Every HTTP response carries `Cache-Control: no-store`, `Cross-Origin-Opener-Policy: same-origin` and `Cross-Origin-Embedder-Policy: require-corp` (cross-origin isolation gives `performance.now()` its fine resolution). Content types: `.html` is `text/html; charset=utf-8`, `.js` and `.mjs` are `text/javascript`, and `.wasm` is `application/wasm`.

The token is 32 random lowercase hex characters (16 bytes) made at start. The agent prints the full URLs with `?k=<token>`. The player reads `k` from its own URL and opens `${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws?k=${k}`.

Threat model: the spike is for a trusted home LAN only. The HTTPS, WebSocket and UDP listeners bind every interface, and the certificate is a self-signed one the person clicks through. The token in the link is the only gate. Anyone who has the link can take over the current browser's place and drive the console. Never port-forward these ports. Internet play goes through the Cloudflare design in section 7, which adds sign-in.

WebSocket messages are JSON text frames. The player validates both directions with the Zod Mini schemas in `web/player/src/signalling.ts` (`zod/mini`, so only the used schemas land in the bundle), which mirror the agent serde enums in `crates/rp-web/src/http.rs`.

| Direction | Message |
| --- | --- |
| browser to agent | `{"type":"offer","sdp":"<SDP>"}` |
| browser to agent | `{"type":"candidate","candidate":"<candidate line>","sdpMid":"0","sdpMLineIndex":0}` |
| agent to browser | `{"type":"answer","sdp":"<SDP>"}` |
| agent to browser | `{"type":"error","message":"<text>"}` |

Sequence:

1. Player makes `new RTCPeerConnection({ iceServers: [] })`.
2. Player creates the two DataChannels of 3.3, in the order video then control, then `createOffer`, `setLocalDescription`, and sends `offer` at once.
3. Player sends each `icecandidate` event with a non-empty candidate as a `candidate` message. It does not send the end-of-candidates marker.
4. Agent builds a new `Rtc`, adds its local host candidates (3.2.1), calls `sdp_api().accept_offer`, and sends `answer`. The answer SDP carries all agent candidates. The agent never sends `candidate` messages.
5. Agent feeds each `candidate` message to `Candidate::from_sdp_string` and `add_remote_candidate`. A candidate that fails to parse (Chrome's `.local` mDNS names) is skipped without an error. Connectivity then comes from the browser's checks to the agent's candidates (peer-reflexive). See risk R1 in section 7.
6. The WebSocket stays open for the life of the peer. When it closes, the agent drops the peer.

#### 3.2.1 Agent candidates

The agent binds one UDP socket on `0.0.0.0:<udp-port>` and adds one host candidate per address, same port: `127.0.0.1`, and the primary LAN address (found by connecting a throwaway UDP socket to `192.0.2.1:9` and reading `local_addr`, which sends nothing), or the address given with `--ip`.

### 3.3 DataChannels

Both are created by the browser, in-band (DCEP), with `binaryType = 'arraybuffer'`. The agent tells them apart by label in `Event::ChannelOpen`.

| Label | `createDataChannel` options | Carries |
| --- | --- | --- |
| `video` | `{ ordered: false, maxRetransmits: 0 }` | `FRAGMENT`, agent to browser only |
| `control` | `{ ordered: true }` (reliable) | everything else, both directions |

Every message is binary. Byte 0 is the type.

| Type | Name | Channel | Direction | Size |
| --- | --- | --- | --- | --- |
| `0x01` | `FRAGMENT` | video | agent to browser | 32 + payload |
| `0x10` | `CONFIG` | control | agent to browser | 12 + strings |
| `0x11` | `PONG` | control | agent to browser | 32 |
| `0x12` | `AGENT_STATS` | control | agent to browser | 24 |
| `0x13` | `STATE` | control | agent to browser | 4 + text |
| `0x20` | `PING` | control | browser to agent | 16 |
| `0x21` | `IDR_REQUEST` | control | browser to agent | 8 |
| `0x22` | `DECODED_OK` | control | browser to agent | 8 |
| `0x23` | `CLIENT_STATS` | control | browser to agent | 76 |
| `0x30` | `CONTROLLER` | control | browser to agent | 20 |

### 3.4 Video

#### `CONFIG` (0x10)

Sent when the control channel opens (if the sink is configured) and after every `VideoSink::configure`.

| Offset | Size | Field | Meaning |
| --- | --- | --- | --- |
| 0 | 1 | `type` | `0x10` |
| 1 | 1 | `config_id` | starts at 1, +1 on every `configure`, wraps 255 to 1, never 0 |
| 2 | 1 | `codec` | 0 H.264, 1 H.265, 2 H.265 HDR (`rp_media::Codec` order) |
| 3 | 1 | `fps` | 30 or 60 (from the CLI in `play`, 60 in demo) |
| 4 | 2 | `width` | from `VideoFormat::from_param_sets`, 0 when unknown |
| 6 | 2 | `height` | same |
| 8 | 1 | `codec_string_len` | N |
| 9 | 1 | reserved | |
| 10 | 2 | `header_len` | M |
| 12 | N | `codec_string` | ASCII, the WebCodecs codec string |
| 12 + N | M | `header` | the `configure` header as received: Annex-B parameter sets with start codes |

Codec string, computed by the agent:

- H.264: `avc1.` followed by bytes 1, 2 and 3 of the SPS NAL (profile, constraint flags, level) as six lowercase hex digits. Example: SPS `67 4d 40 20 ..` gives `avc1.4d4020`.
- H.265: `hev1.1.6.L153.B0`. H.265 HDR: `hev1.2.4.L153.B0`. These two are fixed guesses and not verified. The spike targets H.264.

On `CONFIG` the player closes any decoder, makes a new one and configures it with `{ codec: codec_string, optimizeForLatency: true, hardwareAcceleration: 'prefer-hardware' }` and **no** `description` (Annex-B input). If `VideoDecoder.isConfigSupported` says no, it retries with `hardwareAcceleration: 'no-preference'` and records that in the readout. It stores `header`, sets `waiting_key = true` and sends `IDR_REQUEST` with reason 3.

#### `FRAGMENT` (0x01)

One access unit is cut into fragments. `FRAG_PAYLOAD = 16352`, so a message is at most 16384 bytes (16 KiB).

| Offset | Size | Field | Meaning |
| --- | --- | --- | --- |
| 0 | 1 | `type` | `0x01` |
| 1 | 1 | `flags` | bit 0: key frame (the AU holds an IDR or IRAP slice). Other bits reserved. |
| 2 | 1 | `config_id` | the `CONFIG` this AU belongs to |
| 3 | 1 | reserved | |
| 4 | 4 | `frame_seq` | u32, the agent's own counter, +1 per AU passed to `submit` (also for AUs the agent then drops), wraps |
| 8 | 8 | `arrival_us` | agent clock at `arrival` (first packet of the frame reached rp-core, or the demo pacer's push time) |
| 16 | 4 | `agent_delay_us` | u32, agent clock when this fragment is written to the channel minus `arrival_us`, saturating |
| 20 | 4 | `au_len` | total AU bytes, 1 to 4194304 (4 MiB) |
| 24 | 2 | `frag_index` | 0-based |
| 26 | 2 | `frag_count` | `ceil(au_len / 16352)`, at least 1 |
| 28 | 2 | `frame_index` | the protocol's u16 frame counter from `submit`, for logs only |
| 30 | 2 | reserved | |
| 32 | n | `payload` | AU bytes from offset `frag_index * 16352`. n is 16352 for every fragment but the last, and `au_len - (frag_count - 1) * 16352` for the last. |

The AU bytes are forwarded unchanged (Annex-B with start codes). The key flag comes from the agent's own scan with `rp_media::annexb::nals` and `classify` (`NalKind::Slice { irap: true, .. }`), not from the advisory `is_idr` argument.

Agent send rules:

- An AU larger than 4 MiB is dropped and counts as a queue drop.
- Fragments of one AU are written in index order. `Channel::write` returning `false` (SCTP buffer full) abandons the rest of that AU, counts a drop and raises `need_idr`.
- Build the `Rtc` with `set_sctp_max_buffered_amount(1 << 20)`. Frames are dropped, never queued deep.
- str0m's rule: after each `Channel::write`, drain `poll_output` to `Output::Timeout` before the next write.

Player reassembly rules (pure function, unit-tested):

1. Ignore a fragment whose `config_id` is not the current one, whose `au_len`, `frag_index` or `frag_count` break the layout above, or whose `frame_seq` is not after `last_delivered` (wrapping compare: `((seq - last_delivered) >>> 0) < 0x80000000` and not equal). Before the first delivery every `frame_seq` is accepted.
2. Keep at most 3 partial frames, keyed by `frame_seq`. A fourth evicts the oldest and counts one dropped frame.
3. A frame is complete when all `frag_count` fragments are in. Duplicates are ignored.
4. When frame S completes: drop every partial frame older than S and count each as dropped. Then
   - if S is a key frame: deliver it, set `waiting_key = false`.
   - else if `waiting_key`: discard it.
   - else if S is `last_delivered + 1`: deliver it.
   - else (a gap): discard it, set `waiting_key = true`, send `IDR_REQUEST` reason 1.
5. Deliver means: set `last_delivered = S` and hand the AU to the decoder as an `EncodedVideoChunk` with `type: 'key'` or `'delta'`, `timestamp: frame_seq` (the output callback reads it back from `VideoFrame.timestamp` to find the frame's timing record). For a key frame the chunk data is `header` followed by the AU. For a delta frame it is the AU alone.
6. A delta frame that arrives while `decoder.decodeQueueSize > 4` is discarded as in the gap case, with reason 4.
7. While `waiting_key` is true the player resends `IDR_REQUEST` every 500 ms.
8. A decoder `error` callback or a throwing `decode` call: make a new decoder with the stored config, set `waiting_key = true`, send `IDR_REQUEST` reason 2.

#### `IDR_REQUEST` (0x21), browser to agent

| Offset | Size | Field | Meaning |
| --- | --- | --- | --- |
| 0 | 1 | `type` | `0x21` |
| 1 | 1 | `reason` | 1 fragment lost, 2 decode error, 3 new config or start, 4 decoder falling behind |
| 2 | 1 | `config_id` | the player's current config, 0 when it has none |
| 3 | 1 | reserved | |
| 4 | 4 | `last_seq` | `last_delivered`, 0 before the first delivery |

#### `DECODED_OK` (0x22), browser to agent

Sent from the decoder output callback for every key frame.

| Offset | Size | Field | Meaning |
| --- | --- | --- | --- |
| 0 | 1 | `type` | `0x22` |
| 1 | 1 | `config_id` | |
| 2 | 2 | reserved | |
| 4 | 4 | `frame_seq` | the decoded key frame |

#### Agent IDR state (what `ForwardSink::request_idr` returns)

Two flags, shared between the sink and the rtc task:

- `need_idr` is what `request_idr()` returns. It is `false` while no control channel is open (so rp-core does not ask the console for IDRs nobody will see).
- `gate_open` decides whether delta frames are forwarded.

| Event | Effect |
| --- | --- |
| control channel opens | send `CONFIG` if configured. `need_idr = true`, `gate_open = false`, `raised_at = next frame_seq` |
| `configure()` | new `config_id`, send `CONFIG`, then as above |
| `IDR_REQUEST` received | `need_idr = true`, `gate_open = false`, `raised_at = next frame_seq` |
| queue full or `write` refused | same as `IDR_REQUEST` |
| `submit` of a key AU | forward it, `gate_open = true` |
| `submit` of a delta AU | forward when `gate_open`, else drop and count |
| `DECODED_OK` with the current `config_id` and `frame_seq` at or after `raised_at` (wrapping) | `need_idr = false` |
| peer gone | `need_idr = false`, `gate_open = false`, every `submit` drops |

`submit` always returns `Ok(())`. `stats()` returns a `SinkStats` with `frames_submitted`, `frames_decoded` (set equal to frames forwarded), `frames_dropped` and `dropped_waiting_idr` filled and the rest default.

### 3.5 Controller

#### `CONTROLLER` (0x30), browser to agent, control channel

| Offset | Size | Field | Meaning |
| --- | --- | --- | --- |
| 0 | 1 | `type` | `0x30` |
| 1 | 1 | reserved | |
| 2 | 2 | `seq` | u16, +1 per message, for logs |
| 4 | 4 | `buttons` | u32 bitmask, table below. Bits 16 to 31 are 0. |
| 8 | 2 | `left_x` | i16, right is positive |
| 10 | 2 | `left_y` | i16, **down is positive** |
| 12 | 2 | `right_x` | i16 |
| 14 | 2 | `right_y` | i16, down is positive |
| 16 | 1 | `l2` | u8, 0 to 255 |
| 17 | 1 | `r2` | u8 |
| 18 | 2 | reserved | |

The agent builds `ControllerState { buttons: buttons & 0xFFFF, l2, r2, left_x, left_y, right_x, right_y, ..ControllerState::idle() }` and calls `Session::set_controller`. Touch points, gyro, accel and orientation are left out of the spike and stay at their idle values. In demo mode the agent decodes the message and logs changes at most once a second.

The controller rides the reliable channel so a lost "released" can never leave a button stuck. A lossy input channel is an open question for the internet version.

Button bits are exactly the `BUTTON_*` constants of `rp_proto::controller`. L2 and R2 have no bit (`ANALOG_BUTTON_*` are never set in `buttons`).

| Bit | Value | Constant | Gamepad API standard mapping |
| --- | --- | --- | --- |
| 0 | `0x0001` | `BUTTON_CROSS` | `buttons[0]` |
| 1 | `0x0002` | `BUTTON_MOON` (circle) | `buttons[1]` |
| 2 | `0x0004` | `BUTTON_BOX` (square) | `buttons[2]` |
| 3 | `0x0008` | `BUTTON_PYRAMID` (triangle) | `buttons[3]` |
| 4 | `0x0010` | `BUTTON_DPAD_LEFT` | `buttons[14]` |
| 5 | `0x0020` | `BUTTON_DPAD_RIGHT` | `buttons[15]` |
| 6 | `0x0040` | `BUTTON_DPAD_UP` | `buttons[12]` |
| 7 | `0x0080` | `BUTTON_DPAD_DOWN` | `buttons[13]` |
| 8 | `0x0100` | `BUTTON_L1` | `buttons[4]` |
| 9 | `0x0200` | `BUTTON_R1` | `buttons[5]` |
| 10 | `0x0400` | `BUTTON_L3` | `buttons[10]` |
| 11 | `0x0800` | `BUTTON_R3` | `buttons[11]` |
| 12 | `0x1000` | `BUTTON_OPTIONS` | `buttons[9]` |
| 13 | `0x2000` | `BUTTON_SHARE` (Create) | `buttons[8]` |
| 14 | `0x4000` | `BUTTON_TOUCHPAD` (click) | `buttons[17]` when present |
| 15 | `0x8000` | `BUTTON_PS` | `buttons[16]` when present |

| Field | Gamepad API source | Conversion |
| --- | --- | --- |
| `l2` | `buttons[6].value` | `Math.round(value * 255)` |
| `r2` | `buttons[7].value` | `Math.round(value * 255)` |
| `left_x` | `axes[0]` | `Math.round(clamp(v, -1, 1) * 32767)` |
| `left_y` | `axes[1]` | same, no flip (both sides are down-positive) |
| `right_x` | `axes[2]` | same |
| `right_y` | `axes[3]` | same |

A button counts as pressed when `button.pressed` is true. Only the first connected pad with `mapping === 'standard'` is read. Polling: a `setTimeout` loop on the main thread every 4 ms (never `requestAnimationFrame`), `navigator.getGamepads()` each time, and a message only when one of the eight fields differs from the last one sent. No dead zone in the spike. When the pad disconnects, send one idle state (all zero). Keyboard fallback is optional and not part of the contract.

### 3.6 Clock sync, timing and stats

#### `PING` (0x20), browser to agent

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 1 | `type` = `0x20` |
| 1 | 7 | reserved |
| 8 | 8 | `t0`: browser clock at send |

#### `PONG` (0x11), agent to browser

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 1 | `type` = `0x11` |
| 1 | 7 | reserved |
| 8 | 8 | `t0`: echoed |
| 16 | 8 | `t1`: agent clock when the `PING` came out of str0m |
| 24 | 8 | `t2`: agent clock when the `PONG` is written |

The player takes `t3` (browser clock) in the message handler and computes `offset = ((t1 - t0) + (t2 - t3)) / 2` and `rtt = (t3 - t0) - (t2 - t1)`. `agent_time = browser_time + offset`. Use BigInt or split the u64 with care: values are near 1.8e15, inside the safe integer range, so `Number(view.getBigUint64(o, true))` is exact.

Schedule: one `PING` every 250 ms for the first 2 s after the control channel opens, then one a second. The offset in use is the **median of the last 9 samples**. Until 5 samples exist the readout shows `syncing` and no stage numbers.

#### Per-frame timing

All in microseconds, on the agent clock after conversion.

| Stage | Definition |
| --- | --- |
| `agent` | the largest `agent_delay_us` among the frame's fragments |
| `net` | `recv - arrival_us - agent`, where `recv` is the browser clock in the `message` handler of the fragment that completed the frame, plus `offset`. May come out negative by the sync error. Shown as is. |
| `decode` | decoder output callback entered minus `recv` (includes the hop to the worker in worker mode) |
| `draw` | after `texImage2D`, `drawArrays` and `gl.flush()` returned, minus output callback entered |
| `total` | drawn time plus `offset`, minus `arrival_us` |

`total` ends when the browser has issued the draw. It does not include the compositor or the display. That last part needs a camera or a photodiode and is outside the spike.

The readout shows p50 and p95 of each stage over the frames drawn in the last 2 s (nearest rank: `sorted[Math.ceil(p * n) - 1]`), in milliseconds with one decimal, refreshed 4 times a second, and logs one line a second to the console. It also shows fps drawn, frames dropped, rtt, the decoder mode (`hardware` or `any`), and `worker` or `main`.

#### `CLIENT_STATS` (0x23), browser to agent, once a second

The same snapshot the overlay renders, from one function.

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 1 | `type` = `0x23` |
| 1 | 1 | `flags`: bit 0 worker mode, bit 1 `prefer-hardware` accepted, bit 2 clock synced (5 samples or more) |
| 2 | 2 | reserved |
| 4 | 4 | `frames_received` u32: complete AUs since page load |
| 8 | 4 | `frames_decoded` u32 |
| 12 | 4 | `frames_drawn` u32 |
| 16 | 4 | `frames_dropped` u32: evicted, gap-discarded and waiting-key discards |
| 20 | 4 | `decode_errors` u32 |
| 24 | 8 | `clock_offset_us` i64 |
| 32 | 4 | `rtt_us` u32: median of the last 9 |
| 36 | 4 | `agent_p50` i32 |
| 40 | 4 | `agent_p95` i32 |
| 44 | 4 | `net_p50` i32 |
| 48 | 4 | `net_p95` i32 |
| 52 | 4 | `decode_p50` i32 |
| 56 | 4 | `decode_p95` i32 |
| 60 | 4 | `draw_p50` i32 |
| 64 | 4 | `draw_p95` i32 |
| 68 | 4 | `total_p50` i32 |
| 72 | 4 | `total_p95` i32 |

Stage fields are microseconds and 0 when there is no data yet. The agent prints one line per message on stderr.

#### `AGENT_STATS` (0x12), agent to browser, once a second

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 1 | `type` = `0x12` |
| 1 | 3 | reserved |
| 4 | 4 | `frames_submitted` u32 |
| 8 | 4 | `frames_sent` u32 |
| 12 | 4 | `frames_dropped` u32: queue full, write refused, gate closed, too large |
| 16 | 4 | `idr_requests` u32: `IDR_REQUEST` messages received |
| 20 | 4 | `buffered_amount` u32: `Channel::buffered_amount()` of the video channel |

#### `STATE` (0x13), agent to browser

Sent when the control channel opens and on every change.

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 1 | `type` = `0x13` |
| 1 | 1 | `state`: 0 demo, 1 waking, 2 connecting, 3 streaming, 4 reconnecting, 5 ended |
| 2 | 2 | `text_len` |
| 4 | n | UTF-8 text, may be empty (the error text for `ended`) |

### 3.7 Golden bytes

Both builders put these in their unit tests.

`CONTROLLER` with `seq` 1, buttons CROSS + DPAD_UP + OPTIONS (`0x1041`), `left_x` -32767, `left_y` 32767, `right_x` 0, `right_y` 256, `l2` 255, `r2` 0:

```
30 00 01 00 41 10 00 00 01 80 ff 7f 00 00 00 01 ff 00 00 00
```

`FRAGMENT` header with key flag, `config_id` 2, `frame_seq` `0x01020304`, `arrival_us` 1800000000000000, `agent_delay_us` 250, `au_len` 20000, `frag_index` 1, `frag_count` 2, `frame_index` 65535 (its payload is the last 3648 bytes of the AU):

```
01 01 02 00 04 03 02 01 00 80 98 28 17 65 06 00
fa 00 00 00 20 4e 00 00 01 00 02 00 ff ff 00 00
```

`PING` with `t0` 1800000000000123:

```
20 00 00 00 00 00 00 00 7b 80 98 28 17 65 06 00
```

`IDR_REQUEST` reason 1, `config_id` 2, `last_seq` 7: `21 01 02 00 07 00 00 00`

`DECODED_OK` `config_id` 2, `frame_seq` 8: `22 02 00 00 08 00 00 00`

## 4. File layout

Root `Cargo.toml`: append `"crates/rp-web"` to `members` (the agent builder's only edit outside its crate. `Cargo.lock` changes with it, so tell the other sessions before the first build).

```
crates/rp-web/
  Cargo.toml
  src/main.rs      args, wiring, Ctrl-C (drops the Session so the console is freed)
  src/wire.rs      every message of section 3: encode, decode, fragmenter. Pure, unit-tested.
  src/clock.rs     Instant to agent-clock microseconds
  src/sink.rs      ForwardSink and the state shared with the rtc task
  src/rtc.rs       str0m loop: one UDP socket, select over socket, frame queue, signalling, timeout
  src/http.rs      axum routes, WebSocket, self-signed TLS, static files
  src/demo.rs      Annex-B file reader and 60 fps pacer
  src/play.rs      pairing lookup, SessionConfig, EventSink to STATE
  scripts/make-demo.sh    writes target/rp-web/demo.h264 with ffmpeg
  scripts/demo-check.sh   the offline check of section 6
web/player/
  index.html       canvas, overlay, inline CSS (Vite entry page)
  src/main.ts      query params, signalling, channels, wiring
  src/proto.ts     constants, encode and decode of section 3. Pure.
  src/signalling.ts  Zod Mini schemas for section 3.2 JSON and the page params
  src/reassembly.ts  rules of 3.4. Pure.
  src/decoder.ts   VideoDecoder + WebGL2 draw, used by the page and the worker
  src/worker.ts    ?worker=1 mode
  src/gamepad.ts   mapping (pure function) and the 4 ms poll loop
  src/stats.ts     clock sync, percentiles, overlay, CLIENT_STATS
  server/app.ts    Hono app: /api/health, static dist, isolation headers
  server/index.ts  node entry with Zod-validated env (PORT, HOST, PLAYER_DIST)
  test/*.test.ts   vitest
  dist/            Vite build output (gitignored), what rp-web serves
```

The agent **serves the player from disk**, not embedded, so the player can change without a rebuild. Default directory: `concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/player/dist")`, the Vite build output. Build it with `pnpm --dir web/player build` (install once with `pnpm --dir web/player install`). Override: `--player-dir <path>`.

Dependencies of `rp-web` (versions current on crates.io on 2026-12-19. Read each crate's docs.rs page at that version before use and note what you read in the PR text):

| Crate | Version | Features | Why |
| --- | --- | --- | --- |
| `rp-core`, `rp-media`, `rp-proto` | path | | Session, VideoSink, ControllerState |
| `str0m` | 0.26.0 | `default-features = false`, `rust-crypto` | WebRTC, sans-IO, pure Rust crypto. The default features pull an example web server. |
| `tokio` | 1 | `rt-multi-thread`, `net`, `sync`, `time`, `macros`, `signal` | runtime |
| `axum` | 0.8 | default + `ws` | static files, WebSocket |
| `axum-server` | 0.9 | `tls-rustls-ring` | HTTPS listener |
| `rcgen` | 0.14 | default (`ring`, `pem`) | self-signed certificate at start |
| `serde`, `serde_json` | 1 | `derive` | signalling JSON |
| `getrandom` | 0.4 | | token |

str0m API read on docs.rs for 0.26.0 while writing this plan: `Rtc::builder()`, `RtcConfig::set_sctp_max_buffered_amount`, `Candidate::host(addr, "udp")`, `Candidate::from_sdp_string`, `Rtc::add_local_candidate`, `add_remote_candidate`, `sdp_api().accept_offer(SdpOffer)` (`SdpOffer` implements serde and has `from_sdp_string`), `poll_output` giving `Output::{Timeout, Transmit, Event}`, `handle_input(Input::Receive | Input::Timeout)`, `Event::ChannelOpen(ChannelId, String)`, `Event::ChannelData(ChannelData { id, binary, data })`, `Event::ChannelClose`, `Rtc::channel(id)` giving `Channel::write(binary, &[u8]) -> Result<bool, _>` and `buffered_amount()`. Channels opened by the browser carry their own ordered and retransmit settings through DCEP, so the agent declares nothing. The single-mutation rule (drain to `Timeout` after every mutation) is in the crate's front page.

Player rules: TypeScript built with Vite (`pnpm --dir web/player build`), Zod Mini (`zod/mini`) for the signalling JSON and the page params, and Hono for the local server in `server/`. The Rust agent stays the LAN front door because it serves the build over HTTPS, which a LAN browser needs for a WebCodecs secure context. In dev, Vite serves the player and proxies `/ws` to the agent and `/api` to the Hono server (`RP_WEB_WS_TARGET` and `RP_API_TARGET` override the defaults). WebGL2 context from `canvas.getContext('webgl2', { desynchronized: true, preserveDrawingBuffer: true, antialias: false, alpha: false })`. No WebGPU. Draw each `VideoFrame` inside the decoder output callback with `gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, frame)`, one full-screen triangle, `gl.flush()`, then `frame.close()` at once. `?worker=1`: the page transfers the canvas with `transferControlToOffscreen()` to a Dedicated Worker. The DataChannels stay on the page, which posts each complete AU to the worker with its buffer transferred, and the worker posts timing records back. The readout says whether `gl.getContextAttributes().desynchronized` is true in each mode. The player exposes `window.__rpweb = { snapshot() }` returning the same object the overlay and `CLIENT_STATS` use. Before building the page, load the `anti-slop` skill. `site/DESIGN.md` covers `site/` only.

## 5. CLI

```
cargo run -p rp-web -- --demo <file.h264> [options]
cargo run -p rp-web -- play [--host <ip>] [--regist <file>] [--height 720] [--fps 60] [--codec h264] [options]
```

| Option | Default | Meaning |
| --- | --- | --- |
| `--port <n>` | 8443 | HTTPS and WSS, all interfaces |
| `--http-port <n>` | 8080 | plain HTTP and WS, `127.0.0.1` only. 0 turns it off. |
| `--udp-port <n>` | 8444 | the WebRTC socket |
| `--ip <addr>` | detected | LAN address to advertise and to put in the certificate |
| `--player-dir <path>` | `web/player/dist` in the repo | where the built player files are |
| `--expect-frames <n>` | off | exit 0 as soon as a `CLIENT_STATS` reports `frames_drawn >= n`, clock synced and `total_p50 > 0` |
| `--timeout <s>` | off | with `--expect-frames`: exit 1 after this long |

At start it prints the two URLs with the token, for example `https://192.168.1.20:8443/?k=1a2b3c4d` and `http://localhost:8080/?k=1a2b3c4d`. The certificate is made at each start with `rcgen::generate_simple_self_signed` for `localhost`, `127.0.0.1` and the LAN address, so Chrome shows its warning once per run.

The player must be built once first (`pnpm --dir web/player build`). Without `dist/` every page request is a 404 and the browser shows nothing.

**Demo.** Reads the whole file, takes it as H.264, splits it with `rp_media::annexb::access_units(false, &bytes)`, builds the header from the first AU's SPS and PPS (`ParamSets::update_from_stream`, then start code + SPS + start code + PPS), calls `configure(Codec::H264, &header)` once, then calls `submit` for one AU every 1/60 s against absolute deadlines (no drift), looping at the end of the file. `frame_index` is a wrapping u16 counter and `arrival` is `Instant::now()` at the push. Before each AU: when `request_idr()` is true, the next AU is not a key frame and the last jump was more than 500 ms ago, jump to AU 0 (which is an IDR). `scripts/make-demo.sh` makes the sample (checked on this machine, 9.6 MB, 10 IDR and 590 P frames, SPS gives `avc1.4d4020`):

```
ffmpeg -hide_banner -loglevel error -y -f lavfi -i testsrc2=size=1280x720:rate=60 -t 10 \
  -c:v libx264 -profile:v main -preset veryfast -tune zerolatency -bf 0 -g 60 -keyint_min 60 \
  -sc_threshold 0 -pix_fmt yuv420p -b:v 8M -x264-params aud=1:repeat-headers=1:sliced-threads=0 \
  -f h264 target/rp-web/demo.h264
```

`target/` is already gitignored. Never commit the sample.

**Play.** Pairing is loaded the way rp-cli does it, through the public `rp_core::RegistFile::load(path)`, which gives `regist_key` and `rp_key` for `SessionConfig`. rp-cli's named-console lookup (`crates/rp-cli/src/consoles.rs`) lives in a binary crate and cannot be imported, so `play.rs` carries a read-only copy of its small parser: the file `<config dir>/consoles` (`$XDG_CONFIG_HOME/rp`, else `$HOME/.config/rp`) has lines `name ip regist-file [ps4]`, a `default name` line and `#` comments. Without `--host` and `--regist`, `play` uses the default console's ip and regist path. With both flags it reads no consoles file. It only ever reads, never writes in that directory, and never prints a key or a regist path's contents. Then:

```rust
let cfg = SessionConfig { host, regist_key, rp_key, height, fps, hdr: false,
    codec_pref: rp_core::Codec::H264, bitrate_kbps: None, high_quality: false, microphone: false };
let session = Session::start_with(cfg, events, Box::new(sink), Tuning { no_audio: true, ..Tuning::default() });
```

`SessionEvent` maps to `STATE`. `PasscodeNeeded` ends the run with a message (not supported in the spike). `Ended` sends `STATE` ended and exits. Ctrl-C stops the session before exit so the console is released. The session starts at launch, before any browser connects, and `request_idr()` stays false until one does.

## 6. Verification

Agent builder, after the last edit:

- `cargo build -p rp-web`, `cargo clippy -p rp-web --all-targets -- -D warnings`, `cargo test -p rp-web`.
- Unit tests in `wire.rs`: the golden bytes of 3.7. Fragmenting AUs of 1, 16352, 16353 and 100000 bytes gives the right counts and sizes and rejoins to the same bytes. Controller decode gives the expected `ControllerState` with idle touch, gyro and accel. `CONFIG` codec string from an SPS. The IDR state table of 3.4 as a pure state machine test.
- `.harness/bin/gates.sh` before any commit, and `deslop-please --allow .harness/deslop-allow.txt` shows no new diagnostics.

Player builder:

- `pnpm --dir web/player test` (Vitest) and `pnpm --dir web/player build` (typecheck plus the Vite build): golden bytes of 3.7, reassembly rules 1 to 6 (in order, a lost fragment, a lost whole frame, reordered fragments across two frames, eviction, wrong `config_id`), gamepad mapping for every row of the tables in 3.5, percentile function, the signalling schemas against the agent exact JSON, and the Hono app through its test client.

Offline end-to-end check, `crates/rp-web/scripts/demo-check.sh`, no console involved:

1. Make the sample if `target/rp-web/demo.h264` is missing and build the player into `web/player/dist` (demo-check.sh does both).
2. Start `rp-web --demo target/rp-web/demo.h264 --expect-frames 120 --timeout 30` in the background and read the localhost URL from its output.
3. Start `/Applications/Google Chrome.app/Contents/MacOS/Google Chrome --headless=new --user-data-dir=<temp dir> --autoplay-policy=no-user-gesture-required --no-first-run <http://localhost:8080/?k=...>`. Google Chrome (159 here) is the browser to use. Playwright's bundled Chromium in `~/Library/Caches/ms-playwright` has no H.264 decoder, so it is no fallback for this test.
4. Pass when `rp-web` exits 0. That means frames were decoded and drawn and the readout had a synced clock and a total above zero. The script prints the last `CLIENT_STATS` line and kills Chrome.
5. Run it twice more with `?worker=1` and with `https://localhost:8443` plus `--ignore-certificate-errors`.

A headed run by a person on this Mac gives the first real numbers (demo mode, both modes). Record p50 and p95 of each stage in this file.

Later, by hand, with a queue slot and a person: `rp-web play` on the LAN against the PS5, Chrome on a second machine (a Windows PC if possible, for `desynchronized`), 720p60 H.264 first. Wait 15 s after any other client left. Check the picture by eye, that stick up moves up, the readout, and compare `total` with the native app's `glass_ms` on the same network. Controller-in-hand and picture checks need a person.

## 7. Risks, open questions, next steps

Risks the spike has to settle early:

- **R1, mDNS candidates.** Chrome hides host addresses behind `.local` names, which str0m cannot resolve. The plan relies on the browser reaching the agent's candidates and str0m accepting the peer-reflexive path. If the demo check does not connect, first try Chrome with `--disable-features=WebRtcHideLocalIpsWithMdns` to confirm the cause, then resolve `.local` names in the agent or have the player ask for microphone permission (which unhides addresses). Confirm this on day one.
- **R2, SCTP throughput.** A 1080p stream is 30 to 50 Mbps with IDRs of several hundred KiB. str0m's SCTP congestion control may hold frames back. `agent_delay_us` and `buffered_amount` show it. If it does, the fallback is RTP video packets through str0m's RTP mode with our own framing.
- **R3, headless decode.** `prefer-hardware` may be refused in headless Chrome. The player falls back and reports it. Numbers from headless runs do not count as results.
- **R4, async jitter on the agent.** Shown by the `agent` stage. If p95 is above 1 ms, move the rtc loop to a dedicated thread with a blocking socket.

Questions for owning sessions (no edits planned to their crates):

- rp-cli owner: could `consoles.rs` move to a library so `rp-web` stops carrying a copy of the parser?
- rp-core owner: is `request_idr()` returning true for seconds (a slow browser) paced on the rp-core side, or should the sink rate-limit?
- rp-core owner: H.265 loss concealment skips frames without an IDR. The spike uses H.264 only. What would the browser need for H.265?

Open questions:

- **Crypto in the browser.** Could the browser speak Takion itself through a dumb UDP relay, so the home machine holds no session? That needs the pairing keys in the browser and WebTransport or a relay, and it is a separate study. The smart agent keeps keys at home.
- **Cloudflare.** A Worker with a Durable Object as the signalling room, the agent dialling out by WebSocket, Cloudflare TURN for networks where UDP hole punching fails, and real authentication in place of the URL token. Cost note from section 1. The Hono app in `web/player/server/` is the local form of that Worker and is where the signalling routes grow.
- **Audio.** Opus frames over a third unordered channel into WebCodecs `AudioDecoder` and an `AudioWorklet`, or a WebRTC audio track. Needs an rp-core hook to take audio instead of playing it, which is the `audio` parameter already listed as "later" in `docs/rp-core-api.md`.
- **Input over the internet.** A lossy unordered channel with periodic full-state resend against the reliable one used here.
- **Rumble and triggers.** `SessionEvent::Rumble` to the Gamepad API's `vibrationActuator`.
- **Display delay.** Measuring the part after `gl.flush()` on Windows with and without `desynchronized`.

Next steps, in order: build both halves against section 3, pass the demo check, record demo numbers, book a queue slot for the LAN test, then decide on the Cloudflare work from the measured total.

## Deviations (player)

- **Test command.** Node 24 reads `node --test web/player/test/` as a module path. `web/player/test/package.json` has no dependencies, only a `main` that points to `web/player/run-tests.mjs`, which imports the four test files. So the plan's command works as written, and so do `node --test 'web/player/test/*.test.mjs'` and `node --test` inside `web/player`. All three run the same 48 tests.
- **Stages before sync.** Until 5 clock samples exist, the snapshot has no stages at all, so `CLIENT_STATS` sends 0 for every stage field, including `agent`, `decode` and `draw`, which need no offset. The readout and `CLIENT_STATS` come from one snapshot, as 3.6 asks.
- **Decoder not ready.** `isConfigSupported` is async, so a key frame can complete before the new decoder is configured. That frame is discarded, `waiting_key` is set and `IDR_REQUEST` reason 3 goes out. Rule 7 keeps asking every 500 ms.
- **Rule 6 in worker mode.** The page uses the worker's last reported `decodeQueueSize` (posted on every `dequeue` and with every frame). AUs still in `postMessage` flight are not counted.
- **Readout toggle.** The S key hides and shows the readout. The status line names the key once the control channel is open.
- **Before `CONFIG`** the readout shows `decoder ?` in place of `hardware` or `any`.

- **TypeScript port (2026-12-24).** The player moved from plain JS modules to TypeScript with Vite, Zod and a Hono server under `web/player/`. The wire contract of section 3 did not change, and the golden-byte tests are the same assertions running in Vitest. rp-web now serves the Vite `dist/` output with nested `assets/` paths, and its default `--player-dir` points there.
