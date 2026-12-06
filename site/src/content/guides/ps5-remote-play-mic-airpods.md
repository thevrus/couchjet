---
order: 15
title: "PS5 Remote Play mic: why AirPods go mono, and the fix"
h1: "PS5 Remote Play mic: why AirPods go mono, and the fix"
description: "Use a mic for PS5 party chat over Remote Play, and stop AirPods or any Bluetooth headset dropping game sound to mono when the mic opens."
published: 2026-12-05
modified: 2026-12-05
draft: false
---

Remote Play can send your voice to PS5 party and game chat through the microphone of the device you play on. If that microphone belongs to AirPods or another Bluetooth headset, the headset leaves stereo for its call mode and game sound turns thin and mono. The fix is to talk into a different microphone and keep the headset for listening.

*Written by the Couchjet team. We make Couchjet, a free Remote Play client, and the Couchjet behavior below is read from its source code. Nobody has checked voice chat or the AirPods behavior by hand, so treat those parts as untested.*

## What Sony says you need

Sony's requirement is one line: "To use voice chat, you need a microphone, such as the built-in microphone on your Windows PC or Mac" ([Sony](https://www.playstation.com/en-us/support/games/playstation-remote-play-on-pc-and-mac/)). The mobile page says the same about a phone or tablet, and lists a Mic Active / Mic Muted control in the app ([Sony](https://www.playstation.com/en-us/support/games/playstation-remote-play-on-mobile-devices/)). Neither page mentions Bluetooth headsets.

## Why game sound goes mono when the mic opens

Classic Bluetooth audio has two modes, and a headset uses one at a time. Apple describes them without naming them: one "for listening to higher-quality audio", one "for both speaking through the microphone and listening to audio". In the second, "audio quality is reduced until the microphone is no longer in use" ([Apple](https://support.apple.com/102217)).

The names are A2DP and the Hands-Free Profile (HFP). A2DP is stereo and output only. HFP carries the microphone, and Microsoft's Bluetooth documentation describes it as "concurrent monaural capture (microphone) and monaural playback" at 8 or 16 kHz ([Microsoft](https://learn.microsoft.com/en-us/windows-hardware/drivers/bluetooth/bluetooth-classic-audio)). So the drop is the Bluetooth standard at work. Your AirPods are fine, and so is the game.

It happens the moment an app opens the headset's microphone. You don't have to speak. Microsoft's page lists "An application opens the input (microphone) endpoint" as the trigger on Windows 11, and Apple says quality stays reduced "until the microphone is no longer in use".

## Can the AirPods microphone carry PS5 party chat?

Sony's pages only name the built-in microphone of the device you play on. We don't know whether Sony's app can record from AirPods. Couchjet is built to avoid the AirPods microphone on iPad and on any Mac with a built-in mic, so friends hear the device's own microphone and game sound stays stereo. That is by design and untested.

## The fix: a different mic, the same headphones

Keep the headset as the sound output and record from a microphone that isn't on Bluetooth.

On a Mac:

1. Open System Settings > Sound.
2. Click Input and pick the Mac's own microphone or a USB one ([Apple](https://support.apple.com/guide/mac-help/change-the-sound-input-settings-mchlp2567/mac)).
3. Close System Settings. Apple says to make sure it isn't open and showing your Sound settings.
4. If sound stays thin, click Control Center > Sound, pick the Mac's speakers, then pick the headset again ([Apple](https://support.apple.com/102217)).

This should help in any app that records from the system input. We haven't tried it, and we haven't checked whether Sony's app does.

## What Couchjet does

| Device | Microphone Couchjet records from | Headset sound (by design, untested) |
|---|---|---|
| Mac with a built-in mic | The built-in mic whenever the system input is Bluetooth | Stays stereo |
| Mac with no built-in mic | The system input, even if it is Bluetooth | Drops to mono while the mic is on |
| iPad | The iPad's own mic | Stays stereo |
| Android | None. Voice chat isn't built yet | Not affected |

On a Mac, Couchjet checks the system input when voice chat starts and again each time the input changes. If the input is a Bluetooth device, it records from the Mac's built-in microphone, so putting AirPods in mid-game should need no change. Nobody has tried that switch-over yet. A Mac with no built-in microphone has nothing to fall back to. Plug in a USB microphone and choose it as the input.

On iPad, Couchjet asks iPadOS for Bluetooth stereo output only. Apple's developer documentation says a Bluetooth headset's microphone becomes an input only when an app turns on the hands-free option ([Apple](https://developer.apple.com/documentation/avfaudio/avaudiosession/categoryoptions-swift.struct/allowbluetoothhfp)), and Couchjet leaves it off. Your friends hear the iPad's microphone, so keep the iPad within speaking distance.

Voice chat is off until you turn it on: Settings > Sound > Talk in voice chat. The system then asks for microphone access, and if you decline, the switch turns itself back off. Once it is on, the game menu shows a Mic On / Mic Off button, and Mic Off releases the microphone.

## What we have not tested

- Voice chat with a person on the other end. The microphone is on our [list of unconfirmed features](/guides/help-test-couchjet-beta).
- AirPods on a Mac or an iPad with the microphone on. The stereo behavior above is what the code asks the system for. Nobody has listened to it yet.
- Sony's app with a Bluetooth headset. We don't know which microphone it records from.
- Bluetooth LE Audio headsets, which may behave differently.

If you try any of these, [tell us what you heard](https://github.com/thevrus/couchjet/issues).

## Related

- [PS5 Remote Play on Mac](/guides/ps5-remote-play-on-mac)
- [Use a DualSense on iPad](/guides/dualsense-ipad-remote-play)
- [PS5 Remote Play on iPhone and Android phone](/guides/ps5-remote-play-iphone-android)
- [Help test the Couchjet beta](/guides/help-test-couchjet-beta)

## Sources

- Sony, [How to use PlayStation Remote Play on PC and Mac](https://www.playstation.com/en-us/support/games/playstation-remote-play-on-pc-and-mac/)
- Sony, [How to use PS Remote Play on mobile devices](https://www.playstation.com/en-us/support/games/playstation-remote-play-on-mobile-devices/)
- Apple, [If sound quality is reduced when using Bluetooth headphones with your Mac](https://support.apple.com/102217), published April 23, 2025
- Apple, [Change the sound input settings on Mac](https://support.apple.com/guide/mac-help/change-the-sound-input-settings-mchlp2567/mac)
- Apple Developer, [allowBluetoothHFP](https://developer.apple.com/documentation/avfaudio/avaudiosession/categoryoptions-swift.struct/allowbluetoothhfp) and [allowBluetoothA2DP](https://developer.apple.com/documentation/avfaudio/avaudiosession/categoryoptions-swift.struct/allowbluetootha2dp)
- Microsoft, [Bluetooth Classic Audio](https://learn.microsoft.com/en-us/windows-hardware/drivers/bluetooth/bluetooth-classic-audio), updated July 2025
- Couchjet source code and README, December 2026
