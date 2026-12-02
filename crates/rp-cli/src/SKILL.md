# rp: driving a PlayStation console from scripts and agents

`rp` is a Remote Play client for PS5 and PS4 consoles. It finds consoles on the local network, wakes them, puts them in rest mode, and streams their video.

## Start here

1. `rp consoles --json` lists the saved consoles. Each has a name, an address, the path of its pairing file, and a default marker.
2. `rp status --json` asks the default console (or `rp status NAME`) for its state. The answer has `state` (`ready` or `standby`) and the running game, if any.
3. `rp discover --json` finds consoles by broadcast when none is saved.
4. `rp psn consoles --json` lists consoles linked to the signed-in PSN account. It prints only a name and whether Remote Play is on.

JSON goes to stdout and nothing else does. Errors go to stderr.

## Naming a console

`rp use NAME IP REGIST-FILE [ps4]` saves a console and makes it the default. `rp use NAME` switches the default. `rp status`, `rp wake`, `rp rest`, `rp play` and `rp stream` accept a name, or nothing for the default, in place of an address and a pairing file. The address-first forms still work.

## Rules

- A console takes one client at a time. After any client disconnects, the PS5 answers busy for 10 to 14 seconds. Wait 15 seconds before you reconnect.
- Ask the human before `wake`, `rest`, `play` or `stream` when someone else may be using the console. Waking, resting or connecting interrupts them.
- Never print, copy, move or edit anything in `~/.config/rp`. It holds pairing keys. `rp` itself only creates the `consoles` file there.
- Pairing a new console needs a human to read the PIN off the console's screen. You cannot do it alone.
- `rp wake NAME` needs a pairing file with a registration key that is hex text. Otherwise pass the key as an argument.

## Exit codes

- 0 success
- 1 error
- 2 usage error (bad arguments)
- 3 console not found or not answering
