# Architecture

**Assumptions:** project root is this repo. Targets: macOS first, then iPadOS and Android, then Windows and Linux. Goal: the lowest added latency of any Remote Play client, with an Apple-grade UI. See `ideas.md` for the idea backlog.

## 1. Shape: Rust engine as a library, native UI per platform

```mermaid
flowchart TB
  subgraph Shells["UI shells (thin, native)"]
    SW["SwiftUI app<br/>macOS + iPadOS (one codebase)"]
    AN["Jetpack Compose app<br/>Android"]
    DT["Desktop shell<br/>Windows + Linux (later)"]
  end

  subgraph Engine["Rust engine (static lib / .so / xcframework)"]
    FFI["rp-ffi<br/>UniFFI bindings: commands in, events out"]
    CORE["rp-core<br/>session orchestration, pacing, adaptive bitrate, stats"]
    PROTO["rp-proto (sans-IO)<br/>discovery · regist · session · takion · crypto · FEC"]
    NET["rp-net<br/>UDP/TCP sockets, real-time threads"]
    subgraph PAL["Platform layer (one impl per OS, selected at compile time)"]
      DEC["VideoSink: decode<br/>VideoToolbox · MediaCodec · D3D11VA · VAAPI/Vulkan Video/NVDEC"]
      PRE["VideoSink: present<br/>Metal · MediaCodec→Surface · D3D11 · Vulkan"]
      AUD["AudioOut<br/>AudioUnit · AAudio · WASAPI · PipeWire"]
      PAD["Input<br/>GameController.framework · Android InputDevice · SDL3"]
    end
  end

  SW & AN & DT --> FFI --> CORE
  CORE --> PROTO
  CORE --> NET
  CORE --> DEC --> PRE
  CORE --> AUD
  PAD --> CORE
```

The UI never touches video frames. It passes the engine a native surface handle (`CAMetalLayer`, `ANativeWindow`, HWND), and from then on the engine owns the pixels. Surface handles can't cross UniFFI, so they go through a small raw side channel: a C function on Apple platforms and a JNI function on Android.

## 2. Hot path: threads and queues

```mermaid
flowchart LR
  RX["net-rx thread<br/>recv → decrypt → reorder → FEC"] -- "SPSC ring (complete AUs)" --> DEC["decode thread<br/>HW decoder submit"]
  DEC -- "native frame handle (no copy)" --> PRE["present on decode-complete (VRR/ProMotion)<br/>display-link pacing only on fixed refresh"]
  RX -- "audio packets" --> AD["Opus decode (rx side)"] -- "PCM ring" --> AU["audio callback<br/>pull PCM + drift correction"]
  IN["input thread<br/>1 kHz poll, send on change"] --> TX["net-tx<br/>takion send + congestion report"]
  RX -- "loss / jitter stats" --> CC["rate controller<br/>200 ms tick"] --> TX
```

Rules for the hot path:
- No allocation, no locks, no logging on the hot path. Use preallocated rings, and send log events to a lock-free sink.
- Raise thread priority: macOS/iOS user-interactive QoS for rx, input and decode (their work has no fixed size, so no time-constraint policy), the time-constraint policy for the thread that shows generated frames on their slot, and the system's own real-time thread for the audio callback; Android `THREAD_PRIORITY_URGENT_AUDIO` / `DISPLAY`; Windows MMCSS.
- Every frame carries timestamps (`rx_first`, `rx_complete`, `decoded`, `presented`). Stats come for free and regressions are measurable.
- Keystream pre-generation runs on its own thread, so decrypt is an XOR on the rx thread.

## 3. Decisions (ADRs)

