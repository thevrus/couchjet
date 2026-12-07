# Android upscaling

Status: proposed, 2026-12-06. Reviewed once (Fable, FIX-FIRST, all nine fixes applied). It changes the Android row of `docs/feature-specs.md` §4 from "None in v1" to an opt-in, measured upscaler. **[docs]** means read in official sources on 2026-12-06 (listed at the end). **[verify]** means it has to be checked on a device before anything is built on it.

## Decision

- Use **Snapdragon Game Super Resolution 1 (SGSR 1)**, not FSR 1. It runs in the OpenGL ES path that Smoother motion already uses.
- It is only for 8-bit SDR streams, only when the picture is enlarged at least 1.25×, and only while the GPU-time and delay budgets hold.

Why not FSR 1:

| | FSR 1 | SGSR 1 |
|---|---|---|
| Passes | Two: EASU, then RCAS (RCAS cannot scale, so it has to be a separate pass) **[docs]** | One: scaling and sharpening together **[docs]** |
| Shader | HLSL and Vulkan GLSL through `ffx_a.h`. APIs listed: DX12, DX11, Vulkan. No GLES path is documented **[docs]** | `#version 300 es` GLSL fragment shader in the repo **[docs]** |
| Mobile cost | Desktop numbers only (0.2 to 0.5 ms at 1440p) **[docs]** | Measured on Snapdragon: 0.30 to 0.48 ms for 1240×576 → about 2.4 MP. Bilinear is 0.16 to 0.25 ms **[docs]** |
| Licence | MIT **[docs]** | BSD 3-clause **[docs]** |
| State | Superseded by FSR 3/4 on GPUOpen. The repo looks frozen **[docs]** | v1.0.0 (2023), with a temporal v2 alongside **[docs]** |

Both use a 12-tap Lanczos-like kernel. SGSR does it in one pass, which halves the extra framebuffer writes on a tiled mobile GPU. Spending that budget on FSR 1 buys nothing for video.

Not usable at all: FSR 2/3/4, DLSS, SGSR 2 and Arm ASR. Arm ASR is temporal and derived from FSR 2 **[docs]**. All of them need motion vectors and depth from the game, and a video stream has neither.

The user-facing name is "Sharper picture". It is not "FSR" and not "Snapdragon".

## Who gains

These are the stream sizes `fitRows` (`AppSettings.kt:31`) picks against the 16:9 picture each screen shows.

| Device | Picture rows | Stream | Scale | Upscaler runs? |
|---|---|---|---|---|
| 1080p phone (2400×1080) | 1080 | 1080 | 1.0× | No |
| QHD phone (3200×1440) | 1440 | 1080 | 1.33× | Yes |
| Tablet (2560×1600) | 1440 | 1080 | 1.33× | Yes |
| 4K TV / SHIELD | 2160 | 1080 | 2.0× | Yes, if the budget holds |
| Any phone, Light quality (540) | 1080 | 540 | 2.0× | Yes |

Most 1080p phones on a good link gain nothing. That is correct, and it is why the 1.25× gate exists.

## What the old spec feared, and the answer

`feature-specs.md:116` said that routing through GL/ImageReader "risks losing HDR and adds latency".

- **HDR:** this spec doesn't touch it. HDR and 10-bit streams stay on the direct decoder→window path, as Smoother motion already does (`framegen.rs:34`).
- **Latency:** this is the real cost, and it is measured instead of assumed. The GL path exists today and shows a 60 fps frame "at once" with one draw (`framegen.rs:22`). It still has to beat or match the direct path on decoded→glass before the toggle can default on (see Gate).

## Pipeline

What exists today in `crates/rp-media/src/android/`:

- **Direct path (default):** MediaCodec → `ANativeWindow` of the SurfaceView. The compositor scales it.
- **GL path (Smoother motion):**
  - MediaCodec → `AImageReader` (PRIVATE, `GPU_SAMPLED_IMAGE`) → `samplerExternalOES` → GLES 3.0 draw into the window.
  - The window buffers are **stream-sized** (`gl.rs:464`), so the compositor still does the enlarging.

New, inside the GL path:

