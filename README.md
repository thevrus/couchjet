<h1 align="center">Couchjet</h1>

<p align="center">
  <b>Your PlayStation on your Mac, iPad, Android phone or TV.</b><br>
  Fast, written in Rust. A sharper picture. Far more settings. Play 30 fps games like GTA 6 at a smooth 60. Free and open source.
</p>

<p align="center">
  <a href="https://couchjet.app/">Website</a> ·
  <a href="https://couchjet.app/guides">Guides</a> ·
  <a href="../../releases">Download</a>
</p>

<p align="center">
  <img src="docs/images/mac-console.png" alt="Couchjet on Mac: a console ready to play, with a Play button, the connection quality and controller status" width="800">
</p>

Someone else wants the TV? Your PS5 is in another room? Open Couchjet, pick your console, and
keep playing. Your games, your saves and your controller, on the screen in front of you.

Couchjet streams your own PS5 or PS4 over your home Wi-Fi.

> **Early release.** The Mac app is the most tested; iPad, Android and Android TV are in preview.
> Couchjet is tested against one PS5; PS4 support is built but untested. Features marked
> *new* have passed automated checks but not yet hands-on play. Couchjet is not affiliated
> with or endorsed by Sony Interactive Entertainment.

## Why Couchjet

**GTA 6 at 60 fps.** Big games like Grand Theft Auto VI run at 30 frames a second on the
console. Turn on Smoother motion and your Mac or iPad draws a new frame between every two the
console sends, so camera pans and fast action look smoother. It holds back at scene cuts and on
menus, and steps aside when a game already runs at 60. It needs Apple's built-in frame
interpolation (macOS or iPadOS 26; the switch shows only where it's supported), a 60 Hz or faster
screen, and HDR off. It's *new* on Android.

**Fast, because it's written in Rust.** No web layers, no garbage-collector pauses, no extra
copies of the picture. On Mac a frame reaches the screen in under 5 ms, and our 60 fps test
run dropped no frames.

**A sharper picture.** 1080p at up to 50 Mbps, efficient H.265 on PS5, and HDR on HDR screens.
Switches for banding, soft color edges and upscaling clean it up further.

**Settings for everything.** Picture modes, HDR and quality changeable mid-game, remap any
button per controller, mouse speed, a stick drift check and live stats.

**Play with whatever you have.** DualSense with rumble and adaptive triggers, Xbox and other
controllers, keyboard and mouse on Mac, or touch controls on iPad and Android. Remap any button.

**Keep playing while you do something else.** Picture in Picture shrinks the game to a floating
window on your Mac, and your controller keeps working.

**One press to play.** Couchjet finds your console, wakes it from rest mode and drops you into
the game. Or start from a widget or Siri.

**Free, open, everywhere.** Mac, iPad, Android phones and TVs. No subscription, no ads, no
account with us, and anyone can read the code.

<p align="center">
  <img src="docs/images/mac-game.png" alt="A game streaming in Couchjet on Mac, with the quick menu open: live frame rate, delay and data, time spent on each frame, picture quality choices, and Resume, Sound, Keyboard, Picture and Stop buttons" width="800">
</p>

<details>
<summary><b>All features</b></summary>

### Getting connected
- Finds PS5 and PS4 consoles on your network automatically, or add one by IP address
- Wakes your console from rest mode
- Sign in to PlayStation Network once and pair with the PIN on your TV, all inside the app
- Shows each console's state at a glance: playing (and what), asleep, needs setup, or away
- Remembers your consoles, and lists the ones on your PlayStation account
- Asks for the console's login passcode if you set one
- Connection check before every game, with a plain verdict ("Excellent connection, connected by
  cable") and a fix when something's off
- Notices a VPN slowing the stream and tells you
- Play over the internet through PlayStation Network (Mac, iPad, iPhone and Android, in beta)

### Picture
- 1080p at 60 fps, efficient video (H.265) on PS5, and HDR on HDR screens
- Picture modes: Automatic, Sharpest (1080p, 50 Mbps), Balanced (1080p, 30 Mbps) and Smoothest on
  slow Wi-Fi
- Change picture quality or HDR in the middle of a game, without leaving it (the picture
  restarts for a moment)
- **Smoother motion (frame generation):** turns 30 fps games into smooth 60 fps by generating the
  frames in between, leaving real 60 fps games untouched (Mac and iPad; *new* on Android). It
  works on 1080p SDR, so turn HDR off, and it adds a little delay, so leave it off for fast
  competitive games
- Sharper Picture, Smoother Skies and Shadows (no color banding), Crisper Color Edges and
  cleaner upscaling, each a switch in Settings
- Drops quality on a weak network instead of freezing, and reconnects a dropped link on its own
- **Picture in Picture on Mac:** keep the game in a floating corner window over every app and
  Space, and keep playing with the controller while you do something else

### Controls
- **DualSense:** buttons, sticks and rumble everywhere. On Mac and iPad, also adaptive triggers,
  the full touchpad, motion sensors and haptics on the pad's own actuators over USB
- **DualShock 4 on Mac and iPad:** buttons, sticks, rumble, the touchpad and motion sensors. No
  adaptive triggers. Not yet tested by hand
- **Xbox and other controllers.** On Mac and iPad, Share or a paddle acts as the touchpad
- Stick drift check that sets a dead zone for your exact controller
- **Remap buttons** per controller type (DualSense, DualShock 4, Xbox, other) on Mac and iPad, one map on Android *new*
- **Keyboard and mouse on Mac:** WASD, mouse to aim, mouse buttons for R2/L2/R3, adjustable
  mouse speed, all remappable; Option+Command gives the pointer back *new*
- **On-screen touch controls** on iPad and Android, with PlayStation or Xbox symbols
- **Run the whole app from your controller:** library, settings and menus, with a focus ring and
  button hints in your pad's own symbols
- PS, Create and Options buttons on screen when your controller lacks them
- Controller battery level in the game menu
- Android TV remote support

### Sound
- Game audio kept in sync with the picture, even in long sessions
- Recovers from network hiccups without lasting delay
- Your microphone for party and game chat, with a mute switch (Mac and iPad)
- Game volume and mute
- Audio on Android through the system's low-delay path

### While you play
- A see-through game menu with live stats: frame rate, delay, data rate and frame timing
- Hold PS to show or hide the game bar
- Sounds when you connect and disconnect
- Heads-up when your Wi-Fi gets weak
- On Mac, the Dock and Command-Tab take you straight back to a full-screen game
- On iPad, leaving the app ends the game so your console is free for someone else
- Stream stats on Android, from the touch tray, the TV remote or a button hold *new*

### Convenience
- **Play widget** for Mac and iPad: one tap starts your last console *new*
- **Siri and Shortcuts:** "Play Living Room with Couchjet", or just wake a console
- Automatic updates on Mac and Android from the first public release (Android checks every
  download against its signature)
- Plain-language settings with a short note under each one
- Clear help on first launch, including what to do if local network access is off
- A dark look that moves gently as you tilt your iPad or phone

</details>

## Platforms

| Device | Status |
|---|---|
| Mac (macOS 26+) | Ready to try |
| iPad | Preview, build from source |
| Android phones | Preview, build from source |
| Android TV and Google TV | Preview, build from source |
| Windows, Linux | Planned |

## Get started on Mac

1. On your PS5, turn on **Settings › System › Remote Play › Enable Remote Play**.
2. Download `Couchjet.zip` from [couchjet.app](https://couchjet.app/) or [Releases](../../releases) and move Couchjet to Applications.
3. Open it. Couchjet isn't notarized by Apple yet, so macOS stops it the first time. Go to
   **System Settings › Privacy & Security**, scroll down and choose **Open Anyway**.
4. Sign in to PlayStation Network and pick your console. That's it.

## Questions

More answers and troubleshooting are in the [guides on couchjet.app](https://couchjet.app/guides).

**Do I need PlayStation Plus?** No.

**Can I play away from home?** Couchjet is built for your home network. Playing over the
internet through PlayStation Network is in beta. It has streamed 1080p at 60 fps from a Mac on
another network, but not yet over a phone's mobile data, where some carriers block it.

**Is my PlayStation password safe?** You sign in on Sony's own sign-in page. Couchjet never sees
your password; it keeps only the pairing key your console gives it, on your device.

**Does it track me?** No ads, no profile, no lasting ID. The app sends an anonymous install count
once, then one count a day you open it (platform and version only, sent to PostHog with a fresh
random ID each time). If you turned the count off in an earlier version, it stays off.

**How much delay is there?** We haven't measured it with a camera yet, so we won't say.
Results and method will be posted here once we have them.

## Help build Couchjet

Couchjet is made by one person with one PS5. You can help, even without writing code:

- **Try it and report back.** Especially on a PS4, an Android phone or TV, or an iPad. Open an
  issue with what worked and what didn't.
- **Run the lag test.** Have a phone or camera that films at 240 fps? Help us measure Couchjet's
  delay from button press to picture, in public.
- **Build Windows or Linux.** The engine is cross-platform Rust and the Windows video code is
  already written, but nobody here has a Windows PC on a PS5's network.
- **Pick something from the [roadmap](docs/roadmap.md).** Couch co-op, an Apple TV app and more
  are waiting for someone to take them on.

Open an issue before starting on something large, so we can plan it together.

## For developers

### What we've measured

PS5 over Wi-Fi, 1080p60:

| Measurement | Result |
|---|---|
| Decode to screen (our own timestamps) | 4.2–4.8 ms |
| Frames dropped in a 60 fps live run | 0 |
| Packets lost | 0 |
| Copies of decoded video in memory | 0 |

### How it's built

A Rust engine handles the protocol, networking, decoding and audio. The Mac and iPad apps are
native SwiftUI on top, and the Android app is Jetpack Compose. On Apple devices, video goes from
VideoToolbox straight into a Metal surface with no copy of the picture in between; on Android,
MediaCodec decodes straight into the app's surface. See [docs/architecture.md](docs/architecture.md)
and [docs/protocol](docs/protocol).

| Crate | Does |
|---|---|
| `rp-proto` | Discovery, registration, session and Takion protocol (no I/O) |
| `rp-net` | Sockets and packet priority |
| `rp-core` | Session engine, threads, adaptive bitrate, reconnect |
| `rp-media` | Video decode and presentation (VideoToolbox + Metal, MediaCodec), frame generation |
| `rp-audio`, `rp-mic` | Game audio out, microphone in |
| `rp-ffi` | Swift and Kotlin bindings (UniFFI) |
| `rp-psn` | PlayStation Network sign-in and internet play |

### Build from source

```sh
rustup toolchain install stable
brew install xcodegen
cargo test --workspace
cd apps/apple && xcodegen generate && cd ../..
xcodebuild -project apps/apple/Couchjet.xcodeproj -scheme Couchjet build
```

There's also a command-line client: `cargo run -p rp-cli -- play <ip> <regist-file>`
(`rp rest` puts a console into rest mode).

## License

Couchjet is licensed under the [GNU AGPL-3.0](LICENSE).

"PlayStation", "PS5", "PS4" and "DualSense" are trademarks of Sony Interactive Entertainment
Inc. Use Couchjet only with consoles you own and in line with Sony's terms.
