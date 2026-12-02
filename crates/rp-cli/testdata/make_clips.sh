#!/bin/sh
# Regenerates the rp-cli hevc-refs fixtures: small Annex-B HEVC clips plus the oracle files
# (`*.expected`) derived from ffmpeg's `trace_headers` bitstream filter by trace_oracle.py,
# independently of crates/rp-cli/src/hevc_refs.rs. The two rp-media clips are read in place.
#
#   sh crates/rp-cli/testdata/make_clips.sh
#
# Needs ffmpeg with libx265 and python3.
set -eu
cd "$(dirname "$0")"
FF="${FFMPEG:-ffmpeg}"
SRC="-f lavfi -i testsrc2=size=160x96:rate=30"
COMMON="-hide_banner -loglevel error -y"
X265="repeat-headers=1:aud=1:scenecut=0:log-level=error"

# P-heavy, one slice per frame, IDR every 60 frames.
$FF $COMMON $SRC -frames:v 120 -c:v libx265 -preset veryfast -tune zerolatency -b:v 200k \
  -x265-params "keyint=60:min-keyint=60:bframes=0:$X265" -bsf:v hevc_mp4toannexb -f hevc p_1slice.h265
# The same with four slices per frame (one per CTU row of a 256-high picture).
$FF $COMMON -f lavfi -i testsrc2=size=320x256:rate=30 -frames:v 120 -c:v libx265 -preset veryfast -tune zerolatency -b:v 100k \
  -x265-params "keyint=60:min-keyint=60:bframes=0:slices=4:$X265" -bsf:v hevc_mp4toannexb -f hevc p_4slices.h265
# B-frames: reordering, RPSs in the SPS, inter-RPS prediction.
$FF $COMMON $SRC -frames:v 120 -c:v libx265 -preset veryfast -b:v 200k \
  -x265-params "keyint=60:min-keyint=60:bframes=3:$X265" -bsf:v hevc_mp4toannexb -f hevc b_frames.h265
# 300 frames, one IDR: the 8-bit POC LSB wraps once.
$FF $COMMON $SRC -frames:v 300 -c:v libx265 -preset ultrafast -tune zerolatency -b:v 100k \
  -x265-params "keyint=1000:min-keyint=1000:bframes=0:$X265" -bsf:v hevc_mp4toannexb -f hevc poc_wrap.h265

for f in p_1slice p_4slices b_frames poc_wrap; do
  $FF -hide_banner -v trace -i "$f.h265" -c copy -bsf:v trace_headers -f null - 2>&1 | python3 -I trace_oracle.py > "$f.expected"
  $FF -hide_banner -threads 1 -v debug -i "$f.h265" -f null - 2>&1 | python3 -I trace_oracle.py poc > "$f.poc"
done
for f in hevc_8bit hevc_10bit; do
  $FF -hide_banner -v trace -i "../../rp-media/testdata/$f.h265" -c copy -bsf:v trace_headers -f null - 2>&1 | python3 -I trace_oracle.py > "$f.expected"
  $FF -hide_banner -threads 1 -v debug -i "../../rp-media/testdata/$f.h265" -f null - 2>&1 | python3 -I trace_oracle.py poc > "$f.poc"
done
ls -l ./*.h265 ./*.expected ./*.poc