1. **Blit:** external texture → private `RGBA8` texture at stream size. `blit.frag` already does the crop and the driver's YUV→RGB.
   - A separate pass is needed because SGSR uses `textureGather` on a `sampler2D` **[docs]**, and gather on an external sampler isn't a documented option.
   - The output is gamma-encoded BT.709 in 0–1. That is what SGSR's 8/255 thresholds imply. The repo doesn't state it **[docs, inferred]**.
   - When Smoother motion is on, the generated frame comes out at this point instead (its warp pass renders here, not into the window).
2. **SGSR pass:** `RGBA8` texture → window back buffer at **output size**.
   - Set `OperationMode` to 1 (RGBA) with the default `EdgeSharpness` of 2.0 and an `EdgeThreshold` of 8/255. Those are the repo's mobile defaults **[docs]**. Edge-direction mode stays off.
   - Vendor one file, `sgsr1_shader_mobile.frag`, with its licence header.
   - Strip its `#version` line, because `Program::new` prepends its own header (`gl.rs:264`). The prepended header carries the version and extension chosen by the probe (see GLES version).
   - Pair it with a vertex shader of our own. The repo ships fragment only **[docs]**.
3. **Window geometry and output size:**
   - Native code has no view size today: `surfaceChanged` is empty (`StreamActivity.kt:407`), and `Gl.size` drives both the viewport and `able()`.
   - Add `McSink::set_output_size(w, h)`, called from `surfaceChanged` with physical pixels.
   - Split `Gl.size` into `stream` and `output`.
   - The sink computes the scale (output / stream, longer axis) at `configure`. That gives the stream-start decision.
   - While upscaling, `set_buffers_geometry` takes the output size. It is re-set on `set_output_size` (rotation, split screen, a TV mode change), and the EGL surface is recreated then, not per frame.
   - With upscaling off, the buffers stay stream-sized as today.

**Capability probe.** SGSR declares `#version 300 es` but calls `textureGather` with a component argument. That is core in GLES 3.1, or `GL_EXT_texture_gather` on 3.0 **[docs + verify]**. Our context asks for ES 3 (`gl.rs`).

No GL context exists before a GL-path stream, so probe once per app install and OS version, on an `EGL` pbuffer context, and cache the result:

- Read `GL_VERSION` and `GL_EXTENSIONS`.
- If 3.1+, the prepended header uses `#version 310 es`.
- Else, if `GL_EXT_texture_gather` is present, it uses `#version 300 es` plus `#extension GL_EXT_texture_gather : require`.
- Else, no upscaler.
- Compile and link the SGSR program. Failure means no upscaler, logged once to logcat (tag `rp-media`).
- Check `GL_EXT_disjoint_timer_query`. Without it the budget can't be proven, so there is no upscaler unless `RP_MEDIA_UPSCALE=sgsr` forces one.

Only a passing probe makes the Settings switch visible and lets a stream enter the GL path for upscaling.

**Switching paths.** The decoder renders into either the window or the reader, never both. The sink can still move it during a stream: it drops the session and asks for an IDR, as `set_frame_generation` and a framegen failure already do (`mod.rs:469`, `mod.rs:546`). So:

- **At stream start**, use the GL path if Smoother motion is on, or if Sharper picture is on, the probe passed and the scale is ≥ 1.25×.
- **Budget failure with Smoother motion off:** reopen on the direct path (one IDR) with stream-sized buffers. A stream must never sit on the GL path paying its cost for nothing.
- **Budget failure with Smoother motion on:** stay in GL, draw bilinear into stream-sized buffers, and let the compositor scale as today.
- **A rotation that drops the scale below 1.25×:** handled the same way as a budget failure.

## Gate

The gate lives in `rp-media`, as Apple's MetalFX rule does (`apple/present.rs:127`). `DisplayCaps` and an `rp-core` gate exist only in `feature-specs.md`, not in code. Moving both platforms' gates to `rp-core` is a separate change. Write the gate as a pure function so it can be unit-tested.

Run SGSR only when all of these hold:

- The probe passed.
- 8-bit SDR BT.709 at 1920×1080 or less, the same check as `fits` (`framegen.rs:111`).
- Output size / stream size ≥ 1.25 on the longer axis.
- The SGSR pass's GPU-time p95 is < 1.0 ms over a 120-frame window. A failure counts only after **3 consecutive failing windows** (about 6 s at 60 fps), so one hitch doesn't kill it.

