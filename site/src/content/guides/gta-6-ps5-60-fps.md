---
order: 2
title: "Can you play GTA 6 at 60 fps on PS5? What works in 2026"
h1: "How to play GTA 6 at 60 fps on PS5"
description: "GTA 6 has no 60 fps mode on PS5 or PS5 Pro. Why, what makes its 30 fps feel better, and how streaming it to a Mac, iPad or Android shows 60."
published: 2026-12-02
modified: 2026-12-02
draft: false
---

You can't get a real 60 fps out of GTA 6 on a PS5. The game runs at 30 fps on PS5 and PS5 Pro, with no performance mode in the menu, and Rockstar has said the Pro is not powerful enough for more. What you can do is make the 30 fps steadier, tune motion blur so it judders less, or stream the PS5 to a device that draws an extra frame between each pair the console sends.

*Written by the Couchjet team on December 2, 2026. GTA 6 came out on November 19. We make a Remote Play app, which is the last option below. Console facts come from Rockstar, Sony and press coverage linked in the text.*

## Your options at a glance

| What you do | Frame rate you see | Cost |
|---|---|---|
| Base PS5, default settings | 30, dipping into the high 20s in heavy action | None |
| PS5 Pro | 30, close to locked | A new console |
| Tune motion blur | 30, smoother-looking or sharper | A minute in Settings |
| VRR or 120 Hz on your TV | 30, no change on PS5 | None, and no gain |
| Stream with Couchjet, Smoother motion on | 60 on screen, game still updates at 30 | About 20 ms more delay, up to 33 ms; a supported Mac, iPad or Android |

## Why GTA 6 has no 60 fps mode on PS5

Rockstar targets 30 fps on every console: PS5, PS5 Pro, Xbox Series X and Series S. On November 18, 2026, Rockstar's technology production director Marc Chambers told [Kotaku](https://kotaku.com/gta-6-wont-get-a-60-fps-mode-even-on-ps5-pro-because-its-not-powerful-enough-2000755979) that the PS5 Pro "is not powerful enough to run the game's complex simulation at higher frame rates." Kotaku reports the Pro's CPU is only slightly better than the base PS5's, and the quote points at the simulation, not the graphics, as the limit. Kotaku also reports that a 40 fps mode is not expected soon.

