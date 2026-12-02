---
order: 3
title: "PS5 Remote Play lag: a checklist in order of impact"
h1: "PS5 Remote Play lag: a checklist in order of impact"
description: "Remote Play stuttering or lagging? Work through Sony's own fixes in order: wired link, 5 GHz Wi-Fi, background traffic, ports. Then read your stats."
published: 2026-11-30
modified: 2026-12-02
draft: false
# Open items before this can ship: DRAFT. Needs author, a first-hand before/after case, [VERIFY], a human read
---

Most Remote Play lag is the network, not the console. Cable the PS5 to the router, put the device on 5 GHz Wi-Fi, and stop other downloads. Sony's minimum is 5 Mbps up and down; it recommends 15 Mbps for a better experience. If that fails, read your live stats.

*Written by the Couchjet team. Steps 1 to 6 come from Sony's own troubleshooting page; step 7 uses Couchjet's stats screen.*

## The checklist

Sony's troubleshooting page says this for connection and quality problems ([Sony](https://www.playstation.com/en-us/support/games/ps4-remote-play-connection-troubleshooting/)). The page is written for PS4; PS5 behaviour is likely the same but Sony does not say so.

1. **Cable the console.** Reconnect the LAN cable and run Settings > Network > Test Internet Connection on the console.
2. **Cable the computer if you can.** Sony: "On your PC or Mac, try using a wired connection if possible."
3. **Use 5 GHz Wi-Fi.** Sony: "Use a 5GHz Wi-Fi to connect your device to the internet."
4. **Quiet the network.** Pause downloads and disconnect other Wi-Fi devices while you play.
5. **Check NAT and ports.** Sony says Remote Play uses UDP port 8572, and that NAT Type 3 may stop it working.
6. **Check the app.** Update it, check that antivirus isn't blocking it, sign out and back in.

## Step 7: read your stats

Guessing wastes time. Couchjet's game menu shows frame rate, delay, data rate and frame timing live, and a connection check runs before each session with a plain verdict such as "Excellent connection, connected by cable". It also notices a VPN slowing the stream and says so.

What the numbers tell you:

| You see | Likely cause |
|---|---|
| Data rate hits the picture-mode cap and delay climbs | Link too slow for the mode; drop to Balanced (1080p, 30 Mbps) or Smoothest |
| Frame rate steady, delay high | Wi-Fi congestion or distance |
| Frame rate dips in busy scenes | Console is the limit; check the game's own frame rate |
| Stutter at a steady rhythm on Mac or iPad, delay spikes | Wi-Fi radio shared with AirDrop or AirPlay. See "Mac and iPad" below |

Couchjet's modes: Sharpest is 1080p at 50 Mbps, Balanced is 1080p at 30 Mbps, and Smoothest is for slow Wi-Fi. It lowers quality on a weak network instead of freezing.

## Mac and iPad: stutter at a steady rhythm

If the picture hitches every second or so and the stats show delay spikes while the data rate stays normal, look at AirDrop and AirPlay. Apple devices run a second Wi-Fi link, called AWDL, for AirDrop, AirPlay, Sidecar and other Continuity features. While it is active, the Wi-Fi radio keeps leaving your router's channel for short moments to listen on AWDL's own channels, and stream packets arrive late or get lost.

What helps:

- **Use a cable.** A Mac on Ethernet doesn't share its Wi-Fi radio with the stream, so this problem goes away.
- **Move your router to channel 44 or 149 on 5 GHz**, or channel 6 on 2.4 GHz. These are the channels AWDL meets on, so the radio has less hopping to do. It's a partial fix. The stutter gets smaller but may not stop.

## One thing that looks like lag but isn't

Many games, GTA 6 among them, run at 30 fps on the console. That choppy look is the game's frame rate, not the stream. Our guide to GTA 6 at 60 fps is in progress.

## What we have not measured

We haven't posted a side-by-side delay comparison with Sony's app and won't claim one. Our own decode-to-screen time on Mac is 4.2 to 4.8 ms, measured with our timestamps on a PS5 over Wi-Fi at 1080p60. That is the player's share of the delay, not the whole path.

## Related

- [PS5 Remote Play on Mac setup](/guides/ps5-remote-play-on-mac)
- [Console busy: wait 15 seconds](/guides/ps5-remote-play-console-busy)

## Sources

- Sony, [How to troubleshoot Remote Play connection issues](https://www.playstation.com/en-us/support/games/ps4-remote-play-connection-troubleshooting/)
- Couchjet README, November 2026
- Stute, Kreitschmann and Hollick, [One Billion Apples' Secret Sauce: Recipe for the Apple Wireless Direct Link Ad hoc Protocol](https://arxiv.org/abs/1808.03156), MobiCom 2018