How GPU time is measured:

- Use `GL_EXT_disjoint_timer_query`, with `TIME_ELAPSED_EXT` around the SGSR draw only.
- Use a small ring of queries (4), because a real and a generated frame can each have an SGSR draw in flight.
- Read results one frame late, and drop a sample when `GPU_DISJOINT_EXT` is set **[docs]**.
- Tiled GPUs may give coarse timestamps or one timestamp per FBO **[docs]**. The SGSR draw is its own render pass into the window, so it gets its own timing.

Keep it apart from framegen's budget:

- `interpolate` times its own draw with `glFinish` and feeds `pacer.ran` (`framegen.rs:522`).
- The SGSR draw for a generated frame goes **after** that timed span, so it is not counted in `took_us`.
- `REAL_EARLY` (3 ms, `framegen.rs:78`) is how early the real frame is drawn before its slot. It must now cover blit plus SGSR. Re-measure it at 4K output, and raise it by the measured SGSR p95 if needed.

What happens when the budget fails:

- Switch paths as above for the rest of the stream.
- Remember the failure per device model and output size, in app storage (not the network).
- After failures in two separate streams, the switch reads "Off on this screen (too slow)".
- The stored failure expires on an app update or an OS update, because drivers change.

Defaulting on needs both:

- A side-by-side run on the same device and the same stream (direct path vs GL path with SGSR) shows a decoded→glass p95 rise of ≤ 2 ms.
- A person has judged the picture. Until both are recorded for at least one phone and one TV, the toggle is **off by default** and labelled Beta.

## Measuring decoded→glass on both paths

Neither path records glass time today. `gl.rs` looks up `EGL_ANDROID_get_frame_timestamps`, but its `last_shown` (`gl.rs:827`) only feeds the pacer's phase, and nothing on Android writes `glass_us_sum`.

The A/B has to use **one clock for both paths**. The EGL display-present time and MediaCodec's render callback are different events, so a 2 ms comparison across them is unsound. Do this:

