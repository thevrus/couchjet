# Android upscaling

Status: proposed, 2026-12-06. Reviewed by Fable (nine fixes applied) and a four-angle cleanup pass. It changes the Android row of `docs/feature-specs.md` §4 from "None in v1" to an opt-in, measured upscaler. **[docs]** means read in official sources on 2026-12-06 (listed at the end). **[verify]** means it has to be checked on a device before anything is built on it.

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
- **Latency:** this is the real cost, and it is measured instead of assumed. The GL path exists today and shows a 60 fps frame "at once" with one draw (`framegen.rs:22`). It still has to beat or match the direct path on decoded→glass before the switch can default on (see Measuring decoded→glass).

## Pipeline

What exists today in `crates/rp-media/src/android/`:

- **Direct path (default):** MediaCodec → `ANativeWindow` of the SurfaceView. The compositor scales it.
- **GL path (Smoother motion):**
  - MediaCodec → `AImageReader` (PRIVATE, `GPU_SAMPLED_IMAGE`) → `samplerExternalOES` → GLES 3.0 draw into the window.
  - The window buffers are **stream-sized** (`gl.rs:464`), so the compositor still does the enlarging.

New, inside the GL path:

1. **Blit:** external texture → private `RGBA8` texture at stream size. `blit.frag` already does the crop and the driver's YUV→RGB.
   - It is a separate pass because SGSR uses `textureGather` on a `sampler2D` **[docs]**. Gather on an external sampler isn't a documented option.
   - The output is gamma-encoded BT.709 in 0–1. SGSR's 8/255 thresholds imply that range, but the repo doesn't state it **[docs, inferred]**.
   - When Smoother motion is on, `warp.frag` renders the generated frame straight into this texture rather than the window, so there is no extra copy. A real frame shown twice is not blitted again.
   - **Worth timing in step 4:** a fused variant. Patch SGSR to read `samplerExternalOES` with four `texture()` taps in place of each gather, so there is no blit pass. On a tiled GPU this saves one stream-size write and read per frame. Keep whichever measures faster.
2. **SGSR pass:** `RGBA8` texture → window back buffer at **output size**.
   - `OperationMode` 1 (RGBA), `EdgeSharpness` 2.0, `EdgeThreshold` 8/255. These are the repo's mobile defaults **[docs]**. Edge-direction mode stays off.
   - Vendor `sgsr1_shader_mobile.frag` with its licence header, and strip its `#version` line. `Program::new` prepends its own header (`gl.rs:264`), which is `#version 310 es`.
   - Pair it with a vertex shader of our own. The repo ships fragment only **[docs]**.
3. **Output size:**
   - Native code has no view size today. `surfaceChanged` is empty (`StreamActivity.kt:407`), and `Gl.size` drives both the viewport and `able()`.
   - First try reading the surface size natively with `ANativeWindow_getWidth/Height` after `set_buffers_geometry(0, 0, …)` (`gl.rs:209`) **[verify that it tracks rotation and split screen]**. Only if it doesn't, add `McSink::set_output_size(w, h)` from `surfaceChanged`.
   - Split `Gl.size` into `stream` and `output`.
   - The sink computes the scale (output / stream, longer axis) at `configure`.
   - While upscaling, `set_buffers_geometry` takes the output size. The EGL surface is recreated only when that size actually changes, not on every `surfaceChanged`.
   - With upscaling off, the buffers stay stream-sized as today.

**Capability probe.** SGSR calls `textureGather` with a component argument, which is core GLES 3.1 **[docs + verify]**. Require 3.1. The 3.0 + `GL_EXT_texture_gather` route is left out: such devices are unlikely to meet the budget, and it would be a second shader header to test.

The probe runs on a background thread on an `EGL` pbuffer context, the first time Settings opens or a stream starts, never at launch. It does this:

- Read `GL_VERSION`. Anything below 3.1 means no upscaler.
- Check `GL_EXT_disjoint_timer_query`. Without it the budget can't be proven, so there is no upscaler unless `RP_MEDIA_UPSCALE=sgsr` forces one.
- Compile and link the SGSR program. Failure means no upscaler, logged once to logcat (tag `rp-media`). Keep the binary (`glGetProgramBinary`) so a stream doesn't compile again.
- Cache the result, keyed by app version and OS version (drivers change with either). A budget failure (see Gate) is written into the same cached result. There is no separate failure store.

Only a passing probe with no recorded failure makes the Settings switch visible and lets a stream enter the GL path for upscaling.

