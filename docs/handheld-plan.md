# Handhelds: plan

Status: plan, 2026-12-07. No code yet. Nobody here has a gaming handheld. Every row marked
**[verify]** needs a person with the device.

Tags: **[docs]** = read on 2026-12-07 in the cited official page. **[press]** = from reviews or
press, not the maker. **[verify]** = not confirmed. **[repo]** = read in this repo.

## Goal

Play on a gaming handheld with its built-in controls, no touch and no keyboard needed, from
opening the app to the end of a game. Judged like every other platform: the lag test
(`docs/feature-specs.md`), 0 drops over 30 s, rumble felt in the hands.

## Order

1. **Android handhelds.** The Android app already runs there. This is a gap pass, weeks not
   months.
2. **Windows handhelds.** Needs the Windows client (`docs/windows-client-plan.md`) first, up to
   its phase 4 (the app). The handheld work is a layer on top.
3. **SteamOS handhelds.** Needs a Linux client, which doesn't exist. The least-documented of the
   three.

The reason for this order: Android is the only one of the three where the stream already works.

---

## 1. Android handhelds

### Devices

Hardware rows are **[press]** (no vendor page read). Check each against the maker's page before
quoting it anywhere public.

| Device | SoC | Android | Screen |
|---|---|---|---|
| Retroid Pocket 5, Flip 2 | Snapdragon 865 | 13 | 5.5" 1080p AMOLED |
| Retroid Pocket 6 | Snapdragon 8 Gen 2 | 13 | 5.5" 1080p AMOLED, 120 Hz |
| AYN Odin 3 | Snapdragon 8 Elite | ? | 6" 1080p AMOLED, 120 Hz |
| AYN Thor | Snapdragon 8 Gen 2 (865 on Lite) | 13 | 6" 1080p 120 Hz + 3.92" second screen |
| Ayaneo Pocket S2 | Snapdragon G3 Gen 3 | 14? | 6.3" 1440p IPS |
| Razer Edge | Snapdragon G3x Gen 1 | 12 | 6.8" 2400×1080, 144 Hz |
| Logitech G Cloud | Snapdragon 720G | 11 | 7" 1080p, 60 Hz |

All with a known Android version are at or above the app's `minSdk = 30` **[repo]** (`apps/android/app/build.gradle.kts:16`).
HDR on any of these panels: not confirmed.

### What already works [repo]

