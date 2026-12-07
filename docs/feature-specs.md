# Next features: lag test, connection check, HDR, upscaling, picture-in-picture

Status: agreed plan, 2026-11-26. Feature work starts after rp-core (c88ac52) and the rp-media ProMotion present redesign pass, beginning with the lag test (it depends on the glass-time fix). Targets every platform in `docs/architecture.md` §4 (macOS, iPadOS, Android, Windows, Linux).

**Rule for all five:** measuring and deciding live in shared Rust (`rp-core` / `rp-proto`) and reach each UI through `rp-ffi`. Only display-specific work is per platform. Each platform reports what its display can do once, at startup and whenever the display changes:

```
DisplayCaps { hdr10: bool, edr_headroom: f32, upscaler: None | MetalFx | Fsr1, pip: None | Native | TopmostWindow }
```

The engine picks codec, resolution and features from `DisplayCaps` and the connection check. The UI shows a plain-language result.

Facts tagged **[docs]** were read in official documentation on 2026-11-26 (sources listed at the end). Facts tagged **[verify]** come from memory or a secondary source and need checking before they are built on.

---

## Build order

| # | Feature | Why this order |
|---|---|---|
| 1 | Lag test | Cheapest, since the counters already exist. It is also the measuring tool for 2–4. |
| 2 | Connection check | Fixes a real gap: MTU is hard-coded to 1454 and RTT is never measured. It also picks the bitrate. |
| 3 | HDR | The engine already decodes 10-bit PQ. Mostly display setup plus capability detection. |
| 4 | Upscaling | Must prove it costs under about 1 ms of GPU time (measured with #1) before it ships on. |
| 5 | Picture-in-picture | Needs a second presentation path on Apple. Largest per-platform effort. |

---

## 1. Lag test

**What the user sees:** one number with one label everywhere: **"Stream delay (excludes console and controller): 9 ms"**, plus a breakdown on tap: network, receive + decode, display. It reads "n/a" when too few frames report an on-glass time (`frames_on_glass / frames_presented` < 0.9). A history per console and per app version shows whether an update made things worse.

**Shared (rp-core):**
- **New work:** `SinkStats` holds only last/sum/max, so percentiles need a preallocated per-frame ring (e.g. 1024 entries of stage timestamps) written lock-free on the hot path and aggregated into p50/p95 off it, per ADR-3. Budget this as its own task.
- Score = RTT/2 + (first-packet arrival → decoded) + (decoded → on glass). These terms don't overlap: arrival→decoded already includes assembly and submit, and decoded→glass already includes present. Do not add separate assembly or present terms.
- RTT comes from the connection check (#2) and is measured once per session. Show it as "measured at start", not as live.
- Excluded, and stated in the UI: console capture and encode (likely the largest term) and the controller→console input path. The client cannot see either.
- Store results per console and per build to give a regression history (this supports ADR-6).

**Per platform, how the "on glass" time is read:**

| Platform | Source |
|---|---|
| macOS / iPadOS | `MTLDrawable.addPresentedHandler` → `presentedTime` (already wired). **Open bug:** it reads 0.0 ms for long stretches; see the `rp play` field result below. Fix before trusting the score. |
| Android | `MediaCodec.OnFrameRenderedListener` (render timestamp per frame) **[verify]** |
| Windows | DXGI `GetFrameStatistics` on the flip-model swapchain **[verify]** |
| Linux | `VK_KHR_present_wait` / present-id, or `VK_GOOGLE_display_timing` where available **[verify]** |

**Field result that blocks trusting it (live `rp play`, MacBook 120 Hz ProMotion, window in front the whole run):** for seconds 3–11, glass read 0.0 ms with 60 fps presented. For seconds 12–15, glass read about 35 ms and 26–33 frames per second were dropped as `no-drawable`. Owner: rp-media (c7).

**Live A/B on 975932c (6d, 2026-11-26, 30 s per setting):** with 2 drawables, about 5% of frames were dropped as no-drawable and glass varied from 3 to 19 ms. With 3 drawables there were 0 drops after the first second, but glass sat steady at about 20–22 ms. The redesign under way in rp-media uses CAMetalDisplayLink with a newest-frame mailbox and 2 drawables.

**Optional true end-to-end check (manual, docs only):** a 240 fps phone video of the controller and the screen (glass to glass, same game and scene as Sony's app).

---

## 2. Connection check

**What the user sees:** during connecting (and again from a button, which runs a short session), a check of about 3 seconds, then a verdict and one fix: "Great — wired, 2 ms", or "Wi-Fi is busy: move closer to the router or use 5 GHz." The check sets resolution and bitrate on its own.

**Placement:** the console runs this network test *inside* session setup, after the ctrl connection and before the stream Takion (`docs/protocol/session.md`). Build it there. A standalone check with no session around it is unproven **[verify]**.

**Shared (rp-proto + rp-net + rp-core), based on the console's network test:**
- A separate Takion connection on **port 9297**, protocol_version 7, no crypto, DF bit set. Sequence: protocol request (version 9), BIG/BANG, echo-enable command, then **10 pings** (raw AV-format packets with a random 32-bit tag; the pong must echo it; 1000 ms timeout each). RTT = mean of successful pongs.
- **MTU in:** binary search from 576 to 1454, starting at 1454, 3 tries per step. Step timeout = clamp(rtt × 5, 5–500 ms).
- **MTU out:** a `CLIENT_MTU_COMMAND` handshake, then the same binary search on padded packets (size minus 28 B for IPv4 and UDP).
- **New work in rp-net:** the MTU search only works when the don't-fragment bit is really set, which needs a per-platform socket option (`IP_DONTFRAG` on Apple, `IP_MTU_DISCOVER`=`IP_PMTUDISC_DO` on Linux/Android, `IP_DONTFRAGMENT` on Windows) **[verify]**. Without it, skip the MTU search and keep 1454.
- Feed the measured `rtt` and `mtu` into the stream request's `network` JSON (`stream.rs` currently sends the 1454 default). How the official client fills those fields has not been checked **[verify]**.
- **What the network test does not measure:** bandwidth and loss. Rather than a separate bandwidth probe, watch the first 5 s of the real stream: the received/lost counters already feed the congestion report (`takion.rs` `congestion_report`). Measure jitter from packet arrival spread. If loss exceeds 2%, restart the session one step lower (2160→1440→1080→720), which costs about 4 s. **At most one automatic restart per session**, and leave the first IDR burst out of the 5 s window, so a bursty start can't cause a restart loop. Thresholds to be tuned on real networks.
- Verdict rules map RTT, loss, jitter and link type to Great / OK / Poor and pick the single most useful fix.

**Per platform, link type (Wi-Fi vs Ethernet) for the advice text:**

| Platform | API |
|---|---|
| macOS / iPadOS | `NWPathMonitor`, `usesInterfaceType(.wifi / .wiredEthernet)` **[verify]** |
| Android | `ConnectivityManager` → `NetworkCapabilities.TRANSPORT_WIFI / TRANSPORT_ETHERNET` **[verify]** |
| Windows / Linux | later, with those shells |

---

## 3. HDR

**What the user sees:** HDR games look right on HDR screens. The rest of the screen does not change when the stream is SDR.

**Shared (rp-core):**
- Ask the console for `H265Hdr` only when `DisplayCaps.hdr10` is true. Otherwise ask for H.265 SDR.
- The codec is fixed at session start. If the window moves to a screen with different HDR support, offer a one-tap "Restart in HDR / SDR" rather than restarting silently.
- v1: no shader tone mapping of our own on any platform. Apple uses the system's (via `CAEDRMetadata`, already in the code). Android passes through to the display. Windows and Linux pass PQ through, and highlights may clip on dim panels. v2 adds our own PQ tone map scaled to the reported peak luminance, starting with Windows (`GetDesc1`), where Microsoft recommends it over `SetHDRMetaData`.

**Per platform:**

| Platform | Detect HDR | Output |
|---|---|---|
| macOS | `NSScreen.maximumPotentialExtendedDynamicRangeColorComponentValue > 1.0` means EDR is possible; react to `didChangeScreenParametersNotification` **[docs]** | **The code today** (`crates/rp-media/src/apple/present.rs:233-282`): `RGBA16Float` + `kCGColorSpaceITUR_2100_PQ`, with HDR10 `CAEDRMetadata` set on PQ-encoded content. Apple's `edrMetadata` page says the metadata needs a float format **and a linear colorspace**; Apple's own `CAEDRMetadata.h` comment (cited in the code) covers PQ-normalised content. **Decision needed (rp-media):** keep the system tone mapping, which costs an extra pass and latency per Apple **[docs]**, or remove the metadata and pass PQ through. Measure both with the lag test. Set `wantsExtendedDynamicRangeContent` **only while the stream is HDR** **[docs]**. |
| iPadOS | `UIScreen.potentialEDRHeadroom > 1.0` (iPadOS 16+) **[docs]** | Same layer setup. |
| Android | `Display.getHdrCapabilities().supportedHdrTypes` contains HDR10 (API 24+; possibly deprecated in API 34 in favour of `Display.Mode.getSupportedHdrTypes()` **[verify]**). HDR10 is **not guaranteed**; only HLG10 is mandated from Android 13 **[docs]**. | Keep MediaCodec → **SurfaceView** (`TextureView` tone-maps to SDR on API 33+) **[docs]**. The console's HEVC SEI should carry the metadata; if it does not, set `KEY_COLOR_TRANSFER`=ST2084, `KEY_COLOR_STANDARD`=BT2020 and `KEY_HDR_STATIC_INFO` **[docs]**. |
| Windows | `IDXGIOutput6::GetDesc1().ColorSpace == G2084_P2020`. Pick the output with the most overlap with the window, and call `IDXGIFactory1::IsCurrent` each frame **[docs]**. | Flip-model swapchain, `R10G10B10A2_UNORM`, `SetColorSpace1(RGB_FULL_G2084_NONE_P2020)`. **Do not** use `SetHDRMetaData` (Microsoft: not guaranteed to reach the display); tone-map to the `GetDesc1` luminance range instead. Scale SDR UI to the SDR white level **[docs]**. |
| Linux | Wayland compositor exposes `wp_color_manager_v1` (staging protocol; wayland.app lists KWin, Mutter and Hyprland as supporting it, and Sway and Weston as not; the version numbers it shows need checking) **[docs/verify]** | Vulkan swapchain `VK_COLOR_SPACE_HDR10_ST2084_EXT` + optional `VK_EXT_hdr_metadata`. X11: SDR only **[verify, secondary sources]**. |

---

## 4. Upscaling

**What the user sees:** a sharper picture when a 1080p stream fills a Retina or 4K screen. A toggle in settings is on automatically only where it is measured to be cheap.

**Shared (rp-core):** enable only when the output pixel size is at least 1.25× the stream size, `DisplayCaps.upscaler` is not None, the stream is SDR, and the upscale pass's **GPU time** p95 is under 1 ms on that device, with no rise in decoded→glass. GPU time is measured with `MTLCommandBuffer.gpuStartTime/gpuEndTime` on Apple and timestamp queries on D3D11 and Vulkan. The lag test's CPU timestamps cannot show GPU cost. HDR is excluded in v1: MetalFX documents an `hdr` processing mode but nothing more, and FSR 1 wants tonemapped, gamma-like input **[docs]**.

**Per platform:**

| Platform | Upscaler | Notes |
|---|---|---|
| macOS 13+ / iPadOS 16+ | `MTLFXSpatialScaler`; check `supportsDevice` at runtime **[docs]** | Temporal needs motion and depth, which video does not have, so spatial only **[docs]**. Pipeline: the YUV→RGB pass renders into a **private** RGB texture at stream size (perceptual mode wants gamma-encoded 0–1, which our BT.709 output already is) → scaler → **private** output texture at drawable size (storageMode must be private) → one draw into the drawable **[docs]**. The drawable cannot be the output directly (undocumented, so assume no). Create the scaler only when the size changes; creation is expensive **[docs]**. |
| Windows | AMD **FSR 1** (EASU + RCAS), MIT licence, single-image RGB input, HLSL **[docs]** | Runs in our own D3D11 present pass. Vendor driver super-resolution via `VideoProcessorSetStreamExtension` relies on undocumented GUIDs, so skip it. NVIDIA RTX Video SDK is an optional later route **[docs]**. |
| Linux | FSR 1, GLSL/Vulkan path **[docs]** | In the Vulkan present pass. |
| Android | **Snapdragon GSR 1, opt-in (proposed 2026-12-06)** | Spec in `docs/android-upscaling.md`. SDR 8-bit only, inside the GL path Smoother motion already uses. HDR keeps MediaCodec → SurfaceView. Ships off (Beta) until a same-clock A/B shows the GL path adds ≤ 2 ms decoded→glass and the pass stays under 1 ms GPU p95. Originally "None in v1": routing through GL/ImageReader risks losing HDR and adds latency **[docs]**. Google's Media Enhancement API (surface in, surface out, on-device AI) could be an experiment later; its latency, API level and device list are undocumented **[docs]**. |

---

## 5. Picture-in-picture

**What the user sees:** the game keeps playing in a small floating window while they use other apps (waiting in a queue, a cutscene).

**Shared (rp-core):** pip on/off events. The engine keeps the session and audio running and pauses nothing. **ADR-8 change needed:** suspending the session on backgrounding must make an exception while PiP is active.

**Risks to test first, before building Apple PiP:**
1. **iPadOS input:** a backgrounded app may not receive GameController input (on macOS it needs `GCController.shouldMonitorBackgroundEvents`) **[verify]**. **Decision:** iPad PiP is view-only. Input resumes when the user returns to full screen.
2. **iPadOS Metal:** iOS terminates apps that issue Metal commands in the background. While PiP is active on iPad, the Metal presenter must **stop**, not run alongside. Only the sample-buffer path draws.

**Per platform:**

| Platform | How | Notes |
|---|---|---|
| macOS 12+ / iPadOS 15+ | `AVPictureInPictureController` with a `ContentSource(sampleBufferDisplayLayer:playbackDelegate:)`. PiP **cannot** come from a `CAMetalLayer` **[docs]**. | While PiP is active, the sink also hands each decoded `CVPixelBuffer` (wrapped in a `CMSampleBuffer`, `kCMSampleAttachmentKey_DisplayImmediately` = true, no control timebase) to the layer's `sampleBufferRenderer` (`AVSampleBufferVideoRenderer`, macOS 14 / iPadOS 17; layer `enqueue` is discouraged from then on) **[docs]**. No second decode. Delegate: `timeRangeForPlayback` returns an infinite duration (live), `requiresLinearPlayback = true`, `isPlaybackPaused` false. iPadOS needs the Background Modes "Audio, AirPlay, and Picture in Picture" capability and the `.playback` audio session **[docs]**. No macOS entitlement is documented **[verify]**. The PiP window gets neither HDR nor upscaling, which is fine at its size. |
| Android 8+ (API 26) | Native PiP. `supportsPictureInPicture` + `configChanges` in the manifest. `setAutoEnterEnabled(true)` on API 31+, `enterPictureInPictureMode()` from `onUserLeaveHint` on API ≤30. Fixed 16:9 ratio, `setSeamlessResizeEnabled` **[docs]** | Do not pause in `onPause`. Check `FEATURE_PICTURE_IN_PICTURE`; low-RAM devices lack it. The PiP window is not focusable, so **test whether controller input still reaches the app** **[docs/verify]**. SurfaceView rendering in PiP is very likely but not stated **[verify]**. |
| Windows | Small borderless `HWND_TOPMOST` window **[verify]**. `AppWindowPresenterKind.CompactOverlay` only if the shell is WinUI 3 **[docs]**. | |
| Linux | X11: always-on-top via SDL3 `SDL_SetWindowAlwaysOnTop` **[verify]**. Wayland: no standard always-on-top or PiP protocol has shipped (proposals: wayland-protocols MR 132 and MR 369) **[verify]**. Offer a small window and say plainly that staying on top depends on the desktop. | |

---

## Ownership

| Work | Proposed owner |
|---|---|
| Network probe, `network` JSON fields | rp-proto (6d) |
| Stats aggregation, verdicts, `DisplayCaps` logic, codec choice | rp-core (6d) |
| Apple presenter: glass-time bug, EDR toggle and the keep/drop `CAEDRMetadata` decision, MetalFX pass, GPU timing, PiP sample-buffer output | rp-media (c7) |
| Per-frame timing ring for percentiles | rp-media + rp-core |
| Don't-fragment socket option | rp-net (c7) |
| FFI surface: `DisplayCaps` in, verdict and lag events out | rp-ffi (a0) |
| Swift UI: verdict card, lag number, HDR prompt, PiP button, capability detection | apps/apple (a0) |
| Android, Windows, Linux parts | when those shells exist |

## Sources read (2026-11-26)
Apple: developer.apple.com/documentation/metalfx (MTLFXSpatialScaler, descriptor, outputTexture); WWDC22 10103 (MetalFX); avkit/avpictureinpicturecontroller/contentsource; avfoundation/avsamplebuffervideorenderer/enqueue; avpictureinpicturesamplebufferplaybackdelegate; avfoundation/configuring-your-app-for-media-playback; quartzcore/cametallayer (wantsExtendedDynamicRangeContent, edrMetadata, framebufferOnly); WWDC22 110565 (EDR); appkit/nsscreen EDR properties; uikit/uiscreen EDR headroom.
Android: developer.android.com/develop/ui/views/picture-in-picture; media/grow/hdr-playback; reference Display and MediaFormat; media/ai-enhancement/surface-mode-lifecycle.
Windows: learn.microsoft.com direct3darticles/high-dynamic-range; IDXGISwapChain4::SetHDRMetaData; ID3D11VideoContext::VideoProcessorSetStreamExtension; Microsoft.UI.Windowing.AppWindowPresenterKind; developer.nvidia.com/rtx-video-sdk.
Linux: wayland.app/protocols/color-management-v1; docs.vulkan.org VK_EXT_hdr_metadata; wiki.libsdl.org SDL3 SDL_SetWindowAlwaysOnTop.
FSR: gpuopen.com/fidelityfx-superresolution; GPUOpen-Effects/FidelityFX-FSR `ffx_fsr1.h`.
