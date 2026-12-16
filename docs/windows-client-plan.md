# Windows client: plan

Status: plan, 2026-12-10. Frame generation stays. A 30 fps game is shown at 60, and at 90 when the GPU can hold it. What changed since 2026-11-29 is the engine: RIFE 4.22 lite and AMD AMF frame-rate conversion ship, and NVIDIA's Optical Flow DLL stays out of the installer until its licence allows an AGPL app to load it. Decode and present stay as written in [windows-video-backend.md](windows-video-backend.md). Nothing below has run on Windows hardware. Nobody here has a Windows PC on the PS5's network.

The audience signal is what people bookmarked in the three weeks after GTA 6's launch, not what the replies argued. Counts are the bookmark totals on those posts:

| Post | Bookmarks | Likes | Views | Date |
|---|---:|---:|---:|---|
| SmoovPlay, Remote Play plus frame generation | 3,906 | 9,534 | 585k | 2026-11-17 |
| Elgato capture card plus Lossless Scaling | 2,243 | 2,750 | 629k | 2026-12-02 |
| Official PS Remote Play plus DLSS | 903 | 2,440 | 777k | 2026-11-18 |
| Veyra demo, Destin, 60 vs 30 | 72 | 387 | 42k | 2026-11-25 |

The official-app post had the most views and the fewest bookmarks per view. The installer people would actually run does not contain a frame generator. See below.

## Goal

A Windows app as good as the Mac one. A 30 fps game is shown at 60, and at 90 when the GPU and the display can hold it. It is judged by the lag test (`docs/feature-specs.md`), like every other platform. 120 is a later measurement, not a launch rate.

Handhelds that run Windows depend on this plan through phase 4 (`docs/handheld-plan.md`).

## What already exists

- Video: `crates/rp-media/src/windows/` (Media Foundation decoder MFT, D3D11 texture, our own flip-model swap chain with a waitable object, maximum frame latency 1). Wired in by c3940b8. It has never run on Windows. The design and its risks are in [windows-video-backend.md](windows-video-backend.md). The biggest open risk is still whether the MFT is really 1-in/1-out on our streams.
- Audio: `rp-audio` plays through cpal, which uses WASAPI on Windows.
- Pacing and repeat detection, shared by every platform: `crates/rp-media/src/pace.rs`, `dedup.rs`. The interpolator is the only platform-specific piece. On Apple it is VideoToolbox in `apple/framegen.rs` (about 10.6 ms a frame for 1080p on an M5, 2026-11-27). Android has its own pass.
- Missing: an app, controller input, `rp play` on Windows (`rp-cli/src/play_cmd.rs` is macOS-only today), and a Windows interpolator.

## Competition

Read from each project's own README, docs, or installer on 2026-12-10. A star count is GitHub's, that day.

