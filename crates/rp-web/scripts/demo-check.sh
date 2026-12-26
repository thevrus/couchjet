#!/bin/sh
# Offline end-to-end check (docs/web-client-plan.md, section 6). No console involved.
# Runs rp-web --demo with headless Google Chrome as the player and passes when rp-web exits 0:
# frames were decoded and drawn, the clock was synced and the total delay was above zero.
# Usage: demo-check.sh [main|worker|https] [http-port] [https-port] [udp-port]
#        (defaults: main 8080 8443 8444)
set -eu
mode=${1:-main}
http_port=${2:-8080}
https_port=${3:-8443}
udp_port=${4:-8444}
cd "$(dirname "$0")/../../.."
[ -f target/rp-web/demo.h264 ] || crates/rp-web/scripts/make-demo.sh
[ -d web/player/node_modules ] || pnpm --dir web/player install
pnpm --dir web/player build
cargo build -q -p rp-web
chrome="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
tmp=$(mktemp -d)
out="$tmp/out.txt"
err="$tmp/err.txt"
agent=""
browser=""
cleanup() {
  if [ -n "$browser" ]; then kill "$browser" 2>/dev/null || true; fi
  if [ -n "$agent" ]; then kill "$agent" 2>/dev/null || true; fi
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
./target/debug/rp-web --demo target/rp-web/demo.h264 --expect-frames 120 --timeout 30 \
  --http-port "$http_port" --port "$https_port" --udp-port "$udp_port" >"$out" 2>"$err" &
agent=$!
i=0
while ! grep -q '^http://' "$out" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -gt 50 ] || ! kill -0 "$agent" 2>/dev/null; then
    cat "$err"
    echo "demo-check: rp-web did not start"
    exit 1
  fi
  sleep 0.1
done
url=$(grep '^http://' "$out")
extra=""
case "$mode" in
  main) ;;
  worker) url="$url&worker=1" ;;
  https)
    url=$(echo "$url" | sed "s|^http://localhost:$http_port|https://localhost:$https_port|")
    extra="--ignore-certificate-errors"
    ;;
  *) echo "demo-check: unknown mode $mode"; exit 2 ;;
esac
"$chrome" --headless=new --user-data-dir="$tmp/profile" --autoplay-policy=no-user-gesture-required \
  --no-first-run $extra "$url" >"$tmp/chrome.txt" 2>&1 &
browser=$!
status=0
wait "$agent" || status=$?
agent=""
kill "$browser" 2>/dev/null || true
wait "$browser" 2>/dev/null || true
browser=""
grep '^client:' "$err" | tail -n 1 || true
if [ "$status" -eq 0 ]; then
  echo "demo-check $mode: PASS"
else
  tail -n 20 "$err"
  echo "demo-check $mode: FAIL (rp-web exit $status)"
fi
exit "$status"