So there is no hidden toggle. Digital Foundry found 30 fps as the target on all four consoles, with no 40 or 60 fps mode anywhere ([GTA BOOM's summary](https://www.gtaboom.com/digital-foundry-finds-that-gta-6-indeed-runs-best-on-ps5-pro-b72f)).

## Option 1: a PS5 Pro gives you a steadier 30, not 60

Sony lists GTA 6 as PS5 Pro Enhanced, and the extras are visual: sharper upscaling with PSSR and ray-traced shadows ([PlayStation Store](https://www.playstation.com/en-us/games/grand-theft-auto-vi/)). Digital Foundry's launch tests, as summarised by [GTA BOOM](https://www.gtaboom.com/digital-foundry-finds-that-gta-6-indeed-runs-best-on-ps5-pro-b72f), found the Pro holds a near-locked 30 fps and only dipped to about 24 in a deliberate stress test. The base PS5 sits mostly at 30 but falls into the high 20s in heavy driving and gunfights.

If those dips bother you, the Pro fixes them. It will not double the frame rate, so don't buy one for that.

## Option 2: set motion blur to taste

[TechRadar](https://www.techradar.com/gaming/dont-overlook-this-gta-6-graphics-setting-on-your-oled-tv-gamers-report-that-motion-blur-could-be-the-key-to-solving-30fps-frame-rate-choppiness-for-some) gives the path as **Settings > Display**, then **Motion Blur**. Players on OLED TVs report that some blur hides 30 fps judder, because an OLED switches pixels so fast that each held frame shows as a sharp step. Others set it to zero for a cleaner picture, and some suggest a middle value of 4 to 6. We haven't tried it ourselves, so test both ends: drive fast past buildings and pan the camera before you decide.

## Option 3: VRR and 120 Hz won't help on PS5

According to [GTA BOOM's summary of Digital Foundry](https://www.gtaboom.com/digital-foundry-finds-that-gta-6-indeed-runs-best-on-ps5-pro-b72f), the PS5's variable refresh rate only kicks in above 48 fps, so at 30 it does nothing. Xbox Series X can output 120 Hz with VRR and smooth its dips; the PS5 has no equivalent. Leave VRR on if you like it for other games; just don't expect a difference here.

## Option 4: stream the PS5 and draw in-between frames

This is the only way we know to see 60 fps from a PS5 copy of GTA 6. [Couchjet](/) streams at 60 fps, but Remote Play can only send what the console renders, so GTA 6 still arrives at 30. Couchjet's **Smoother motion** setting fills the gap: the device you play on draws a frame halfway between each pair the console sends, so the screen shows 60 pictures a second while the game still updates 30 times a second. Camera pans and driving should look noticeably smoother. Games that already run at 60 are left alone.

The cost is delay. To draw the in-between frame, Couchjet has to wait for the next real one: about 20 ms by Couchjet's Settings, and up to one 30 fps frame (33 ms) until we publish a measured figure.

Where it works:

| Device | Smoother motion |
|---|---|
| Mac on macOS 26 or later | Yes, where Apple's built-in frame interpolation is supported |
| iPad on iPadOS 26 or later | Yes, on the same condition |
| Android phone, tablet or TV | New: Couchjet draws the frames on the GPU itself; not yet tried on a real device |

The switch only shows up in Settings when your device and screen can do it. The screen has to refresh at 60 Hz or more. It also works only on a 1080p picture without HDR, so turn **Brighter colors (HDR)** off; with HDR on, the picture passes through at 30. Steps for the Mac, and where it guesses wrong, are in [How to play GTA 6 at 60 fps on Mac with Remote Play](/guides/gta-6-60-fps-remote-play).

Smoother motion can't fix a bad connection. If the stream stutters before you turn it on, work through the [lag checklist](/guides/ps5-remote-play-lag-checklist) first.

## Real 60 fps vs drawn-in frames

They are not the same thing. A real 60 fps mode would halve the time between your button press and the game reacting to it. Drawn-in frames make motion look smoother but add a little delay rather than removing any. For long drives that trade looks easy on paper. For a tight gunfight, try it both ways.

## Will Rockstar add 60 fps later?

Nothing announced. Rockstar's stated reason is the hardware, not unfinished code, so we don't expect a 60 fps patch for PS5 or PS5 Pro. That is our reading, not Rockstar's word. We'll update this page if that changes.

## What we have and haven't tested

Couchjet's 60 fps stream on Mac dropped no frames in our test run, against one PS5. On Mac and iPad, Smoother motion uses Apple's frame interpolation and has passed automated checks but not broad hands-on play. On Android it compiles and its maths is tested, but it had not run on a device as of November 29. We have not yet played GTA 6 with it or measured its delay in this game. The console frame rates above are Digital Foundry's, reported second-hand; we did not test PS5 against PS5 Pro ourselves.

## Related

- [How to play GTA 6 at 60 fps on Mac with Remote Play](/guides/gta-6-60-fps-remote-play)
- [PS5 Remote Play on Mac](/guides/ps5-remote-play-on-mac)
- [Remote Play lag checklist](/guides/ps5-remote-play-lag-checklist)

## Sources

- Kotaku, [GTA 6 won't get a 60 fps mode, even on PS5 Pro](https://kotaku.com/gta-6-wont-get-a-60-fps-mode-even-on-ps5-pro-because-its-not-powerful-enough-2000755979), November 18, 2026.
- GTA BOOM, [Digital Foundry finds GTA 6 runs best on PS5 Pro](https://www.gtaboom.com/digital-foundry-finds-that-gta-6-indeed-runs-best-on-ps5-pro-b72f), November 19, 2026. A summary of Digital Foundry's tech review; we did not read the original.
- TechRadar, [Gamers report motion blur could solve 30 fps choppiness](https://www.techradar.com/gaming/dont-overlook-this-gta-6-graphics-setting-on-your-oled-tv-gamers-report-that-motion-blur-could-be-the-key-to-solving-30fps-frame-rate-choppiness-for-some), November 19, 2026.
- PlayStation Store, [Grand Theft Auto VI](https://www.playstation.com/en-us/games/grand-theft-auto-vi/).
- Couchjet Settings text, December 2026.
