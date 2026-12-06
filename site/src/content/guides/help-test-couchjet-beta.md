---
order: 20
title: "Couchjet beta: how to test it and help build it"
h1: "Couchjet is in beta. Here is how to help"
description: "Couchjet, the free open-source PS5 Remote Play client, is in beta. What we have tested, what we have not, and how to report bugs, test on your hardware or send code."
published: 2026-12-01
modified: 2026-12-01
draft: false
---

Couchjet is a beta. It works on the one PS5 we own, and a lot of what the app does has never run on anyone else's setup. If you have a different console, router, controller or screen, you can find problems we cannot.

*Written by the Couchjet team. We make Couchjet, a free, open-source Remote Play client under the GNU AGPL v3.*

## What we have tested, and what we have not

We tested on one PS5 Pro, over home Wi-Fi, on a Mac. The Mac app streams, wakes the console, pairs with a PIN and runs Smoother motion on that setup. Everything below that line is untested or only checked by automated tests:

| Area | State |
|---|---|
| PS4 | Built, never run against a PS4 |
| iPad | Runs in the simulator, not yet checked on an iPad |
| Android phone | One live stream worked; most of the app is unchecked on a phone |
| Android TV | Built, no test on a TV |
| Windows | Plans only. Nobody on the team has a Windows PC on the console's network |
| Rumble, adaptive triggers, [microphone](/guides/ps5-remote-play-mic-airpods) | Need a person holding a controller, not yet confirmed |
| Playing over the internet (not home Wi-Fi) | Written, never run live |
| Keyboard and mouse in a real game | Not yet confirmed |
| Picture in Picture on iPad | Not yet run on a device |

If your setup is on that list, a report from you is worth more than any change we could make alone.

## Three ways to help

**1. Play it and tell us what happened.** This is the fastest help. Install it, play a game for twenty minutes, and write down what broke or felt wrong. A stutter, a controller that does nothing, a picture that looks off: all useful.

**2. Test the gaps in the table.** A PS4, an iPad, an Android TV, a different router, a DualSense on Bluetooth, an Xbox pad. Say what you have and we will point you to the right checks.

**3. Send code.** The project is a Rust workspace of small crates for the protocol, networking, media, audio and the apps on top. Clone the repository and run `cargo test --workspace` to see it pass on your machine first. The biggest open piece is a Windows client, and it needs someone with a Windows PC and a PS5 on the same network.

## What to put in a bug report

Open an issue on [GitHub](https://github.com/thevrus/couchjet/issues) with:

- The app and its version, and your device (for example "Mac, macOS 26" or "Pixel, Android 15").
- Your console: PS5, PS5 Pro or PS4.
- Your network: Wi-Fi band or wired, and the router if you know it.
- What you did, what you expected, and what happened. A frame rate or delay figure from the stats panel helps.
- Your controller, if it is part of the problem.

Do not paste pairing keys or anything from the app's data folder (`~/.config/rp` on a Mac). It holds the pairing key for your console, and anyone who has it can connect to your PS5.

## Before you start

Couchjet is not notarized by Apple yet, so macOS blocks the first launch; the [Mac setup guide](/guides/ps5-remote-play-on-mac) shows the one-time step. Your PS5 accepts one Remote Play client at a time and stays busy for about 15 seconds after a session ends, so wait before reconnecting ([why](/guides/ps5-remote-play-console-busy)).

## What we do with your report

We read the issues. When we can reproduce a bug we fix it; when we cannot, we say so and ask for the next detail. Couchjet is not affiliated with Sony Interactive Entertainment.