### ADR-1 Native UI shells + a single Rust engine (supersedes "Slint first")
- **Context:** iPad and Android are now targets. "Apple-like" on iPad means touch, sheets, Stage Manager and the system controller UI. Cross-platform Rust UI toolkits look foreign on mobile, and their mobile support is weaker than their desktop support.
- **Decision:** SwiftUI covers macOS and iPadOS from one codebase, and Jetpack Compose covers Android. The engine is exposed through **UniFFI** (Mozilla's generator for Swift and Kotlin bindings; verify the current version and docs before adding it) for commands and events. Native surface handles go through a raw C/JNI side channel. The FFI carries lifecycle events (`suspend`, `resume`); on resume the engine rebuilds the decoder and requests an IDR. Windows and Linux come later with a shell chosen then.
- **Consequences:** about 3 thin UIs (each roughly 1–2k lines: host list, pairing, settings sheet, overlay). All protocol, media and latency logic is written once in Rust.

### ADR-2 Sans-IO protocol crate
- **Decision:** `rp-proto` contains pure state machines with bytes in, bytes and events out, plus an explicit clock. It has no sockets, threads or `std::time::Instant::now()`. `discovery.rs` currently does I/O and will be split into `discovery` (codec) and `rp-net` (sockets).
- **Why:** deterministic tests, fuzzing every parser, replaying captured sessions from pcap to reproduce lag bugs offline, and the same code running unchanged on iOS and Android.
- **Sockets:** `rp-net` applies socket policy when the engine adopts a socket. Whoever binds a socket (`rp-core` for LAN, `rp-psn` for the hole-punched PSN socket), the engine adopts it at one point (`engine.rs` stream setup) and applies `rp-net`'s policy there (`mark_stream_socket`, `set_dont_fragment`, `tunnel_interface`, `on_physical_lan`). The state machines don't care where a socket came from, because PSN remote play hole-punches a UDP socket that then becomes the Takion socket.

### ADR-3 No async runtime on the hot path
- **Decision:** the media and input paths use dedicated OS threads with SPSC rings. The control plane (registration HTTP, session handshake, later PSN holepunching) may use a small async runtime if it pays for itself; that will be decided when `rp-net` grows.
- **Why:** an async executor adds scheduling jitter and wake-up latency where we count microseconds, and it can't be given real-time thread priority per task.

### ADR-4 Platform layer selected at compile time, zero-copy by construction
- **Decision:** traits `VideoSink` (submit an access unit, set the present policy, report timestamps), `AudioOut` and `Input`. Each platform implements `VideoSink` as decoder and presenter in one object, so frames never leave it. On Android that object is MediaCodec rendering straight to the Surface via `releaseOutputBuffer`. On Apple it is VideoToolbox → `CVPixelBuffer` → Metal texture via IOSurface. On Windows it is D3D11VA → a shared texture. On Linux it is VAAPI or Vulkan Video → DMA-BUF → Vulkan.
- **Android low latency:** use the `KEY_LOW_LATENCY` format key on API 30+, and vendor keys below that.
- **Software fallback:** an FFmpeg or openh264 decoder outputs CPU frames that are uploaded once. It is a debug and recovery path only.

### ADR-5 Crypto from audited Rust crates
- **Decision:** ECDH on **secp256k1**, AES keystream + GMAC, and HMAC/SHA for registration, all from RustCrypto crates. The registration key tables are kept as data.

### ADR-7 Codec, bit depth and HDR in the interface from day one
- The protocol has `H264`, `H265` and `H265_HDR` codecs. `VideoSink` carries codec, bit depth and colour metadata now: 8-bit NV12 or 10-bit P010, BT.709 or BT.2020 PQ. Backends: EDR on `CAMetalLayer`, an HDR10 swapchain on Windows, HDR `SurfaceView` on Android. Adding this later would mean changing pixel formats in every backend.

### ADR-8 Mobile platform constraints
- **iOS/iPadOS:**
  - Local network: `NSLocalNetworkUsageDescription` in Info.plist, plus the `com.apple.developer.networking.multicast` entitlement (Apple must approve it) for broadcast discovery. If the entitlement is denied, fall back to manual IP entry.
  - Backgrounding: it kills the sockets and the VideoToolbox session, so the engine handles `suspend` and `resume` and reconnects quickly with an IDR.
- **Android:** a `WIFI_MODE_FULL_LOW_LATENCY` WifiLock while streaming, a foreground service for the session, and the multicast lock for discovery.

### ADR-6 Latency is a tested property
- **Decision:** a `rp-bench` harness replays a recorded session through rx → FEC → decode → present. CI gates on deterministic per-stage counters (allocations, copies, queue depth, frames dropped) so it doesn't flake on shared runners. Wall-clock p50/p99 numbers come from a dedicated machine, and a regression of more than 10% blocks a release.
- **Status (stream PR 6, 2026-12):** the first stage is in. `rp-bench count` replays a Recording (`rp play --record`, decrypted media only, never keys) through `MediaRx` (rx → FEC → assembly, IDR and corrupt asks) and CI gates it on a seeded synthetic recording against golden counters, with a zero-allocation check on `av` and `poll`. Not yet: decode and present (`rp-bench decode`), queue depth, and the wall-clock numbers on a dedicated machine. See `docs/stream-design.md` §8 and §17.

## 4. Platform matrix

| | macOS | iPadOS | Android | Windows | Linux |
|---|---|---|---|---|---|
| UI | SwiftUI | SwiftUI (shared) | Compose | later | later |
| Decode | VideoToolbox | VideoToolbox | MediaCodec (`KEY_LOW_LATENCY` API 30+) | D3D11VA | VAAPI · Vulkan Video · NVDEC |
| Present | Metal (`CAMetalLayer`, 2 drawables, VRR) | Metal (ProMotion 120 Hz) | MediaCodec → Surface | D3D11 flip-model | Vulkan |
| Audio | AudioUnit | AudioUnit | AAudio (low-latency mode) | WASAPI | PipeWire |
| Pad | GameController | GameController | InputDevice | SDL3 | SDL3 |
| Ship via | direct / notarized | TestFlight → see ADR-5 | Play / APK | direct | Flatpak |

## 5. Build order
1. `rp-proto`: discovery ✅ → split into sans-IO → registration → session handshake → Takion → FEC.
2. `rp-cli stream --dump out.h265`: first end-to-end milestone, raw video to disk with no UI.
3. `rp-media` (macOS): VideoToolbox → Metal in a bare window. First latency numbers.
4. `rp-ffi` + SwiftUI shell, which gives both Mac and iPad.
5. Android: MediaCodec + Compose.
6. Windows and Linux shells.
