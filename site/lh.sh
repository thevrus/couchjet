#!/usr/bin/env bash
# Median-of-3 Lighthouse performance runs, mobile + desktop, for one URL.
# Usage: ./lh.sh <url>
# Results land in .lh/{mobile,desktop}-{1,2,3}.json.
set -e
URL=$1
mkdir -p .lh
if [ -z "$CHROME_PATH" ] && [ -x "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" ]; then
  export CHROME_PATH="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
fi
for f in mobile desktop; do
  for i in 1 2 3; do
    npx -y lighthouse@latest "$URL" --only-categories=performance --quiet \
      --chrome-flags="--headless=new" --output=json --output-path=.lh/$f-$i.json \
      $([ "$f" = desktop ] && echo --preset=desktop)
  done
  echo "$f median: $(for i in 1 2 3; do jq '.categories.performance.score*100|round' .lh/$f-$i.json; done | sort -n | sed -n 2p)"
done
echo "--- mobile fixes, biggest first ---"
jq -r '[.audits[] | select(.score!=null and .score<1 and .metricSavings!=null)]
  | sort_by(-((.metricSavings.LCP//0)+(.metricSavings.FCP//0)+(.metricSavings.TBT//0)))
  | .[] | "\(.id) \(.metricSavings) \(.title)"' .lh/mobile-3.json
