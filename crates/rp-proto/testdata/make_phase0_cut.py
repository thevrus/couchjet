"""Cuts crates/rp-proto/testdata/phase0_cut.h265 from a live capture.

The source is an `rp stream --dump` of a PS5 at 1080p60 H.265 with `--drop-frame-every 120`
(dropped frames are absent from the dump). Not committed: it is 3 MB of game picture.

    python3 -I make_phase0_cut.py phase0.h265 > phase0_cut.h265

Keeps the parameter sets (the profile header: VPS, SPS, PPS) and access units 0..=259 in the
dump's numbering, which span two drops (the AUs after them, 121 and 240, reference the lost
picture). Each slice NAL is cut to its first 100 bytes: the slice segment header is all the
reference tracking reads, and a cut AU fits one AV unit in tests. The cut AUs do not decode.
"""

import sys

AUS = 260
SLICE_BYTES = 100

d = open(sys.argv[1], "rb").read()
starts = []
i = 0
while i + 3 <= len(d):
    if d[i] == 0 and d[i + 1] == 0 and d[i + 2] == 1:
        starts.append(i + 3)
        i += 3
    else:
        i += 1
out = bytearray()
au = -1
for k, s in enumerate(starts):
    e = starts[k + 1] - 3 if k + 1 < len(starts) else len(d)
    while e > s and d[e - 1] == 0:
        e -= 1
    t = (d[s] >> 1) & 0x3F
    if t < 32 and (d[s + 2] >> 7) & 1:
        au += 1
    if au >= AUS:
        break
    nal = d[s:e]
    if t < 32:
        nal = nal[:SLICE_BYTES]
        # A cut must not end in a zero byte: the Annex-B splitter would trim it.
        while nal[-1] == 0:
            nal = nal[:-1]
    out += b"\x00\x00\x00\x01" + nal
sys.stdout.buffer.write(out)