**Switching paths.** The decoder renders into either the window or the reader, never both. The sink can still move it during a stream: it drops the session and asks for an IDR, as `set_frame_generation` and a framegen failure already do (`mod.rs:469`, `mod.rs:546`).

- **At stream start**, use the GL path if Smoother motion is on, or if the gate holds (below).
- **When the gate stops holding** (budget failure, or a rotation that drops the scale below 1.25×):
  - With Smoother motion off, reopen on the direct path (one IDR) with stream-sized buffers. A stream must never sit on the GL path paying its cost for nothing.
  - With Smoother motion on, stay in GL and draw bilinear into stream-sized buffers.

## Gate

Write the gate as one platform-neutral pure function in `rp-media`: `fn(probe, format, stream, output, gpu_p95) -> Decision`, unit-tested. Apple's MetalFX rule (`apple/present.rs:127`) is the same shape (SDR, enlarging, about 1 ms) and should call it too. Apple has no live budget check because it was measured once, at about 1 ms on an M5. `DisplayCaps` and an `rp-core` gate exist only in `feature-specs.md`. Moving the function there later is a file move.

Run SGSR only when all of these hold:

- The probe passed, and has no recorded failure for this output size.
- 8-bit SDR BT.709 at 1920×1080 or less, the same check as `fits` (`framegen.rs:111`).
- Output size / stream size ≥ 1.25 on the longer axis.
- The SGSR pass's GPU-time p95 is < 1.0 ms over a 360-frame window (about 6 s at 60 fps, so one hitch doesn't kill it). Use the existing `LatencyHistogram` (`latency.rs:17`, `percentile_us` at `:107`), as Apple's stats do.

How GPU time is measured:

- `GL_EXT_disjoint_timer_query`, `TIME_ELAPSED_EXT` around the SGSR draw only. Use enough queries to cover the draws in flight (a real and a generated frame).
- Read results one frame late, and drop a sample when `GPU_DISJOINT_EXT` is set **[docs]**.
- Tiled GPUs may give coarse timestamps, or one timestamp per FBO **[docs]**. The SGSR draw is its own render pass into the window, so it is timed separately.
- Time every frame until the first full window passes, then 1 frame in 8. Go back to every frame after an output-size change.

Keep it apart from framegen's budget, so a failing upscaler never turns off frame generation:

- `interpolate` times its own draw with `glFinish` and feeds `pacer.ran` (`framegen.rs:522`). The SGSR draw for a generated frame goes after that timed span.
- `REAL_EARLY` (3 ms, `framegen.rs:78`) must now cover blit plus SGSR. Re-measure it at 4K output, and raise it by the measured SGSR p95 if needed.
- Not in v1: one per-slot GPU-cost ledger in the pacer with named spans (generate, blit, upscale), which would compute `REAL_EARLY` instead of fixing it. It would also merge the two timing mechanisms.

A budget failure switches paths (above) and writes the failure into the cached probe result for this output size. The next stream starts on the direct path with no wasted IDR. The switch then reads "Off on this screen (too slow)".

## Measuring decoded→glass

**Default-on rule (it is also the stop condition in build step 2):**

- A side-by-side run on the same device and stream, direct path vs GL path with SGSR, shows a decoded→glass p95 rise of ≤ 2 ms.
- A person has judged the picture.
- Until both are recorded for at least one phone and one TV, the switch is **off by default** and labelled Beta.

The A/B has to use **one clock for both paths**. The EGL display-present time and MediaCodec's render callback are different events, so a 2 ms comparison across them is unsound.

- Take per-layer present times from `adb shell dumpsys SurfaceFlinger --latency <layer>` for the SurfaceView layer **[verify that columns and units hold on each test device]**.
- Join them with the sink's existing decode-done timestamps (`android/mod.rs:284`), taken on `monotonic_ns()` (`:361`).
- That script is the only new tool.
- Live glass stats on Android are a separate change. The GL path's frame-ID ring and `frame_times()` (`gl.rs:162`, `:868`) would feed the existing `glass_us_sum` (`lib.rs:315`).

## Interfaces

- `McSink` gains:
  - `set_upscale(bool)`, behaving like `set_frame_generation` (`mod.rs:469`).
  - `upscaler_available() -> bool`, read from the cached probe.
  - Both are exposed through rp-ffi.
- `set_output_size(w, h)` exists only if `ANativeWindow_getWidth` falls short (see Pipeline).
- `RP_MEDIA_UPSCALE` gains the values `sgsr` and `off` on Android. It is the same variable Apple reads with `metalfx` (`apple/present.rs:130`).
- Stats:
  - `upscale: off | sgsr | bilinear-fallback`
  - `upscale_gpu_p95_us`
  - Both appear in the overlay line and the diagnostics report.
