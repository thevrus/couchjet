#!/bin/sh
# Builds the Mac app for a release into dist/. Used by .github/workflows/release.yml; runs
# locally too (from any directory).
#   TEAM_ID unset: ad hoc signed and zipped. People choose Open Anyway on first launch.
#   TEAM_ID set:   archived and exported with Developer ID and the hardened runtime, put in a DMG,
#                  notarized and stapled, so it opens without a warning.
# Environment:
#   VERSION, BUILD   required: MARKETING_VERSION and CURRENT_PROJECT_VERSION.
#   TEAM_ID          the personal Apple Developer team.
#   ASC_KEY_PATH, ASC_KEY_ID, ASC_ISSUER_ID
#                    an App Store Connect team API key (.p8) for notarytool; needed with TEAM_ID.
# Output: dist/Couchjet-$VERSION.zip (ad hoc) or dist/Couchjet-$VERSION.dmg (Developer ID).
set -eu

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$ROOT"
: "${VERSION:?set VERSION}" "${BUILD:?set BUILD}"
TEAM_ID="${TEAM_ID:-}"
IDENTITY="Developer ID Application"

xcodebuild_app() {
  xcodebuild -project apps/apple/Couchjet.xcodeproj -scheme Couchjet -configuration Release \
    -derivedDataPath build/dd -disableAutomaticPackageResolution \
    MARKETING_VERSION="$VERSION" CURRENT_PROJECT_VERSION="$BUILD" "$@"
}

# A build without the feed key could never receive an update.
check_update_key() {
  test -n "$(plutil -extract SUPublicEDKey raw "$1/Contents/Info.plist")" ||
    { echo "SUPublicEDKey is empty: this build could never receive updates"; exit 1; }
}

# No bundle in the app (the app, its widget, Sparkle's XPC services) may carry get-task-allow: it
# lets any process of the same user attach and inject code into an app that holds the microphone.
# Xcode adds it unless CODE_SIGN_INJECT_BASE_ENTITLEMENTS is NO (project.yml); the ad hoc zip is
# never notarized, so nothing else would catch it. A signature that can't be read fails too.
check_no_debug_entitlements() {
  BUNDLES=$(find "$1" \( -name '*.app' -o -name '*.appex' -o -name '*.xpc' \) -type d)
  for CODE in $BUNDLES; do
    ENT=$(codesign -d --entitlements - --xml "$CODE" 2>/dev/null) ||
      { echo "cannot read the signature of $CODE"; exit 1; }
    case "$ENT" in
      *get-task-allow*) echo "$CODE is signed with get-task-allow: a release must not be debuggable"; exit 1 ;;
    esac
  done
}

mkdir -p build dist

if [ -z "$TEAM_ID" ]; then
  xcodebuild_app build
  APP=build/dd/Build/Products/Release/Couchjet.app
  check_update_key "$APP"
  check_no_debug_entitlements "$APP"
  ditto -c -k --sequesterRsrc --keepParent "$APP" "dist/Couchjet-$VERSION.zip"
  echo "dist/Couchjet-$VERSION.zip (ad hoc signed, not notarized)"
  exit 0
fi

: "${ASC_KEY_PATH:?set ASC_KEY_PATH, ASC_KEY_ID and ASC_ISSUER_ID}" "${ASC_KEY_ID:?}" "${ASC_ISSUER_ID:?}"
# By hash: the bare name is ambiguous on a Mac that holds certificates of several teams. Looked
# up first so a missing certificate fails before the build, not after it.
IDENTITY_HASH=$(security find-identity -v -p codesigning |
  awk -v n="$IDENTITY" -v t="($TEAM_ID)" 'index($0, n) && index($0, t) { print $2; exit }')
test -n "$IDENTITY_HASH" || { echo "no \"$IDENTITY\" certificate for team $TEAM_ID in the keychain"; exit 1; }

# Archive, then export: the export re-signs Sparkle's XPC services and helpers with this
# identity, keeps the hardened runtime and strips get-task-allow (Sparkle's sandboxing docs).
# A plain `xcodebuild build` leaves them ad hoc signed and notarization rejects the app.
rm -rf build/Couchjet.xcarchive build/export
xcodebuild_app -archivePath build/Couchjet.xcarchive \
  CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY="$IDENTITY" DEVELOPMENT_TEAM="$TEAM_ID" \
  ENABLE_HARDENED_RUNTIME=YES OTHER_CODE_SIGN_FLAGS=--timestamp archive
cat > build/ExportOptions.plist <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>method</key><string>developer-id</string>
	<key>signingStyle</key><string>manual</string>
	<key>signingCertificate</key><string>$IDENTITY</string>
	<key>teamID</key><string>$TEAM_ID</string>
</dict>
</plist>
EOF
xcodebuild -exportArchive -archivePath build/Couchjet.xcarchive \
  -exportPath build/export -exportOptionsPlist build/ExportOptions.plist
APP=build/export/Couchjet.app
check_update_key "$APP"
codesign --verify --deep --strict "$APP"
check_no_debug_entitlements "$APP"
# Notarization rejects an app without the hardened runtime; fail here, before the upload.
codesign -dv "$APP" 2>&1 | grep -q 'flags=.*runtime' ||
  { echo "the signed app lacks the hardened runtime"; exit 1; }
codesign -d --entitlements - "$APP" 2>/dev/null | grep -q audio-input ||
  { echo "the signed app lacks the audio-input entitlement: the microphone would be blocked"; exit 1; }

# The DMG holds the app and an Applications shortcut to drag it onto.
DMG="dist/Couchjet-$VERSION.dmg"
rm -rf build/dmg "$DMG"
mkdir -p build/dmg
ditto "$APP" build/dmg/Couchjet.app
ln -s /Applications build/dmg/Applications
hdiutil create -volname Couchjet -srcfolder build/dmg -fs APFS -format UDZO -ov "$DMG"
codesign --timestamp --sign "$IDENTITY_HASH" "$DMG"

# `submit --wait` can exit 0 with an Invalid result, so read the status it reports.
set -- --key "$ASC_KEY_PATH" --key-id "$ASC_KEY_ID" --issuer "$ASC_ISSUER_ID"
xcrun notarytool submit "$DMG" "$@" --wait --output-format json > build/notary.json
STATUS=$(plutil -extract status raw build/notary.json)
if [ "$STATUS" != "Accepted" ]; then
  echo "notarization: $STATUS"
  xcrun notarytool log "$(plutil -extract id raw build/notary.json)" "$@" || true
  exit 1
fi
xcrun stapler staple "$DMG"
xcrun stapler validate "$DMG"
spctl --assess --type open --context context:primary-signature --verbose "$DMG"
echo "$DMG (Developer ID signed, notarized, stapled)"
