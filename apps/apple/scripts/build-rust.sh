#!/bin/sh
# Builds the Rust engine (rp-ffi) for the Xcode target's architectures and refreshes the
# UniFFI Swift bindings in Generated/. Runs as a pre-build phase; cargo keeps it incremental.
# Bindings and the archive are only rewritten when they change, so Xcode doesn't recompile or
# relink on every build. Paths with spaces are not supported (word-split ARCHS/LIBS loop).
set -eu

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
APP="$ROOT/apps/apple"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
# Build C dependencies (libopus) for the app's minimum OS, not the build machine's. Only the
# target platform's variable is set: with both, cmake for aarch64-apple-ios gets
# -mmacosx-version-min and -miphoneos-version-min together and the compiler refuses.
# cmake builds are cached and do not notice a change here: run
# `CARGO_TARGET_DIR=target/xcode cargo clean -p opusic-sys` from the repo root after one.
case "${PLATFORM_NAME:-macosx}" in
  macosx) export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-26.0}" ;;
  *) unset MACOSX_DEPLOYMENT_TARGET; export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-26.0}" ;;
esac

PROFILE=debug
FLAG=""
if [ "${CONFIGURATION:-Debug}" = "Release" ]; then PROFILE=release; FLAG="--release"; fi

# Its own cargo dir: a cargo build or test elsewhere in the repo (another session, the gates)
# would otherwise wait on, or rebuild over, the shared target/. An inherited one is respected.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target/xcode}"

# Matches LIBRARY_SEARCH_PATHS in project.yml: target/couchjet/$(CONFIGURATION:lower), plus
# EFFECTIVE_PLATFORM_NAME (empty on macOS, "-iphoneos" or "-iphonesimulator" for the iPad target)
# so each platform's archive has its own folder.
OUT="$ROOT/target/couchjet/$(echo "${CONFIGURATION:-Debug}" | tr '[:upper:]' '[:lower:]')${EFFECTIVE_PLATFORM_NAME:-}"
mkdir -p "$OUT"
LIBS=""
for ARCH in ${ARCHS:-arm64}; do
  case "${PLATFORM_NAME:-macosx}/$ARCH" in
    macosx/arm64) TRIPLE=aarch64-apple-darwin ;;
    macosx/x86_64) TRIPLE=x86_64-apple-darwin ;;
    iphoneos/arm64) TRIPLE=aarch64-apple-ios ;;
    iphonesimulator/arm64) TRIPLE=aarch64-apple-ios-sim ;;
    *) echo "error: unsupported platform/arch ${PLATFORM_NAME:-macosx}/$ARCH" >&2; exit 1 ;;
  esac
  cargo build --locked --manifest-path "$ROOT/Cargo.toml" -p rp-ffi --lib $FLAG --target "$TRIPLE"
  LIBS="$LIBS $CARGO_TARGET_DIR/$TRIPLE/$PROFILE/librp_ffi.a"
done
# One universal (or single-arch) archive at a fixed path for the linker.
# shellcheck disable=SC2086
lipo -create $LIBS -output "$OUT/librp_ffi.a.tmp"
if cmp -s "$OUT/librp_ffi.a.tmp" "$OUT/librp_ffi.a"; then
  rm "$OUT/librp_ffi.a.tmp"
else
  mv "$OUT/librp_ffi.a.tmp" "$OUT/librp_ffi.a"
fi

FIRST_LIB="$(echo $LIBS | cut -d' ' -f1)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
cargo run --locked --quiet --manifest-path "$ROOT/Cargo.toml" -p rp-ffi --features cli --bin uniffi-bindgen -- \
  generate "$FIRST_LIB" --language swift --out-dir "$TMP"
mkdir -p "$APP/Generated"
for F in rp_ffi.swift rp_ffiFFI.h rp_ffiFFI.modulemap; do
  cmp -s "$TMP/$F" "$APP/Generated/$F" || cp "$TMP/$F" "$APP/Generated/$F"
done