- Built-in pads are found by source, not by name: `isController` in `Gamepad.kt` takes any
  non-virtual device with the gamepad or joystick source and two stick axes. Android's own guide
  says the same: check sources, don't gate on name or vendor id **[docs]**
  ([controller input](https://developer.android.com/develop/ui/views/touch-and-input/game-controllers/controller-input)).
- Triggers read both `AXIS_LTRIGGER` and `AXIS_BRAKE` (and `GAS`), the D-pad both hat axes and
  keys, which is what the guide asks for **[docs]**.
- The whole app can be driven with a controller, from the TV work: focus rings, a first-press
  landing (`Home.kt:106-145`), focus groups in Settings.
- The stream screen hides the touch controls while a controller is connected
  (`StreamActivity.kt:222`).

### Gaps

| # | Gap | Where | Fix |
|---|---|---|---|
| A1 | **Rumble may go nowhere.** Rumble goes only to the pad's own `vibratorManager`. With no vibrator ids it returns false and nothing plays. If a handheld wires its motors as the system vibrator rather than the input device's, games don't rumble. | `StreamActivity.kt:893` | When the pad is built in (`isExternal()` false **[docs]**) and has no vibrator ids, fall back to the system `VibratorManager`. Which one each device uses: **[verify]** with `adb shell dumpsys input` and `dumpsys vibrator_manager`. |
| A2 | **Which pad is "the controller".** Home shows the first controller found. With a DualSense paired to a handheld, the row may name the built-in controls, and both pads drive player 1. | `Home.kt:579` | Prefer an external pad in the row. In the stream, keep both as player 1 (holding the handheld while a friend plays is couch co-op, roadmap item 9). |
| A3 | **Battery row.** A built-in pad has no battery of its own. The row reads `batteryState.isPresent` and already drops NaN or negative levels, so it should show no level. | `Home.kt:584` | Show the device's own battery when the pad is built in. |
| A4 | **Confirm and back.** Android names `BUTTON_A` the south button whatever its label **[docs]**. The app already records Android turning Options into a d-pad centre press (`MainActivity.kt:74-75`), and Home handles `BUTTON_A` for the first press (`Home.kt:121`). Whether `BUTTON_A` clicks and `BUTTON_B` goes back everywhere on a non-TV device is not documented **[verify]**. | `MainActivity.kt`, `Home.kt` | Test on a handheld. If it doesn't, handle `Key.ButtonA`/`Key.ButtonB` in `onPreviewKeyEvent` at the root. |
| A5 | **Nintendo-style labels.** Some handhelds print A on the east button. Android still sends the south button as `BUTTON_A` **[docs]**, and Settings › Buttons already has a "Nintendo layout" switch for pads that report by label. The remap rows named buttons by Xbox letter ("Cross (A)"), wrong on those devices. | `ButtonMap.kt` | Done on branch `handheld-android`: rows name the position ("Cross (bottom)"). |
| A6 | **Game Mode.** The app isn't declared a game, so `GameManager.getGameMode()` returns UNSUPPORTED and the OEM's performance toggle may not apply **[docs]** ([GameManager](https://developer.android.com/reference/android/app/GameManager)). | `AndroidManifest.xml` | Declare `android:appCategory="game"`. On API 31 and up (`minSdk` is 30), read the mode on each resume, and in BATTERY mode turn the upscaler off and cap at 60 fps. Check what it changes in OEM game launchers and the Android TV home screen **[verify]**. |
| A7 | **Heat.** A 30-minute stream on a fanless handheld can throttle. `PowerManager.addThermalStatusListener` and `getThermalHeadroom` are documented **[docs]**. | none | On MODERATE or worse: turn GSR off first, then Smoother motion. Add both to the session summary's likely-cause list. |
| A8 | **Screens that aren't 16:9.** The stream is 16:9 with black bars (`StreamActivity.kt:386`). That is correct, since the PS5 sends 16:9. A 16:10 screen gets thin bars top and bottom. A 2400×1080 screen leaves a fifth of its width empty. | `StreamActivity.kt:386` | Keep the bars by default. An optional "Fill screen" crop can come later. |
| A9 | **Second screen (AYN Thor).** Android sees a second display. Nothing uses it. | none | Later, maybe: stream stats or the touchpad on the bottom screen. Not in v1. |
| A10 | **Decoder.** HEVC Main10 hardware decode and `FEATURE_LowLatency` (API 30 **[docs]**) per SoC are not confirmed. The app sets `low-latency` on the codec format (`rp-media/src/android/mod.rs:337`) but doesn't check whether the decoder supports it. | `rp-media/src/android/mod.rs` | Query `MediaCodecList` for the chosen decoder's `isFeatureSupported(FEATURE_LowLatency)` and Main10 profile, and put the answer in the diagnostics report so handheld reports show it. |
| A11 | **Gyro.** `InputDevice.getSensorManager()` exposes sensors attached to the pad **[docs]**. Whether any handheld exposes its gyro there is unknown **[verify]**. The PS5 sends motion for a DualSense. | none | Later. Only if a device shows a gyro there. |
| A12 | **Sign-in and pairing need text.** PSN sign-in and the pairing PIN need a keyboard. A pad-driven on-screen keyboard is OEM-dependent. | Sign-in, pairing | Phone sign-in (roadmap item 10). Until then, touch for sign-in. |

### Exit

On one Snapdragon 865 device and one 8 Gen 2 device: open the app, pick the console, play and
leave with the built-in controls only. Rumble felt. 0 drops over 30 s at 1080p60. Lag test
measured and recorded next to an Android phone's (feature-specs sets no per-platform number).
Sign-in may use touch until A12 lands.

---

## 2. Windows handhelds

Depends on `docs/windows-client-plan.md` up to phase 4, the app (the video backend has never run on Windows).
This section only adds what a handheld needs on top.

### Devices

| Device | APU | Screen | Source |
|---|---|---|---|
| ROG Xbox Ally X | Ryzen AI Z2 Extreme | 7" 1920×1080 IPS, 120 Hz, VRR | **[docs]** [ASUS](https://rog.asus.com/content/rog-xbox-ally/) |
| ROG Xbox Ally | Ryzen Z2 A | same | **[docs]** same |
| Legion Go 2 | Z2 Extreme or Z2 | 8.8" 1920×1200 OLED, 144 Hz, VRR | **[press]** |
| Legion Go S (Windows) | Z2 Go or Z1 Extreme | 8" 1920×1200 LCD, 120 Hz, VRR | **[press]** |
| MSI Claw 8 AI+ | Intel Core Ultra 7 258V (Lunar Lake) | 8" IPS | **[press]** |

The Z2 A and Z2 Go are reported to be older RDNA 2 parts **[press]**. HEVC Main10 decode on them
is **[verify]**. Probe at runtime as `windows-video-backend.md` already plans
(`CheckVideoDecoderFormat` on `HEVC_VLD_MAIN10`), and fall back to H.264.

### Xbox mode

Windows 11 24H2 and later have "Xbox mode", a full-screen shell for handhelds **[docs]**
([Microsoft](https://support.microsoft.com/en-US/servicing/os/windows/docs/2025/10/windows-gaming-full-screen-experience)):

- Win32 apps run in it. An app goes full screen if it can. Only one window shows at a time, and
  a multi-window app may show only its latest window. This matters: the plan gives the game its
  own window apart from the library. The game window must take over cleanly, and closing it must
  bring the library back **[verify]**.
- A long press of the Xbox button opens Task View, which takes the stick, LB/RB and A **[docs]**.
  So the PS button can't be the Xbox button. Map PS to a chord or a held View button, as the iPad
  does with Menu.
- With "Enter Xbox mode on startup", background processes are limited **[docs]**. Fine, since we
  only stream in the foreground.
- How a Win32 app gets into the Xbox app's library: not documented **[verify]**. MSIX and the
  Store are not required to run **[docs, by absence]**.

Microsoft's handheld guidance for GDK games (archived, still the only one) **[docs]**
([handheld guidance](https://learn.microsoft.com/en-us/gaming/gdk/docs/gdk-dev/pc-dev/handheld/handheld-guidance)):

- Everything must work with the controller alone.
- Detect a handheld with `RtlGetDeviceFamilyInfoEnum` → `DEVICEFAMILYDEVICEFORM_GAMING_HANDHELD`.
- Text at least 14 px tall at 1080p, 18 px recommended.
- Controller glyphs only.
- Gamepad keyboard: `CoreInputView::TryShow(CoreInputViewKind::Gamepad)`. Whether it works from
  a plain Win32 HWND is **[verify]**. If it doesn't, sign-in uses the phone flow (roadmap item
  10, "Pair from your phone"). That is the better route anyway.

### Additions to the Windows plan

| # | What | Why |
|---|---|---|
| W1 | Library UI built for a controller from day one. | Feeds the "library window, undecided" question: whatever toolkit, it needs focus navigation with a controller. Weigh this before phase 4 picks one (the Windows plan says phase 3, a slip). |
| W2 | PS button mapping that avoids the Xbox button. | Task View owns it **[docs]**. |
| W3 | Never set EcoQoS on rx, decode, audio or present threads. Use MMCSS on them, as `architecture.md` already says. | Eco picks efficient cores and frequencies **[docs]** ([QoS](https://learn.microsoft.com/en-us/windows/win32/procthread/quality-of-service)). |
| W4 | Stay High QoS with controller-only input. | On battery, after a spell with no user input, the foreground app can drop to Medium QoS **[docs]**. Whether controller input counts is unknown. Opt the process out of throttling explicitly (`PROCESS_POWER_THROTTLING_EXECUTION_SPEED` in the control mask, clear in the state mask). Whether that holds against the presence drop is **[verify]**. |
| W4b | Keep the screen and system awake while streaming. | Hold a `PowerSetRequest` (display and execution required) for the session **[verify]**. This doesn't change QoS. |
| W5 | Resume after sleep reconnects. | Modern Standby quiets the network on battery **[docs]** ([network](https://learn.microsoft.com/en-us/windows-hardware/design/device-experiences/modern-standby-network-connectivity)). The session will have timed out. Use the engine's `suspend`/`resume` lifecycle from `architecture.md`, which is designed but not built in `rp-core`/`rp-ffi`. |
| W6 | Tearing present stays the default. | The AMD handhelds above have VRR panels **[press]**, but tearing is not VRR, and `windows-video-backend.md` makes no VRR claim. Whether VRR engages on our HWND swap chain is **[verify]** with the lag test. |
| W7 | Built-in controllers through GameInput. | `windows-client-plan.md` picks GameInput, `architecture.md` §4 still says SDL3: update §4. How they appear (XInput-style or HID, vendor ids, rumble) is unknown **[verify]**. Legion Go's detachable controllers and FPS mode need a check on the device. |

### Exit

Windows plan phase 4 (the app), on a Z2 Extreme handheld, started and played from Xbox mode with
the built-in controls only, meeting phase 2's numbers: decoded-to-glass within budget, 0 drops
over 30 s, rumble felt.

---

## 3. SteamOS handhelds

Needs a Linux client. `architecture.md` §4 already picks VAAPI or Vulkan Video, Vulkan present,
SDL3 pads, PipeWire audio and Flatpak. None of it is written.

### Devices

| Device | APU | Screen | Source |
|---|---|---|---|
| Steam Deck LCD | Zen 2 / RDNA 2, 8 CU | 1280×800, 60 Hz | **[docs]** [Valve](https://www.steamdeck.com/en/tech/deck) |
| Steam Deck OLED | same, 6 nm | 1280×800 HDR OLED, up to 90 Hz, 1000 nits peak | **[docs]** [Valve](https://www.steamdeck.com/en/oled) |
| Legion Go S (SteamOS) | Z2 Go **[press]** | 8" 1920×1200, 120 Hz | **[press]** |

The current stable SteamOS is 3.9 **[docs]** ([news](https://www.steamdeck.com/news)).

The Deck is 16:10 at 1280×800. A 1080p stream is scaled down. Ask the console for 720p on the
Deck. That's less to decode, and the picture looks the same on this screen.

### What is known

- **Game Mode runs apps inside gamescope**, which takes frames over Wayland through Xwayland
  **[docs]** ([gamescope README](https://github.com/ValveSoftware/gamescope/blob/master/README.md)).
  Its own frame limiter is off by default. How it treats our present mode, and whether a
  non-Steam app gets HDR, are **[verify]**.
- **Input:** Steam Input gives the built-in controls to non-Steam apps as an emulated pad
  through a driver on Linux **[docs]**
  ([Steam Input](https://partner.steamgames.com/doc/features/steam_controller/steam_input_gamepad_emulation_bestpractices)).
  SDL3 sees that pad. Gyro and trackpads reach a non-Steam app only as mouse emulation, unless
  it uses the Steam Input API. Don't open the Deck's controller directly over hidraw. It would
  fight Steam Input **[verify]**.
- **Decode:** VAAPI through Mesa. Whether the Flatpak runtime's Mesa has HEVC VAAPI, and whether
  RADV's Vulkan Video H.265 is on by default for the Deck's GPU (VCN 3), are **[verify]**. The
  Mesa merge request that turned it on by default covers VCN 4 only **[docs]**
  ([MR 30837](https://gitlab.freedesktop.org/mesa/mesa/-/merge_requests/30837)). Start with
  VAAPI. Check `vainfo` inside the Flatpak on a Deck before writing the backend.
- **Text entry:** no known API to summon Steam's on-screen keyboard from a non-Steam app
  **[verify]**. Use the phone sign-in, as on Windows.
- **Sleep:** unknown. Assume the session dies and reconnect on resume, as on Windows.

### Order

0. On a Deck in Desktop mode, run `vainfo` and `vulkaninfo` inside `org.freedesktop.Platform`.
   That decides VAAPI or Vulkan Video.
1. `rp play` on Linux: decode, present, SDL3 input, PipeWire audio. Desktop mode first, then
   Game Mode.
2. App shell (toolkit to be chosen along with the Windows one, W1).
3. Flatpak on Flathub. Then the Game Mode step: add as a non-Steam game, with a controller
   layout.

### Exit

After order step 3: the app installed from Flathub, started from Game Mode on a Steam Deck and
played with the built-in controls only. A 720p60 stream on the OLED's 90 Hz panel, 0 drops over
30 s, rumble felt.

---

## Shared across all three

- **Phone sign-in** (roadmap item 10) removes the need for text entry on every handheld. Build
  it before the Windows and Linux shells.
- **Controller-only UI rules:** the guide's 14/18 px text floor at 1080p, glyphs not letters,
  every action reachable by D-pad and confirm/back. Android already meets most of it.
- **Session summary:** add "device got hot" (Android thermal, Windows and Linux later) to the
  likely causes.

## Open questions

- Where each Android handheld routes its rumble (A1). Needs a device.
- Whether a Win32 app can be added to the Xbox app's library.
- Whether gamescope honours an immediate or mailbox present for a non-Steam app, and whether
  it passes HDR through.
- Whether the Flathub Mesa has HEVC VAAPI.
