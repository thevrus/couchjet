---
order: 9
title: "PS5 Remote Play away from home: what Sony says"
h1: "PS5 Remote Play away from home: what Sony says"
description: "Playing your PS5 from outside your home: test near the console first, check UDP port 8572 and NAT Type, watch mobile data. What Sony says, and what we have not tried."
published: 2026-11-30
modified: 2026-11-30
draft: false
# Open items: Couchjet internet play is built but never run live; rewrite with first-hand results once it has. Needs author, human read
---

Sony's advice for playing away from home is short: first make sure your device connects while you are near the console, keep the console on or in rest mode, and use at least 5 Mbps (15 Mbps recommended). If it fails, Sony points at UDP port 8572 and NAT Type 3. Distance can add delay, and mobile data is billed by your carrier.

*Written by the Couchjet team. Couchjet's internet play, through PlayStation Network, is built but has never run live, so everything below is Sony's guidance, not our results.*

## Before you leave

Sony says: "Before trying to connect remotely from outside your home, check that your device connects properly while you're near your console" ([Sony](https://www.playstation.com/en-us/support/games/playstation-remote-play-on-mobile-devices/)). Do that first, so any problem later is the network and not the setup. Then:

- Sign in to the same PlayStation account on the console and the device.
- Leave the PS5 on or in rest mode with internet access. See [waking a PS5](/guides/ps5-remote-play-wake-from-rest-mode) for the three settings.
- Sony warns a device may fail to find the console if you haven't signed in for a while, so connect at least once recently.

## If it won't connect: port 8572 and NAT Type

Sony's troubleshooting page says Remote Play uses UDP port 8572 and suggests trying to open it on your router. It also says that if your network uses NAT Type 3, you may not be able to use Remote Play. In the mobile app, Settings has a NAT Type entry to check ([Sony](https://www.playstation.com/en-us/support/games/ps4-remote-play-connection-troubleshooting/)).

Sony stops there. It does not give router steps. It tells you to contact your internet provider, router maker or mobile carrier. Third-party guides go further, for example on carrier-grade NAT, but they disagree with each other and none is Sony, so we don't repeat them.

## Speed, distance and mobile data

Sony asks for at least 5 Mbps up and down and recommends 15 Mbps. It says more distance between the console and your screen may increase delay. On mobile data, Remote Play "uses a lot more data than most video streaming services", and you may be charged by your carrier. Depending on carrier and conditions, mobile data may not work at all ([Sony](https://www.playstation.com/en-us/support/games/playstation-remote-play-on-mobile-devices/)).

## What we have not tested

We have not run Couchjet's internet play against a real console from outside the home network, so we can't say whether it needs port forwarding or how it behaves on carrier networks. We will rewrite this page with measured results once we have them.

## Related

- [Console busy: wait 15 seconds](/guides/ps5-remote-play-console-busy)
- [Remote Play lag checklist](/guides/ps5-remote-play-lag-checklist)

## Sources

- Sony, [How to use PS Remote Play on mobile devices](https://www.playstation.com/en-us/support/games/playstation-remote-play-on-mobile-devices/)
- Sony, [How to troubleshoot Remote Play connection issues](https://www.playstation.com/en-us/support/games/ps4-remote-play-connection-troubleshooting/)
- Sony, [PS Remote Play](https://www.playstation.com/en-us/remote-play/)
