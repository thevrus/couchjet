---
order: 2
title: "PS5 Remote Play on Mac: setup in 4 steps, and fixes"
h1: "PS5 Remote Play on Mac: setup in 4 steps, and fixes"
description: "Set up PS5 Remote Play on a Mac: turn it on at the console, install a client, pair with a PIN. Plus what Sony requires and what to check if it fails."
published: 2026-11-30
modified: 2026-11-30
draft: false
# Open items before this can ship: DRAFT. Needs author, [VERIFY] items, a human read
---

To play your PS5 on a Mac you need three things: Remote Play switched on at the console, a Remote Play app on the Mac, and a home network that sustains at least 5 Mbps up and down. Sony recommends 15 Mbps for a better experience. Pairing takes a PIN shown on the console.

*Written by the Couchjet team. We make Couchjet, a free Remote Play client for Mac, so the steps below use it. The Sony requirements apply to any client.*

## What Sony requires

Sony's support page for Mac and PC lists a macOS range, a minimum connection of 5 Mbps in both directions, and a recommended 15 Mbps ([Sony](https://www.playstation.com/en-us/support/games/playstation-remote-play-on-pc-and-mac/)). It also lists DualSense, DualSense Edge and DUALSHOCK 4 controllers over USB. Sony has changed the macOS range between versions of that page, so check it for your macOS version rather than trusting a copy.

## Setup

1. **On the PS5:** Settings > System > Remote Play > Enable Remote Play.
2. **On the Mac:** [download Couchjet](/install/mac) and drag it into Applications. Apple hasn't approved it yet, so macOS blocks the first launch. Open System Settings > Privacy & Security, scroll down and choose Open Anyway.
3. **Sign in** to PlayStation Network on Sony's own sign-in page. Couchjet never sees your password; it keeps only the pairing key the console hands over.
4. **Pick your console.** If it is the first time, the PS5 shows a PIN on screen; type it in. After that, one click starts a session.

Couchjet needs macOS 26 or later. Controllers: a DualSense works with rumble and adaptive triggers; Xbox and other pads work too, and keyboard and mouse is an opt-in toggle.

## If it doesn't work

| Symptom | Check |
|---|---|
| Console not listed | Mac and PS5 on the same network and subnet; macOS Local Network permission granted to the app |
| Error right after a previous session | The PS5 is still busy. Wait 15 seconds ([why](/guides/ps5-remote-play-console-busy)) |
| Console asleep and won't wake | Rest-mode settings; see [waking a PS5](/guides/ps5-remote-play-wake-from-rest-mode) |
| Stutter or blocky picture | Wired console, 5 GHz Wi-Fi on the Mac; see [Remote Play lag checklist](/guides/ps5-remote-play-lag-checklist) |

## What we have not tested

Couchjet is tested against one PS5. PS4 support is built but untested. We have not yet measured it side by side against Sony's app, so we make no claim that it is faster.

## Related

- [Remote Play apps for Mac compared](/guides/ps5-remote-play-apps-compared)
- [Voice chat and AirPods over Remote Play](/guides/ps5-remote-play-mic-airpods)

## Sources

- Sony, [How to use PlayStation Remote Play on PC and Mac](https://www.playstation.com/en-us/support/games/playstation-remote-play-on-pc-and-mac/)
- Couchjet README, November 2026
