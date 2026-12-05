#!/bin/sh
# Installs the pinned XcodeGen release into $RUNNER_TEMP (or a temp dir) and puts it on the PATH of
# the following GitHub Actions steps. Checked against the release's SHA-256, so CI never runs a
# moved tag or a tampered download. 2.46.0 wrote the committed Couchjet.xcodeproj; a newer one
# rewrites its upgrade-check fields.
set -eu

VERSION=2.46.0
SHA256=4d9e34b62172d645eed6457cac13fc222569974098ef4ee9c3368bedf0196806
DIR="${RUNNER_TEMP:-$(mktemp -d)}/xcodegen-$VERSION"

mkdir -p "$DIR"
curl -fsSL -o "$DIR/xcodegen.zip" "https://github.com/yonaskolb/XcodeGen/releases/download/$VERSION/xcodegen.zip"
echo "$SHA256  $DIR/xcodegen.zip" | shasum -a 256 -c -
unzip -qo "$DIR/xcodegen.zip" -d "$DIR"
"$DIR/xcodegen/bin/xcodegen" --version
if [ -n "${GITHUB_PATH:-}" ]; then echo "$DIR/xcodegen/bin" >> "$GITHUB_PATH"; fi
