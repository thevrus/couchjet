# Video loss concealment (H.265)

Before this change, one lost video frame froze the picture for about a second. The frame
assembler reported the loss (`CorruptFrame`), asked for an IDR, and then dropped every frame
until the IDR arrived. Now, for H.265, the client keeps decoding after a loss. It holds back only
the frames that predict from a picture the decoder never got. An IDR is a fallback for when that
goes on for too long.

Code: `crates/rp-proto/src/hevc.rs` (the reader), `crates/rp-proto/src/frame.rs`
(`FrameAssemblerConfig::conceal_loss`), `crates/rp-core/src/stream/ref_gate.rs` (`RefGate`), and
its hook in `MediaRx`'s frame path.

## What the console does after a loss report

Measured on a PS5 at 1080p60 H.265: 7125 access units, 59 drops injected with
`rp stream --drop-frame-every 120`. Each drop was reported as a corrupt frame with no IDR
request, and the dump was analysed with `rp hevc-refs`.

- After every drop, exactly one frame used the lost picture: the next one, which was already
  encoded when the report went out.
- The frame after that predicted from the last intact picture, skipping both the lost one and
  the tainted one. For example, POC 69 used the lost 68, and POC 70 used 67.
- One slice per frame, short-term references only, and no IDR or CRA unless one was asked for.
- With a longer round trip (Wi-Fi), more frames may still use the lost picture before the
  console reacts.

The cut of that capture in `crates/rp-proto/testdata/phase0_cut.h265` drives the tests.

## The admit rule

`RefGate` reads the parameter sets from the profile header and, for each assembled access unit,
the first slice segment header, with POC per H.265 8.3.1. It keeps the POCs it delivered to the
decoder in the current coded video sequence, in a ring of the last 32.

- An IRAP (IDR, BLA, CRA) always passes. One that starts a sequence clears the set.
- Any other frame passes only if every short-term picture it predicts from
  (`used_by_curr_pic`) is in the set.
- A frame that predicts from a long-term picture passes only if no loss happened since the last
  IRAP. Long-term references are not resolved to POCs.
- A frame that is held back never joins the set, so everything that predicts from it is held
  back too.
- When a header does not parse, or before parameter sets or the first IRAP: frames pass until a
  loss, and after a loss only IRAPs pass, until an IRAP parses again. This is the old rule.

The check uses the RPS used set, not the reference lists (`num_ref_idx_active` and list
modification are not parsed). It can hold back a frame that would have decoded cleanly. It
never lets through a frame whose references are missing.

## Fallback bounds

- The first held-back frame starts a run. An admitted frame or an IRAP ends it.
- Once a run has lasted 150 ms without an admitted frame, it wants an IDR. That want goes
  through MediaRx's IDR pacer, the same one that serves the decoder's requests, so asks are at
  most one per 250 ms while the run lasts. There is no second path that bypasses it.
- Frames held back without POC tracking (the parse-failure rule) want an IDR at once, as before.
- Each run logs one verbose line when it ends: `concealed loss: skipped K frames over M ms (idr
  asked: yes/no)`. The `concealed` stream counter counts held-back frames.

## What the decoder never sees

A frame whose short-term references were not all delivered, and a frame with long-term
references after a loss. So the decoder's own failure path (decode failed, then need IDR) still
means a real decoder failure, not a missing reference. The decoder side (rp-media) is
unchanged.

## Escape hatch

`Tuning::idr_wait_on_loss` (CLI: `--idr-wait-on-loss`, for `rp stream` and `rp play`) restores
the old behaviour for H.265 for A/B runs: on a loss the assembler asks for an IDR and holds back
every frame until it arrives. H.264 always works the old way.

## Limits

- An end-of-sequence NAL at the end of an access unit is not seen, because the reader stops at
  the first slice. A CRA after it would not count as a sequence start. The console sends IDRs,
  not CRAs.
- Only the first slice segment header of each AU is read. The console sends one slice per frame.