| Project | What it is | License | Frame generation they actually document | What we take |
|---|---|---|---|---|
| **SmoovPlay** ([smoovplay/smoovplay](https://github.com/smoovplay/smoovplay), 416 stars) | Windows app on a patched chiaki-ng. The post people saved. | MIT | RIFE 4.22 lite through TensorRT. Live 30 fps PS5 game at 90 fps: 35.4 and 35.8 ms median, RTX 4070 Ti SUPER, Ethernet, 17 Nov 2026. About 22 ms of that is the hold. One 1080p frame about 9 ms after their fast forward pass. 60 and 90 have a published live number. Their README says 120 does not. FSR 1 at about 0.1 ms. | The model, the fast forward pass, the engine cache, the rates, the "one generator" rule, the test that scores a generated frame against the real frame it replaced. Reimplement. Their chiaki-ng patch is unnecessary: we already decode. |
| **PushFPS** ([DosukaSOL/PushFPS](https://github.com/DosukaSOL/PushFPS)), built on Veyra ([Likely7/Veyra-NRVideo](https://github.com/Likely7/Veyra-NRVideo), GPL-3.0) | Capture card first. PS5 Remote Play, Moonlight, and Xbox are extra sources. | GPL-3.0 | On an RX 9070 XT, real PS5 1080p GTA capture: AMD AMF FRC 31.9 dB and 21.8 ms median; RIFE 4.26 33.4 dB and 37–40 ms. Live HUD Lock, Crosshair Hold, a block-match cut test, full-size rebuild from warp grids (25 dB against 17 dB for enlarging the half-size picture). | Those rules and the AMF-before-RIFE order. Small algorithms, with the GPL notices. |
| **PXPlay** experimental 3.2.0 ([streamingdv/PSPlay-Application-Hosting](https://github.com/streamingdv/PSPlay-Application-Hosting), 460 stars) | Paid Windows and Mac client. Closed. | Proprietary | The 18 Nov 2026 experimental build is an upscaler: DLSS 4.5, RTX Video, DLSS 5 (`nvngx_dlssnr.dll`, which they are not allowed to ship; the user supplies a signed NVIDIA file), FSR 4.1, Apple VSR. Their own note: a video stream has no depth, so motion is estimated and the result is more modest than in a PC game. They publish, on an RTX 5080 at 1080p: DLSS 5 about 5 ms, the lighter network about 3 ms, DLSS 4.5 about 1 ms, RTX Video Ultra about 3.7 ms. "Frame generation still works on top" is one line, with no method and no latency. | The split-view comparison and the "user supplies the NVIDIA file, we check the signature" pattern. The upscaler is a later pass, after FSR 1. |
| **NitLink** ([nitlink-dev/nitlink](https://github.com/nitlink-dev/nitlink), 112 stars) | Capture-card viewer. HDR10, VRR, low-latency preview. | MIT for the viewer | Frame generation is a Steam build only. The engine and the models are not in the repo. Documented behaviour: 30 shown at 60, in SDR and HDR; 40 or 60 shown at 120 on a 120 Hz display. It adds delay and does not change the game's own response. | Nothing to compile. It is the clean statement of the capture-card product people also saved. |
| **Lossless Scaling** (Steam, THS) | Any window, any recent GPU. The other post people saved. | Proprietary | LSFG 3 (10 Jan 2025): locked base of 30 minimum, 40 preferred, 60 ideal, at 1080p. Flow scale 75% at 1440p, 50% at 4K. LSFG 3.1 (11 Jun 2025): a performance mode that can cut GPU load by up to half. Turns off below 10 fps. | Nothing to compile. It is the bar a capture-card user already owns. Leave it off while ours is on. |
| **chiaki-ng** ([chiaki-ng/chiaki-ng](https://github.com/chiaki-ng/chiaki-ng), 3,517 stars) | The open Remote Play client on Windows, Linux, Mac, and others. | AGPL-3.0 | No frame generation in the upstream tree (searched 2026-12-10). SmoovPlay carries its own patch. | Nothing. Our client is our own. |
| **Sony PS Remote Play** 9.5.1.11260 | The official Windows app. Installer inspected locally: `RemotePlayInstaller_9.5.1.11260_x64.exe`, InstallShield 30, product "PS Remote Play", company Sony Interactive Entertainment Inc. The embedded Authenticode certificate is issued to that company (GlobalSign EV, valid 22 Dec 2025 through 23 Dec 2027). SHA-256 `26836ac00e0cf3ac081b5eadab90a62ab414e97705137ff36805126c9ae219f1`. Prerequisites named in the setup stream: WebView2 Runtime Evergreen Bootstrapper, Visual C++ v14 x64. | Proprietary | No `DLSS`, `NVIDIA`, `RTX`, or `Smooth Motion` string anywhere in the installer. The app payload is compressed, so this is the installer, not a disassembly of the installed exe. | Nothing. NVIDIA's RTX Video FAQ (updated 9 Oct 2025) says DLSS does not work on streamed video, and RTX Video Super Resolution is documented for Chrome, Edge, Firefox, and VLC. Smooth Motion (updated 5 Sep 2025) is a switch on a DirectX 11, DirectX 12, or Vulkan game. |
| **SaturnProject** ([Ohhvalvaa/SaturnProject](https://github.com/Ohhvalvaa/SaturnProject), 0 stars) | A chiaki-ng Windows fork with its own presenter. | AGPL-3.0 | Source is real: `framegen.cpp` loads `NvOFFRUC.dll` (one FRUC instance per process), `ofi.cpp` is NVIDIA Optical Flow plus their shader, `dlssg.cpp` feeds DLSS Frame Generation and FSR 3 with optical-flow vectors, constant depth 0.9, and a static camera. Their header says a probe on an RTX 4080 took 1.5 ms at 1080p. Their architecture doc says vendor DLLs are embedded in the exe and extracted to `%LOCALAPPDATA%`. No quality numbers against a held-back real frame. | The "one FRUC instance per process" limit, if we ever load FRUC. Embedding NVIDIA's DLLs in an AGPL binary is the distribution their own licence forbids. See the licence section. DLSS Frame Generation and FSR 3 want the game's motion vectors and depth. A constant depth and a static camera is an experiment, not the path we ship. |
| **Con** ([houqai/Con-app](https://github.com/houqai/Con-app), 23 stars) | PS Plus cloud client. No local console. | GPL-3.0 | Frame generation "doubles the frame rate on the Mac and on Windows with an AMD graphics card." Upscale is FSR 1 and Anime4K everywhere, NIS on Windows. | A data point that an AMD path already exists in another AGPL-adjacent client. Different protocol. |
| **undercabre/chiaki-ng-desktop** | Fork whose description says free NVIDIA optical-flow frame generation. | AGPL-3.0 | The README served on 2026-12-10 is upstream chiaki-ng's. A code search for `NvFRUC`, optical flow, and framegen returned nothing. | Ignore until the repository actually contains the feature. |
| **crz101/ps5-remote-play-120fps** | Launch scripts and a settings file for SmoovPlay plus chiaki-ng. | n/a | Their own RTX 5090 notes: 103–117 fps and 24–38 ms on the Remote Play route; 1440p capture at half detail held 120–121 fps at 33–35 ms; 4K full detail fell to 53 fps and 82 ms. | A player's log, not SmoovPlay's published result. It agrees with SmoovPlay that 4K does not fit the network. |

Smaller forks (KVLR's SmoovPlay fork, Greenframe's Xbox-into-SmoovPlay experiment, `lsfg-vk` on Linux, jailbroken-PS5 frame generation) do not change the Windows client. `lsfg-vk` is a port of a proprietary model and is not ours to ship.

## Decisions

These keep the 2026-11-29 choices that are still right, and replace the interpolator choice.

- **No Android-on-Windows route.** Microsoft removed the Windows Subsystem for Android from the Store on 2025-03-05.
- **The game gets its own window**, using rp-media's HWND flip-model swap chain. The video does not go in a WinUI `SwapChainPanel`. That needs a composition swap chain (`FLIP_SEQUENTIAL`, `DXGI_SCALING_STRETCH`), and the docs do not say whether tearing presents work there.
- **The interpolator sits where VideoToolbox sits** in `apple/framegen.rs`. Same rules from `pace.rs`: only while the game renders 30, never across a cut, a slow interpolator rests instead of queuing, a real 60 passes through.
- **Three backends, in this order.** Pick at startup from the GPU. One of them runs. Lossless Scaling, NVIDIA Smooth Motion, and AMD Fluid Motion Frames stay off for our window while it does, because a second generator interpolates the frames we just made. SmoovPlay's README says the same.
  1. **AMD: AMF Video FRC**, in the Adrenalin driver. The public headers are MIT (`GPUOpen-LibrariesAndSDKs/AMF`, `amf/doc/AMF_FRC_API.md`). We ship the headers. The implementation is `amfrt64.dll`, which the driver already installed. DX11 is supported since AMF 1.4.34 (Adrenalin 24.6.1). Formats include NV12 and P010, so the decoder texture can go in without a colour conversion. Mode `FRC_ON` doubles the input rate. `FRC_ONLY_INTERPOLATED` (the default) returns only the generated frame, which matches our pacer: we already have the real frames. `AMF_FRC_USE_FUTURE_FRAME` defaults to false; turning it on adds one extra frame of delay, so it stays off. `AMF_FRC_INDICATOR` defaults to true and would draw a square in the corner; we set it false. Profile `FRC_PROFILE_HIGH` for up to 1440p. On low confidence the default fallback duplicates the frame rather than blending it, which is what we want across a cut. PushFPS measured the SUPER profile at 21.8 ms median on an RX 9070 XT, against 37–40 ms for RIFE.
  2. **Everyone else, including NVIDIA: RIFE 4.22 lite.** MIT (`hzwer/ECCV2022-RIFE` and `hzwer/Practical-RIFE`). This is the model SmoovPlay measured live. 4.25 and 4.26 scored within ±0.2 dB and cost about 0.8 ms more, so they stay off the menu. On NVIDIA the engine is TensorRT, built once per resolution and cached, with the forward pass captured as a CUDA graph. Their developing notes credit that pass (one warp per direction, inputs downsampled before concatenation) with cutting 1080p from about 16 ms to about 9 ms. On AMD-without-AMF, Intel, and older NVIDIA cards the same network runs through DirectML, which SmoovPlay marks experimental and which is where a 60 fps cap starts. Half motion detail saves about 3 ms and costs 1.5–2 dB; Auto uses it when full detail does not fit 90% of a display tick. The network never runs above 1080p. The picture is rebuilt at full size from the warp grids and the blend mask.
  3. **NVIDIA Optical Flow FRUC (`NvFRUC.dll`) is an optional accelerator, not the build we ship.** It is the right algorithm: two NV12 or ARGB frames in, one interpolated frame out, D3D11 or CUDA, Turing or newer, driver 511.65 or newer ([FRUC guide](https://docs.nvidia.com/video-technologies/optical-flow-sdk/nvfruc-programming-guide/index.html)). The Optical Flow SDK licence, clause 4.e, forbids using the SDK in a way that would subject it to an open-source licence requiring source disclosure, derivative-work licensing, or redistribution at no charge. Couchjet is AGPL-3.0-only. The DLL stays out of the repo and out of the installer. Loading a copy the user installed themselves still needs a licence review before it ships, because the clause is about the SDK becoming subject to the licence, not only about who copies the file. Until that review, NVIDIA users get RIFE.
- **DLSS Frame Generation, FSR 3 and FSR 4 frame generation, and Smooth Motion are the wrong tool.** They are built for a game that can hand over motion vectors and depth. FSR 3's own manual says so. NVIDIA's FAQ says DLSS does not work on streamed video. SaturnProject's constant-depth experiment is recorded above and is not the plan.
- **Upscale is FSR 1** in the D3D11 present pass, already specified in `docs/feature-specs.md`. MIT (`GPUOpen-Effects/FidelityFX-FSR`). SmoovPlay measured it at about 0.1 ms and found RTX Video Super Resolution looked about the same at 1.3–4.9 ms. RTX Video and PXPlay's DLSS 5 path are a later, optional, user-supplied NVIDIA pass, with the same licence gate as FRUC.
- **Rates.** 60 and 90. SmoovPlay has live numbers for both and says 120 has none published. A third in-between frame at 120 is the same code path and stays behind a switch until we measure it on a real GPU.
- **Dips under 30.** GTA 6 on a base PS5 falls into the high 20s in heavy driving. A fixed 2× is then not a steady 60. Raise the insert count so the output stays near the target, and wait about half a second before changing the count. SmoovPlay's dip smoothing is experimental and, by their own note, has not been tried on a real dipping game, so we measure ours before it defaults on. 60-to-120 stays off. Both of their write-ups put that at about one extra frame of delay, which is why `framegen.rs` already refuses a real 60.
- **Audio waits with the picture.** The hold is about one tick at 60 Hz (16.7 ms) plus the processor, and about 22 ms of the 36 ms at 90 Hz. `rp-audio` delays by the same amount the pacer reports, the way SmoovPlay holds chiaki-ng's sound.
- **Controllers:** GameInput (`Microsoft.GameInput`). DualSense adaptive triggers and the lightbar through Microsoft's `DualSenseHelper.h` for USB. Bluetooth uses the HID reports we already build for the Mac.
- **Library window, still undecided:** pure Rust, WinUI 3 in C# (`uniffi-bindgen-cs` 0.12 targets UniFFI 0.32 and `rp-ffi` pins 0.33), or Slint. Decide when phase 4 starts. The handheld plan needs controller focus in that window.
- **Capture cards, OBS, virtual camera, Xbox, and Moonlight are out of this plan.** They are the second product people saved, and NitLink plus Lossless Scaling already cover it. Our window can be measured against Lossless Scaling. We do not become a capture viewer.

## Shared work, before any Windows GPU

These land in the crates Mac, iPad, and Android already share, so the Windows interpolator inherits them.

1. **Cut test in `dedup.rs`.** Today a cut is `CUT_MEAN` 35 and `CUT_SHARE` 0.75: a large luma jump. PushFPS found that a histogram-and-SAD test of that family could not separate a cut from a fast camera turn on console video. SmoovPlay states the same rule in `docs/DEVELOPING.md`: a cut is a sudden jump in frame difference, not merely a large one. Replace it with a motion-compensated block match on a 128×72 luma picture (32 blocks). A cut is when the median best match is still bad. A fast pan finds a match and is motion.
2. **HUD.** `apple/hud.rs` puts back any pixel that matches in both frames, which also restores road, walls, and skin. The rule to port, next to that pass and into the Windows present shader: restore a pixel only when it has sat still for about a second, has an edge, and has a moving background. Crosshair Hold finds the reticle near the centre, takes it out before interpolation, and pastes it back. Reimplement the rule. Their HLSL stays in their tree.
3. **A GTA 6 region mask.** Minimap (bottom left), health and focus (top left), weapon, wanted level, and cash (top right). PushFPS calls those edges estimates from pre-release footage, so the boxes are adjustable. A fixed region of the console's own pixels is more reliable than a pixel test for the game we are asked about. We have no region mask today.
4. **The quality harness, outside the app.** Hold back every second real frame of a 60 fps recording, generate it, and score it against the original: PSNR, the worst patch, HUD smear, and the gain over a 50/50 blend. SmoovPlay's published scores, PyTorch fp16, 3% hitches: Skate 36.2 dB against a 31.0 dB blend and a 28.9 dB repeat; Deadlock 25.8 against 23.2 and 21.1. Run this on a recorded session before choosing AMF, RIFE, or a future FRUC build.

## What we leave in their trees

- Veyra and PushFPS files that use NVIDIA components outside NVIDIA's licence: `AdaMfgUnlock`, `AmpereMfgUnlock`, `NvapiArchSpoof`, `DlssgTransfusion`. Veyra 2.2.4's own limitations line says community runtimes are not a complete official DLSS 5 integration.
- PushFPS Predict. It shows the newest frame immediately and forecasts the next one. They ship it as an experiment.
- ANR. They cannot redistribute it.
- SmoovPlay's launcher, looks, instant replay, and chiaki-ng frame tap. The tap exists because they sit beside chiaki-ng. Our decoder already has the frame.
- Anyone's copy of `NvFRUC.dll`, `nvngx_dlss.dll`, or `nvngx_dlssnr.dll`.

## Phases

0. **Without Windows hardware.** Can start now.
   - `cargo xwin check --target x86_64-pc-windows-msvc -p rp-media -p rp-audio` from the Mac.
   - A GitHub Actions `windows-latest` job running `cargo test -p rp-media`. Unit tests only. That runner has no GPU.
   - The cut-test change and its tests, in `dedup.rs`.
   - Exit: the Windows code cannot silently break, and the new cut test has fixtures for a pan and for a cut.

1. **Decoder on a Windows GPU.** A cloud GPU VM is enough. Recorded clips, no PS5.
   - The held-frames test from `windows-video-backend.md`: the output for access unit n arrives before n+1 is submitted, on H.264 and HEVC.
   - Log decode milliseconds per frame and the software-decode count.
   - Exit: the MFT is 1-in/1-out, or we switch to the FFmpeg d3d11va escape hatch before any presenter work builds on it.

2. **`rp play` on Windows.** Needs a PC on the PS5's network.
   - Present through `MfSink::with_hwnd`, input through GameInput, audio through cpal.
   - Exit: the lag test shows decoded-to-glass time within budget, 0 drops over 30 s, a held controller works, and rumble works.

3. **Frame generation.**
   - RIFE 4.22 lite behind `pace.rs`, switch `RP_MEDIA_FRAMEGEN`, as on the Mac. DirectML first, because it runs on the cloud VM's GPU without an NVIDIA licence. TensorRT on NVIDIA after that.
   - AMF FRC on AMD, same switch, indicator off, future-frame off.
   - HUD rule, crosshair, and the GTA 6 boxes in the present pass.
   - The quality harness on a recorded session, with the numbers written down next to SmoovPlay's and PushFPS's.
   - Exit: a 30 fps game shown at 60, added delay measured, and that delay written next to SmoovPlay's 20 ms (60) and 36 ms (90). 90 is on when the harness says the GPU fits a tick.

4. **The app.** Library window with the Mac's screens, the stream window, PSN sign-in, and pairing. Toolkit chosen here.

5. **Polish.** HDR (PR 4 in the backend doc), FSR 1 (PR 6), dip smoothing under 30, and the licence review for an optional user-supplied `NvFRUC.dll`. 120 stays behind the switch until a live session is measured.

## Open questions

- Does clause 4.e of the Optical Flow SDK licence allow an AGPL app to load a user-installed `NvFRUC.dll`? Until a review says yes, phase 3 ships RIFE and AMF only.
- Does `DXGI_PRESENT_ALLOW_TEARING` behave on our HWND swap chain under Windows 11's compositor with a borderless window? Measure in phase 2.
- How common is the missing HEVC extension on stock Windows? The backend doc's probe reports it.
- AMF FRC on a real PS5 stream of ours, at 1080p, with the indicator off. PushFPS's 21.8 ms is their capture, their GPU, their profile.

## Sources read (2026-12-10)

- SmoovPlay README and `docs/DEVELOPING.md` on `main`.
- PushFPS README, `docs/AMD_AMF_FRC_2026-11-14.md`, `docs/RIFE_DIRECTML.md`, `docs/PUSHFLOW.md`.
- Veyra README at 2.2.4, limitations section.
- PXPlay experimental notes: `streamingdv/PSPlay-Application-Hosting` release `v3.2.0_PC_EXPERIMENTAL` (2026-11-18).
- NitLink README. Lossless Scaling: [LSFG 3](https://losslessscaling.com/lsfg-3/), [LSFG 3.1](https://losslessscaling.com/lsfg-3-1/), [Adaptive Frame Generation](https://losslessscaling.com/adaptive-frame-generation/), Steam app 993090.
- chiaki-ng README. SaturnProject `src/app/framegen.h`, `dlssg.h`, `ofi.h`, `docs/ARCHITECTURE.md`. Con README at v0.5.2. undercabre/chiaki-ng-desktop README and a code search.
- Sony installer `RemotePlayInstaller_9.5.1.11260_x64.exe`, version resource and Authenticode certificate. SHA-256 above.
- NVIDIA RTX Video FAQ, answer 5448, updated 2025-10-09. NVIDIA Smooth Motion, answer 5621, updated 2025-09-05. [NvFRUC programming guide](https://docs.nvidia.com/video-technologies/optical-flow-sdk/nvfruc-programming-guide/index.html). [Optical Flow SDK licence](https://docs.nvidia.com/video-technologies/optical-flow-sdk/license/index.html), clause 4.e.
- [AMF FRC programming guide](https://github.com/GPUOpen-LibrariesAndSDKs/AMF/blob/master/amf/doc/AMF_FRC_API.md), MIT header.
- RIFE MIT licence, `hzwer/ECCV2022-RIFE`. FSR MIT licence, `GPUOpen-Effects/FidelityFX-FSR`.
- This repo: `docs/windows-video-backend.md`, `docs/feature-specs.md`, `docs/handheld-plan.md`, `crates/rp-media/src/apple/framegen.rs`, `dedup.rs`, `pace.rs`.
