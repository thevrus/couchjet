#!/bin/sh
# Writes target/rp-web/demo.h264: 10 s of a 1280x720 60 fps H.264 test pattern, one IDR a second,
# no B-frames. target/ is gitignored. Never commit the sample.
set -eu
cd "$(dirname "$0")/../../.."
mkdir -p target/rp-web
ffmpeg -hide_banner -loglevel error -y -f lavfi -i testsrc2=size=1280x720:rate=60 -t 10 \
  -c:v libx264 -profile:v main -preset veryfast -tune zerolatency -bf 0 -g 60 -keyint_min 60 \
  -sc_threshold 0 -pix_fmt yuv420p -b:v 8M -x264-params aud=1:repeat-headers=1:sliced-threads=0 \
  -f h264 target/rp-web/demo.h264
ls -l target/rp-web/demo.h264
