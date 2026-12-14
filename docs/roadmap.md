# Roadmap

What's being built now, what's next, and where help is welcome. For what Couchjet already does,
see the [README](../README.md).

## Now

- **Picture in Picture on iPad:** keep the game in a small window while you use other apps.
- **Picture in Picture on Mac:** fix a freeze when leaving full screen.
- **Keyboard and mouse on Mac:** turn it on or off with ⌘K, with a guide that shows which key is
  which PS5 button.
- **Button remapping on Android**, matching Mac and iPad.
- **Fewer lost button presses:** a protocol fix for fast taps, waiting on a test with the console.

## Next

1. **Testing on real devices.** Many recent features pass automated checks but haven't been tried
   by hand yet (see "Needs testing" below).
2. **Lag test.** Measure the delay from button press to picture with a 240 fps camera. Until then
   the README makes no claim about delay.
3. **First public release:** a Mac app notarized by Apple so it opens without a warning,
   TestFlight on iPad and iPhone, and Obtainium on Android. Until then, every GitHub release
   carries the Mac, iPad/iPhone and Android apps, installable with Homebrew on Mac and an
   AltStore or SideStore source on iPad and iPhone.
4. **Play over the internet:** built on Mac, iPad, iPhone and Android, and the app shows whether
   a game goes over the home network or the internet. The first real run streamed 1080p60 from a
   Mac on another network with no dropped frames. Next: mobile data, and a game started from the
   apps instead of the `rp` command line. PS4 internet play is built in `rp-psn` but isn't in
   `rp play --psn` or the apps yet.
5. **Save a screenshot** of the game from the apps. The `rp` command line can already.
6. **Android catches up** with Mac and iPad: microphone and the Play widget.
7. **Android TV:** support for older 32-bit boxes, and leaving a game with only a controller.
8. **Smoother picture on iPad:** fewer dropped frames.
9. **Couch co-op:** a second controller as a second player on the same stream.
10. **Pair from your phone:** scan a code and sign in on a phone instead of typing a password on
    a TV. Typing a PSN account ID instead of signing in already works for pairing on the home
    network (see "Needs testing"). Scanning a code and playing over the internet still need a
    sign-in.

## Later

- **Apple TV app.**
- **Windows app**, with frame generation on NVIDIA graphics cards.
- **Linux app.**
- **Turn the console off** automatically when you stop playing.

## Needs testing

These are built and pass automated checks, but nobody has tried them by hand yet:

- **Mac:** keyboard and mouse in a game, Picture in Picture, the Play widget.
- **iPad:** button remapping, holding Menu as the PS button, the microphone.
- **iPhone:** the iPad app now runs on iPhone too, locked to landscape while you play. Only tried
  in the simulator.
- **Android:** Smoother motion (now on by default on Android TV), Sharper picture (beta, Snapdragon
  upscaling), the quick-menu hint toast, the phone Settings and Home changes, stream stats, a
  DualSense controller, even pacing on 90 and 120 Hz screens.
- **iPad held upright, and iPhone Duo's inner display:** play as a handheld, with the picture at
  the top and an on-screen controller panel below it.
- **New app icon** on Mac, iPhone, iPad and Android.
- **Pairing with a typed PSN account ID** instead of signing in, on Mac, iPhone, iPad, Android and
  `rp regist`.
- **Session summary** on every app: how the last game went (delay, dropped frames, the likely cause)
  on the end screen and the console's page.
- **Diagnostics report** (Settings › Help) on every app, and the last crash it now includes.
- **Android TV:** installing and playing on a real TV or SHIELD.
- **PS4:** everything. Only a PS5 has been tested. Internet play for PS4 is built in `rp-psn` but
  no PS4 has tried it, and it isn't in `rp play --psn` or the apps yet.
- **Internet play** in the apps on any device, and over mobile data. Only the `rp` command line
  on a Mac has played over the internet so far.
- **Signing in with a passkey:** a PlayStation account that uses a passkey instead of a password.
