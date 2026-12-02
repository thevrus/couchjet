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
2. **Copy a diagnostics report:** one button that gathers stream stats, the connection check
   result, your device and console model and recent logs, with pairing keys removed, to paste
   into an issue.
3. **Lag test against Sony's app.** A 240 fps camera, measured the same way on both. Until then
   the README makes no "faster than Sony" claim.
4. **First public release:** a Mac app notarized by Apple so it opens without a warning, signed
   updates on Mac and Android, a GitHub repo and release page, and easier installs (Homebrew on
   Mac, TestFlight on iPad, Obtainium on Android).
5. **Play over the internet:** built on Mac and iPad, needs its first real run, then Android.
6. **Save a screenshot** of the game.
7. **Android catches up** with Mac and iPad: microphone, internet play, the Play widget.
8. **Android TV:** support for older 32-bit boxes, and leaving a game with only a controller.
9. **Smoother picture on iPad:** fewer dropped frames.
10. **Couch co-op:** a second controller as a second player on the same stream.
11. **Pair from your phone:** scan a code and sign in on a phone instead of typing a password on
    a TV.

## Later

- **iPhone app.**
- **Apple TV app.**
- **Windows app**, with frame generation on NVIDIA graphics cards.
- **Linux app.**
- **Turn the console off** automatically when you stop playing.

## Needs testing

These are built and pass automated checks, but nobody has tried them by hand yet:

- **Mac:** keyboard and mouse in a game, Picture in Picture, the Play widget.
- **iPad:** button remapping, holding Menu as the PS button, the microphone.
- **Android:** Smoother motion, stream stats, a DualSense controller.
- **Android TV:** installing and playing on a real TV or SHIELD.
- **PS4:** everything. Only a PS5 has been tested.
- **Internet play** on any device.
- **Signing in with a passkey:** a PlayStation account that uses a passkey instead of a password.
