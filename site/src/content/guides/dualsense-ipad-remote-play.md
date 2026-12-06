---
order: 6
title: "Use a DualSense on iPad for PS5 Remote Play"
h1: "Use a DualSense on iPad for PS5 Remote Play"
description: "Pair a DualSense or Xbox controller with your iPad for PS5 Remote Play, and learn what rumble, triggers and touchpad do and don't work."
published: 2026-11-30
modified: 2026-11-30
draft: false
# Open items before this can ship: DRAFT. iPad support is preview; controller features unverified in hand. Needs a person with an iPad and pad, [VERIFY], a human read
---

You can play PS5 Remote Play on an iPad with a DualSense paired over Bluetooth, or with on-screen touch controls. Sony says a DualSense, DualSense Edge or DUALSHOCK 4 can connect to supported mobile devices. Which extras work depends on the app: rumble and adaptive triggers need the app to pass them through.

*Written by the Couchjet team. Couchjet for iPad is in preview and is built from source today. The controller claims below have not yet been checked by hand on an iPad.*

## Pair the controller

1. Put the DualSense in pairing mode: hold Create and the PS button until the light bar flashes.
2. On the iPad open Settings > Bluetooth and tap the controller.
3. Open the Remote Play app. It should read the pad without further setup.

Sony states controller support for mobile but gives no pairing steps on its page ([Sony](https://www.playstation.com/en-gb/support/games/playstation-remote-play-on-mobile-devices/)); the steps above are standard iPadOS pairing.

## What works in Couchjet

| Controller | What Couchjet passes through |
|---|---|
| DualSense | Buttons, sticks, rumble, adaptive triggers, full touchpad, motion sensors |
| DualShock 4 | Buttons, sticks, rumble, touchpad, motion sensors, but no adaptive triggers (not yet tested by hand) |
| Xbox and other pads | Buttons and sticks; Share or a paddle acts as the touchpad |
| None | On-screen touch controls with PlayStation or Xbox symbols |

Adaptive triggers that push back exist only on a PS5 controller. Couchjet says so in Settings > Controller when an Xbox pad is connected, instead of hiding the switch.

If your controller has no PS, Create or Options button, Couchjet shows them on screen. You can also remap any button per controller type.

## The Xbox Guide button quirk

iPadOS keeps the Xbox Guide button for itself. Couchjet's workaround is to hold Menu for one second, which acts as the PS button and shows the on-screen bar. We have not yet confirmed this on a real iPad.

## Leaving the app

On iPad, leaving Couchjet ends the game so the console is free for someone else. A PS5 serves one client at a time and stays busy for 10 to 14 seconds after a disconnect in our tests; see [the busy error](/guides/ps5-remote-play-console-busy).

## What we have not tested

Rumble, adaptive triggers and the touchpad need a person holding the pad; we haven't done that on iPad yet.

## Related

- [Wake a PS5 from rest mode](/guides/ps5-remote-play-wake-from-rest-mode)
- [Remote Play lag checklist](/guides/ps5-remote-play-lag-checklist)
- [Voice chat and AirPods over Remote Play](/guides/ps5-remote-play-mic-airpods)

## Sources

- Sony, [How to use PS Remote Play on mobile devices](https://www.playstation.com/en-gb/support/games/playstation-remote-play-on-mobile-devices/)
- Couchjet README, November 2026
