#!/bin/sh
# Packs an app into a DMG whose Finder window shows the app, an arrow and the Applications
# shortcut on the Couchjet background. Run from anywhere:
#   apps/apple/dmg/make-dmg.sh path/to/Couchjet.app dist/Couchjet-1.0.dmg
# The background PNGs come from make-background.swift; the window size and icon centres below
# must match the constants there. Finder writes the layout into the volume's .DS_Store through
# AppleScript, so this needs a logged-in session (a GitHub macOS runner has one).
set -eu

[ $# -eq 2 ] || { echo "usage: $0 path/to/Couchjet.app out.dmg"; exit 2; }
APP="$1"
DMG="$2"
NAME=Couchjet
HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
MNT=""
trap '[ -n "$MNT" ] && hdiutil detach "$MNT" -quiet -force 2>/dev/null; rm -rf "$WORK"' EXIT

mkdir -p "$WORK/src/.background"
ditto "$APP" "$WORK/src/$NAME.app"
ln -s /Applications "$WORK/src/Applications"
# One TIFF holding both sizes, so Finder draws the 2x one on a Retina screen.
tiffutil -cathidpicheck "$HERE/background.png" "$HERE/background@2x.png" \
  -out "$WORK/src/.background/background.tiff" 2>/dev/null

# Writable first, so Finder can save the layout; compressed at the end.
hdiutil create -volname "$NAME" -srcfolder "$WORK/src" -fs APFS -format UDRW -ov "$WORK/rw.dmg" -quiet
# Finder only sees a browsable volume, and addresses it by name, so a second "$NAME" volume
# would confuse it.
test ! -e "/Volumes/$NAME" || { echo "eject /Volumes/$NAME first"; exit 1; }
MNT=$(hdiutil attach "$WORK/rw.dmg" -noautoopen -noverify | awk -F'\t' '/\/Volumes\// { print $NF }')

osascript <<EOF
tell application "Finder"
  set d to disk "$NAME"
  open d
  set w to container window of d
  set current view of w to icon view
  set toolbar visible of w to false
  set statusbar visible of w to false
  set sidebar width of w to 0
  -- 32 pt of title bar over the 660 x 400 background. A Finder with the path bar on (a
  -- per-person setting) covers the bottom 28 pt of peach horizon, below the labels.
  set bounds of w to {200, 120, 860, 552}
  set o to icon view options of w
  set arrangement of o to not arranged
  set icon size of o to 128
  set text size of o to 13
  set background picture of o to file ".background:background.tiff" of d
  set position of item "$NAME.app" of d to {170, 190}
  set position of item "Applications" of d to {490, 190}
  update d without registering applications
  delay 1
  close w
end tell
EOF

# The volume icon goes in last: hdiutil create leaves it out of the image, and Finder clears
# the custom-icon flag when it saves the window.
cp "$APP/Contents/Resources/AppIcon.icns" "$MNT/.VolumeIcon.icns"
SetFile -a C "$MNT"
chmod -Rf go-w "$MNT" || true
sync
hdiutil detach "$MNT" -quiet
MNT=""
rm -f "$DMG"
hdiutil convert "$WORK/rw.dmg" -format UDZO -imagekey zlib-level=9 -o "$DMG" -quiet
echo "$DMG"