- Settings (Kotlin):
  - A "Sharper picture" switch under Picture: "Sharpens the picture when the screen is larger than the stream. Uses a little more battery."
  - It is hidden when `upscaler_available()` is false.

## Licence

Add SGSR's BSD 3-clause notice to `apps/licenses` and the in-app licence list.

## Build order

1. **Prereq:** the `dumpsys SurfaceFlinger --latency` join script. Prove it on a device with one baseline run of the direct path.
2. **Prereq:** the GL path alone vs the direct path at 60 fps. For the GL run, force Smoother motion on with a 60 fps game so nothing is generated (`RP_MEDIA_FRAMEGEN=1`). If the GL path costs more than 2 ms p95, stop here.
3. Output size (`ANativeWindow_getWidth` first), the `Gl.size` split, and the probe.
4. Blit (or fused) + SGSR and the window geometry. Force it with `RP_MEDIA_UPSCALE=sgsr`, and log GPU time.
5. The shared gate function and its tests, the path switch, failure recording, and re-measuring `REAL_EARLY`.
6. FFI, stats and the Settings switch (off by default, Beta).
7. Device runs, each with a person judging the picture. Record the numbers here:
   - SHIELD TV at 4K (2×, the worst GPU-time case)
   - one QHD phone or tablet
   - one phone on Light quality

## Risks

- **SHIELD's GPU at 4K output:**
  - SGSR cost scales linearly with output pixels **[docs]**. 8.3 MP is about 3.5× Qualcomm's test output, which works out to roughly 1.0 to 1.7 ms on Adreno 6xx/7xx.
  - Tegra X1 is older and isn't an Adreno.
  - The TV may fail the budget. That is the gate working.
  - 4K output buffers also take about 33 MB each.
  - A 1440p output cap with the compositor doing the rest is the fallback to try if it fails.
- **Non-Adreno GPUs (Mali, Tegra):** the shader is plain GLSL but "tailored to Adreno" **[docs]**. Whether it renders correctly is **[verify]** on each device run.
- **Compositor overlay:** a screen-sized buffer may lose the overlay plane. HWC support varies by device **[docs]**. The A/B catches it.
- **Battery:** a full-screen GL pass every frame. Measure with `dumpsys batterystats` over 30 min on the phone **[verify]**.

## Ownership

| Work | Owner |
|---|---|
| Passes, probe, output size, GPU timing, gate, A/B script (`tools/`) | rp-media session |
| FFI calls and stats | rp-ffi session |
| Settings switch, copy, licence list | Android app owner |
| Device runs, picture judgment | A person with a slot in the device queue |

## Implementation status (2026-12-06)

Steps 3 to 6 are written. They build, and unit tests and gates pass. Nothing has run on a device yet. Steps 1 and 2 (the A/B) and 7 (device runs) wait for one.

- `tools/android-glass/glass.py` is the A/B script. Run `adb shell setprop debug.rp.framelog 1` before a stream starts, then `glass.py --seconds 30`. `debug.rp.upscale=sgsr|off` forces the pass. An app gets no environment variables, so these system properties stand in for `RP_MEDIA_*`.
- The gate is `crates/rp-media/src/upscale.rs`, unit-tested. `LatencyHistogram` was not used after all: its 1 ms buckets can't resolve a 1 ms budget.
- The pass is in `crates/rp-media/src/android/gl.rs` (`Upscaler`) and the vendored shader in `android/shaders/sgsr1.frag`. The shader has four small patches, listed in its header.

Simpler than the spec above, for now:

- **No separate probe.** The capability check (GLES 3.1, the timer query, compiling SGSR) runs when a stream opens the GL path. An upscale-only stream that fails it falls back to the direct path at once. The Settings switch is always shown, as "Sharper picture (beta)".
- **Failure memory is per app build and OS build** (`Build.FINGERPRINT`), not per output size. It is kept in app preferences. Only a device that can't run the pass, or ran it over budget, is remembered. A decoder that wouldn't open stops the pass for that stream only.
- **A window whose GPU times all read 0 counts as a failure.** A tiled GPU that defers the draw to the swap reports about 0 ns, which proves nothing about the cost **[verify on Adreno and Mali]**.
- **The output size is read once,** from `ANativeWindow_getWidth/Height` when the session opens. A size change mid-stream is not followed until the next session **[verify on rotation and split screen]**.
- **`REAL_EARLY` is unchanged** at 3 ms. Re-measure it at 4K with both features on.
- **Not done:** the fused one-pass variant, and moving Apple's MetalFX rule onto the shared gate.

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
