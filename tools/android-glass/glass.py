#!/usr/bin/env python3
"""Decoded-to-glass delay of a playing Android stream, on one clock for every path.

The A/B in docs/android-upscaling.md: run it once with the decoder rendering into the window
(Smoother motion and Sharper picture off), once through OpenGL, and compare the p95 lines.

    adb shell setprop debug.rp.framelog 1     # then start a stream in the app
    tools/android-glass/glass.py --seconds 30 [--serial SERIAL] [--layer NAME]

How it joins the two sources:
- The sink writes "framelog decoded pts=P ns=D" when a frame leaves the decoder and
  "framelog queued pts=P desired=Q" when it is queued for the screen (logcat, tag rp-media).
  D and Q are CLOCK_MONOTONIC ns. Q is the exact time handed to the system: the render time
  of releaseOutputBufferAtTime, or the EGL presentation time.
- `dumpsys SurfaceFlinger --latency LAYER` lists the last frames of a layer as
  "desiredPresent actualPresent frameReady" in ns on the same clock [verify on each device].
  Its desiredPresent is matched to Q (nearest, within MATCH_NS), and actualPresent - D is
  that frame's decoded-to-glass time.

SurfaceFlinger keeps about 128 frames per layer, so it is read every POLL_S seconds.
"""

import argparse
import bisect
import re
import statistics
import subprocess
import sys
import threading
import time

POLL_S = 1.0
MATCH_NS = 2_000_000
PENDING = (1 << 63) - 1

DECODED = re.compile(r"framelog decoded pts=(\d+) ns=(\d+)")
QUEUED = re.compile(r"framelog queued pts=(\d+) desired=(-?\d+)")


def adb(serial, *args):
    cmd = ["adb"] + (["-s", serial] if serial else []) + list(args)
    return subprocess.run(cmd, capture_output=True, text=True, check=True).stdout


def find_layer(serial):
    names = [n.strip() for n in adb(serial, "shell", "dumpsys", "SurfaceFlinger", "--list").splitlines()]
    views = [n for n in names if "couchjet" in n and (n.startswith("SurfaceView") or "SurfaceView[" in n)]
    # The buffer queue's own layer, where the app's frames land: "(BLAST)" from Android 12,
    # the plain "SurfaceView - ..." layer before (not its "Background for" sibling).
    blast = [n for n in views if "BLAST" in n]
    found = (blast or views)
    if not found:
        sys.exit("no couchjet SurfaceView layer: is a stream playing? Pass --layer (see dumpsys SurfaceFlinger --list)")
    return found[0]


def read_latency(serial, layer, rows):
    out = adb(serial, "shell", "dumpsys", "SurfaceFlinger", "--latency", f"'{layer}'")
    for line in out.splitlines()[1:]:
        parts = line.split()
        if len(parts) != 3:
            continue
        desired, actual, ready = (int(p) for p in parts)
        if desired <= 0 or actual <= 0 or actual == PENDING:
            continue
        rows[desired] = actual


def cadence(times_ns, frame_ns):
    """How many steps between consecutive times were one frame, two, or more."""
    steps = [b - a for a, b in zip(times_ns, times_ns[1:])]
    counts = {}
    for step in steps:
        n = max(1, round(step / frame_ns))
        counts[n] = counts.get(n, 0) + 1
    return ", ".join(f"{counts[n]} x {n}" for n in sorted(counts)) or "none"


def percentile(values, p):
    ordered = sorted(values)
    return ordered[max(0, -(-len(ordered) * p // 100) - 1)]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--seconds", type=float, default=30)
    ap.add_argument("--serial")
    ap.add_argument("--layer")
    a = ap.parse_args()

    layer = a.layer or find_layer(a.serial)
    print(f"layer: {layer}")
    adb(a.serial, "logcat", "-c")
    logcat = subprocess.Popen(
        ["adb"] + (["-s", a.serial] if a.serial else []) + ["logcat", "-v", "raw", "-s", "rp-media"],
        stdout=subprocess.PIPE, text=True,
    )
    decoded, queued = {}, []

    def reader():
        for line in logcat.stdout:
            if m := DECODED.search(line):
                decoded[int(m[1])] = int(m[2])
            elif m := QUEUED.search(line):
                queued.append((int(m[1]), int(m[2])))

    thread = threading.Thread(target=reader, daemon=True)
    thread.start()
    rows = {}
    end = time.monotonic() + a.seconds
    while time.monotonic() < end:
        read_latency(a.serial, layer, rows)
        time.sleep(POLL_S)
    read_latency(a.serial, layer, rows)
    logcat.terminate()
    thread.join(timeout=2)

    if not queued:
        sys.exit("no framelog lines: set debug.rp.framelog to 1 before the stream starts")
    desired = sorted(rows)
    glass_ms, unmatched = [], 0
    for pts, q in queued:
        i = bisect.bisect_left(desired, q)
        near = [d for d in desired[max(0, i - 1):i + 1] if abs(d - q) <= MATCH_NS]
        if not near or pts not in decoded:
            unmatched += 1
            continue
        d = min(near, key=lambda d: abs(d - q))
        glass_ms.append((rows[d] - decoded[pts]) / 1e6)

    # Cadence: steps between frames queued (what the app asked for) and between frames shown
    # (what reached the glass), in frames of the display's own period.
    period = int(adb(a.serial, "shell", "dumpsys", "SurfaceFlinger", "--latency", f"'{layer}'").splitlines()[0])
    print(f"display period {period / 1e6:.2f} ms")
    print(f"queued cadence: {cadence(sorted(q for _, q in queued), period)}")
    print(f"shown cadence:  {cadence(sorted(rows.values()), period)}")
    total = len(queued)
    print(f"frames queued: {total}, matched: {len(glass_ms)} ({100 * len(glass_ms) / total:.0f}%)")
    if len(glass_ms) < total * 0.9:
        print("fewer than 90% matched: check the --latency columns on this device before trusting this")
    if glass_ms:
        print(
            f"decoded to glass: p50 {percentile(glass_ms, 50):.2f} ms, p95 {percentile(glass_ms, 95):.2f} ms, "
            f"p99 {percentile(glass_ms, 99):.2f} ms, mean {statistics.fmean(glass_ms):.2f} ms"
        )


if __name__ == "__main__":
    main()