- **A/B source (the gate's evidence):** take per-layer present times from `adb shell dumpsys SurfaceFlinger --latency <layer>` for the SurfaceView layer. Match them to decode-done times logged by the sink with the same `CLOCK_MONOTONIC` **[verify that its columns and units hold on each test device]**. It is the same tool for both paths, it is offline, and it needs no app code.
- **Live stats (later, nice to have):**
  - On the GL path, record frame id → pts and fill `glass_us_sum` from `EGL_DISPLAY_PRESENT_TIME_ANDROID`.
  - On the direct path, `AMediaCodec_setOnFrameRenderedCallback` is **[verify]**. It is probably API 33, which is above `minSdk` 30. Look it up at run time with `dlsym`, and leave the stat empty where it's missing.
  - Never compare the two live numbers against each other.

## Interfaces

- `McSink` gains:
  - `set_upscale(bool)`, which behaves like `set_frame_generation` (`mod.rs:469`): a change mid-stream takes effect at the next IDR.
  - `set_output_size(w, h)`.
  - `upscaler_available() -> bool`, from the cached probe.
  - These are exposed through rp-ffi, so the Kotlin bindings regenerate.
- No `DisplayCaps` in v1 (see Gate).
- The env override is `RP_MEDIA_UPSCALE=sgsr|off`, matching Apple's `RP_MEDIA_UPSCALE=metalfx`.
- Stats:
  - `upscale: off | sgsr | bilinear-fallback`
  - `upscale_gpu_p95_us`
  - Both go into the overlay line and the diagnostics report.
- Settings (Kotlin):
  - Add a "Sharper picture" switch under Picture: "Sharpens the picture when the screen is larger than the stream. Uses a little more battery."
  - It is hidden when `upscaler_available()` is false.
  - Per the copy rule, it uses no semicolons.

## Licence

Vendor the one SGSR GLSL file with its BSD 3-clause header. Add the notice to `apps/licenses` and the in-app licence list.

## Build order

1. **Prereq:** the decode-done log on the same monotonic clock, plus a script that joins it with `dumpsys SurfaceFlinger --latency`. Prove it on a device with one baseline run of the direct path.
2. **Prereq:** GL path vs direct path, decoded→glass at 60 fps, measured with that script. For the GL run, force Smoother motion on with a 60 fps game so nothing is generated (`RP_MEDIA_FRAMEGEN=1`). If the GL path alone costs more than 2 ms p95, stop here. The upscaler can't pay for that.
3. Add `set_output_size` and the `Gl.size` split, then the capability probe on a pbuffer.
4. Blit to `RGBA8`, the SGSR pass and the window geometry change. Force it with `RP_MEDIA_UPSCALE=sgsr`. Log GPU time from the query ring.
5. Add the gate function in `rp-media` with unit tests: scale threshold, SDR check, p95 window, 3 consecutive windows, dropping disjoint samples, and the two-stream memory with expiry. Then wire the switch back to the direct path, and re-measure `REAL_EARLY`.
6. FFI, stats and the Settings switch (off by default, Beta).
7. Device runs:
   - SHIELD TV at 4K (2× scale, the worst GPU-time case).
   - One QHD phone or tablet.
   - One phone on Light quality.
   - A person judges the picture each time.
   - Record the numbers in this doc. Default it on only where the gate's numbers hold.

## Risks

- **SHIELD's GPU at 4K output:**
  - SGSR cost scales linearly with output pixels **[docs]**. 8.3 MP is about 3.5× Qualcomm's test output.
  - Extrapolating their 0.30 to 0.48 ms gives roughly 1.0 to 1.7 ms on Adreno 6xx/7xx. Tegra X1 is older and is not an Adreno.
  - The TV may fail the 1 ms budget. That is the gate working, not a bug.
- **Non-Adreno GPUs (Mali, Tegra):** the shader is plain GLSL and "tailored to Adreno" **[docs]**. Correctness elsewhere is **[verify]** on each device run.
- **Compositor overlay:** the window buffer grows from stream size to screen size. SurfaceFlinger may still place it on an overlay plane, but that isn't guaranteed **[docs: HWC overlay support varies by device]**. The glass-time comparison catches it.
- **Battery:** a full-screen GL pass every frame. Measure it with `dumpsys batterystats` over a 30 min run on the phone **[verify]**.
- **Smoother motion + Sharper picture together:** the costs add up in each frame slot. They are measured apart (see Gate), so a failing upscaler doesn't turn off frame generation. `REAL_EARLY` has to cover both.

## Ownership

| Work | Owner |
|---|---|
| Blit/SGSR pass, probe, output size, window geometry, GPU timing, gate, decode-done log | rp-media session |
| `set_upscale`, `set_output_size`, `upscaler_available`, stats over FFI | rp-ffi session |
| A/B join script for `dumpsys SurfaceFlinger --latency` | rp-media session (under `tools/`) |
| Settings switch, copy, licence list | Android app owner |
| Device runs, picture judgment | A person with a slot in the device queue |

## Sources read (2026-12-06)

- FSR 1:
  - gpuopen.com/fidelityfx-superresolution
  - github.com/GPUOpen-Effects/FidelityFX-FSR (README, `ffx-fsr/ffx_fsr1.h`, partly)
- SGSR:
  - github.com/SnapdragonStudios/snapdragon-gsr, now github.com/SnapdragonGameStudios/snapdragon-gsr (README, `sgsr/v1` README, `sgsr/v1/include/glsl/sgsr1_shader_mobile.frag`)
- Arm ASR: github.com/arm/accuracy-super-resolution
- Android:
  - developer.android.com reference SurfaceTexture and ImageReader
  - ndk reference a-hardware-buffer
  - source.android.com graphics arch-tv, arch-sv-glsv and hwc
- Khronos:
  - EXT_disjoint_timer_query
  - VK_ANDROID_external_memory_android_hardware_buffer
  - vkCmdWriteTimestamp
- Not reached:
  - The Qualcomm developer page
  - Per-method API levels for SurfaceTexture and ImageReader
  - Whether the HWC scales a smaller SurfaceView buffer (the docs don't say)
- context7 was unavailable (not signed in).
