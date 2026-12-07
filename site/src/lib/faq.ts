export type FaqItem = { q: string; a: string };

/** Answers open with the answer, stand alone when quoted, and link the guide that goes deeper. Plain HTML only: a, no other tags. */
export const faqItems: FaqItem[] = [
  {
    q: "What is Couchjet?",
    a: "Couchjet is a free, open-source Remote Play app for the PS5. It streams your own console over your home Wi-Fi to a Mac, iPad, Android phone or Android TV. It is written in Rust, and a frame reaches the screen in under 5\u00a0ms.",
  },
  {
    q: "Is Couchjet an alternative to PlayStation Remote Play?",
    a: "Yes. It does what Sony's PS Remote Play app does for your own console and adds Smoother motion, Picture in Picture, keyboard and mouse, Xbox controller support and button remapping. The table above lists what each app does.",
  },
  {
    q: "Which devices does it run on?",
    a: "Mac (macOS 26 or later) is ready to try. iPad, Android phones and Android TV are in preview. Windows and Linux are planned. The <a href=\"/guides/ps5-remote-play-on-mac\">Mac setup guide</a> walks through the first run.",
  },
  {
    q: "Does it cost anything?",
    a: "No. Couchjet is free, has no ads and needs no account with us. The source is open.",
  },
  {
    q: "What do I need to stream a PS5 to my Mac or iPad?",
    a: "A PS5 on the same home network as your device, and a controller or the on-screen touch controls. Couchjet finds the console and wakes it from rest mode. If it can't find a sleeping console, <a href=\"/guides/ps5-remote-play-wake-from-rest-mode\">three console settings</a> usually fix it.",
  },
  {
    q: "What is Smoother motion?",
    a: "Smoother motion adds a new frame between every two the console sends, so a 30 frames-per-second game looks like 60. It adds a little delay, so leave it off for fast competitive games. It works on a Mac or iPad on version 26 that supports Apple's built-in frame interpolation, and is new on Android. It needs a screen at 60 Hz or more and HDR turned off. The switch only appears in Settings when your device can do it. The <a href=\"/guides/gta-6-ps5-60-fps\">GTA 6 guide</a> shows what it fixes and what it costs.",
  },
  {
    q: "Which controllers work?",
    a: "DualSense works with rumble and adaptive triggers. Xbox controllers work too, without triggers that push back. You can remap any button, or use keyboard and mouse. The <a href=\"/guides/ps5-remote-play-controllers\">controllers guide</a> lists what works where. On iPad, see <a href=\"/guides/dualsense-ipad-remote-play\">DualSense on iPad</a>.",
  },
  {
    q: "Why is PS5 Remote Play laggy, and what helps?",
    a: "Wired links and 5 GHz Wi-Fi help most, then cutting background traffic. Couchjet shows live frame rate, delay and data, and drops quality on a weak network instead of freezing. The <a href=\"/guides/ps5-remote-play-lag-checklist\">lag checklist</a> puts the fixes in order of impact.",
  },
  {
    q: "Does it work with a PS4?",
    a: "PS4 support is built but untested. Couchjet is tested against one PS5.",
  },
  {
    q: "It says my console is busy. What now?",
    a: "A PS5 takes one player at a time and stays busy for about 15 seconds after another device disconnects. Wait a moment and try again. The <a href=\"/guides/ps5-remote-play-console-busy\">busy guide</a> covers the rest.",
  },
];
