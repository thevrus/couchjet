---
order: 1
title: "How to play GTA 6 at 60 fps on Mac with Remote Play"
h1: "How to play GTA 6 at 60 fps on Mac with Remote Play"
description: "GTA 6 runs at 30 fps on PS5. Turn on Smoother motion in Couchjet and your Mac draws the frames in between. Steps, the delay it adds, and when to skip it."
published: 2026-11-30
modified: 2026-12-02
draft: false
---

GTA 6 runs at 30 fps on PS5, and Remote Play passes that through, so the stream is 30 fps too. To see 60 on a Mac, turn on Smoother motion in Couchjet: your Mac draws a new frame between each pair the console sends. It adds a little delay, so decide per game whether the trade is worth it.

*Written by the Couchjet team. Smoother motion is a Couchjet feature, so these steps are for our app. We have not yet played GTA 6 itself with it.*

## Steps

1. Set up Remote Play on your Mac with Couchjet. If you haven't, follow [PS5 Remote Play on Mac](/guides/ps5-remote-play-on-mac).
2. Open Settings and set **Frame rate** to **60 frames a second**. This applies the next time you play.
3. Turn off **Brighter colors (HDR)**, then turn on **Smoother motion**. It works only on a 1080p picture without HDR. If the switch is missing, your Mac or display can't do it.
4. Start GTA 6 from the console picker and play. Camera pans and driving should look twice as fluid.
5. If a fight feels late, open Settings and switch Smoother motion off.

The same switch exists in Couchjet on iPad, where it works the same way as on the Mac, and on Android, where it is new and has not yet been tried on a real device. These steps are for the Mac.

## Why GTA 6 looks choppy over Remote Play

Rockstar has said GTA 6 targets 30 fps on PS5 and Xbox Series X|S, and has not announced a 60 fps mode ([TweakTown](https://www.tweaktown.com/news/113337/rockstar-says-gta-6-will-run-at-30-fps-and-its-tech-team-is-still-unsure-about-a-60-fps-mode/)). Your screen refreshes at 60 Hz or more, so without help each console frame is shown twice. The image jumps, holds, jumps. Streaming does not cause it. It is the console's frame rate, passed through. Sony's own app has no setting for this.

## What Smoother motion does

Given frame A and the next frame B, your Mac works out where things moved and draws a frame halfway between. The screen shows A, the in-between, B, and so on. The game still updates 30 times a second. Only the picture is smoother. It runs on your Mac, not the console, and leaves games that already run at 60 fps alone.

## The cost: extra delay

To draw the in-between frame your Mac needs B first. Couchjet's Settings says Smoother motion adds about 20 ms to what you press. One 30 fps frame lasts 33 ms (1000 / 30), so treat 20 to 33 ms as the range until we publish a measured figure.

| Situation | Smoother motion |
|---|---|
| Driving, walking, free camera | On |
| Tight gunfights where you want the least delay | Try both |
| A game that already runs at 60 fps | Does nothing |

## Where it goes wrong

It guesses motion. It guesses badly at scene cuts, where no halfway picture exists between two unrelated shots, and in menus, where text doesn't move like objects. Couchjet holds back at cuts and menus. Thin objects crossing the screen, such as wires and fences, can still smear. If your Mac can't make the frames in time, Couchjet pauses Smoother motion and tries again by itself.

## What you need

A Mac on macOS 26 or later that supports Apple's built-in frame interpolation, a display that refreshes at 60 Hz or more, HDR turned off, and a stable link. Couchjet only shows the Smoother motion switch when your Mac and display qualify. Apple doesn't publish a list of supported chips, so the switch is the test. Sony asks for at least 5 Mbps up and down and recommends 15 Mbps for a better experience ([Sony](https://www.playstation.com/en-us/support/games/playstation-remote-play-on-pc-and-mac/)). If the picture stutters, work through the [lag checklist](/guides/ps5-remote-play-lag-checklist) first: Smoother motion cannot fix a bad network.

## What we have and have not tested

Our 60 fps test run on Mac dropped no frames, and a frame reaches the screen in under 5 ms after it arrives. Smoother motion has passed automated checks but has not had broad hands-on play, and we have tested against one PS5. We have not measured its end-to-end delay in GTA 6, and we have not played GTA 6 with it.

## Related

- [How to play GTA 6 at 60 fps on PS5](/guides/gta-6-ps5-60-fps): every option on the console itself
- [Remote Play lag checklist](/guides/ps5-remote-play-lag-checklist)
- [PS5 Remote Play on Mac](/guides/ps5-remote-play-on-mac)

## Sources

- TweakTown, [Rockstar says GTA 6 will run at 30 fps](https://www.tweaktown.com/news/113337/rockstar-says-gta-6-will-run-at-30-fps-and-its-tech-team-is-still-unsure-about-a-60-fps-mode/). Read from a search summary, not the full article.
- Tom's Hardware, [GTA 6 will run at only 30 fps on consoles at launch](https://www.tomshardware.com/video-games/grand-theft-auto-6-will-run-at-only-30-fps-on-consoles-at-launch-no-performance-mode-promised-even-the-souped-up-ps5-pro-might-not-get-60-fps-support). We read the headline only.
- Sony, [How to use PlayStation Remote Play on PC and Mac](https://www.playstation.com/en-us/support/games/playstation-remote-play-on-pc-and-mac/)
- Couchjet README and Settings text, November 2026.
