# rp: driving a PlayStation console from scripts and agents

`rp` is a Remote Play client for PS5 and PS4 consoles. It finds consoles on the local network, wakes them, puts them in rest mode, and streams their video.

## Start here

1. `rp consoles --json` lists the saved consoles. Each has a name, an address, the path of its pairing file, and a default marker.
2. `rp status --json` asks the default console (or `rp status NAME`) for its state. The answer has `state` (`ready` or `standby`) and the running game, if any.
3. `rp discover --json` finds consoles by broadcast when none is saved.
4. `rp psn consoles --json` lists consoles linked to the signed-in PSN account. It prints only a name and whether Remote Play is on.

JSON goes to stdout and nothing else does. Errors go to stderr.

## Naming a console

`rp use NAME IP REGIST-FILE [ps4]` saves a console and makes it the default. `rp use NAME` switches the default. `rp status`, `rp wake`, `rp rest`, `rp play`, `rp stream`, `rp screenshot` and `rp press` accept a name, or nothing for the default, in place of an address and a pairing file. The address-first forms still work.

## See the screen

`rp screenshot [NAME] out.jpg` opens a small 1080p session, waits for the first picture (`--wait-ms N`, default 10000), saves it as a JPEG and disconnects. It refuses to overwrite an existing `out.jpg` and exits 2 unless you pass `--force`. It works on macOS only. It never wakes a console in rest mode and exits 3 with a message instead, so run `rp status` first and ask the human before `rp wake`. With `--json` it prints `path`, `width`, `height` and `app` (the running game, or null). Then look at the image file. The picture is the user's game, so keep it local.

## Press buttons

`rp press [NAME] BUTTON...` presses each button in order. Buttons are cross, circle, square, triangle, up, down, left, right, l1, r1, l2, r2, l3, r3, options, create (or share), ps and touchpad. `--hold-ms N` sets how long each is held (default 100) and `--gap-ms N` the pause between them (default 250). `--screenshot out.jpg` saves a picture about 700 ms after the last press, and like `rp screenshot` it refuses an existing file unless you add `--force`. At most 100 buttons per run. An unknown button exits 2 and lists the valid names.

This is off by default. Automated input can break PlayStation Network terms (Terms of Service section 10.7 bans bots or scripts) and can get an account or console suspended. Only the human can turn it on, by setting `RP_ALLOW_INPUT=1` in the environment for their own testing or accessibility use. Never set it yourself. Without it `rp press` exits 2.

A typical loop is `rp screenshot`, decide, `rp press`, `rp screenshot`. Each command is its own session, so wait 15 seconds between them.

## Rules

- A console takes one client at a time. Run one `rp` session command at a time. After any client disconnects, the PS5 answers busy for 10 to 14 seconds. Wait 15 seconds before you reconnect.
- Ask the human before `wake`, `rest`, `play`, `stream`, `screenshot` or `press` when someone else may be using the console. Waking, resting or connecting interrupts them.
- Never print, copy, move or edit anything in `~/.config/rp`. It holds pairing keys. `rp` itself creates only the `consoles` file there, and the pairing files of `rp regist` and `rp psn register`.
- Pairing a new console with `rp regist` needs a human to read the PIN off the console's screen. You cannot do it alone.
- `rp psn register NAME` pairs a PS5 through PSN without a PIN, but only after a human signed in with `rp psn login`. It is experimental and connects to the console, so ask first. Pass `--out DIR` to keep the keys out of `~/.config/rp`. It refuses to replace a saved pairing for the same console or name, and if it finds one only after the console answered, it keeps the new keys in a `.regist.new` file beside it. Never pass `--replace` yourself, and never rename a `.regist.new` file. That is the human's call.
- `rp wake NAME` needs a pairing file with a registration key that is hex text. Otherwise pass the key as an argument.

## Exit codes

- 0 success
- 1 error
- 2 usage error (bad arguments)
- 3 console not found or not answering
