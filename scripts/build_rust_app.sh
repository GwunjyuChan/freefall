#!/bin/sh
# Build the Rust macOS app (clients/macos-app) as a signed .app with its brain
# (Rustfall) inside, and optionally a DMG (macOS 14+, Apple silicon).
#
#   scripts/build_rust_app.sh                 build/rust-app/Freefall Rust.app (release)
#   scripts/build_rust_app.sh --debug         debug builds (faster; CI; never ship one)
#   scripts/build_rust_app.sh --dmg           also dist/Freefall-Rust.dmg
#   scripts/build_rust_app.sh --variant main  named Freefall, id ai.freefall.app (takes the Swift app's place)
#
# The default "preview" variant is "Freefall Rust" (ai.freefall.rust-app): it
# installs next to the Swift app with its own privacy permissions. Signing
# and notarization follow the same variables as scripts/build_dmg.sh
# (FREEFALL_SIGN_ID, FREEFALL_NOTARY_PROFILE or FREEFALL_NOTARY_KEY*); without
# them the app is ad-hoc signed. Intermediate files: build/rust-app/work.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${FREEFALL_RUST_APP_OUT:-$ROOT/build/rust-app}"
WORK="$OUT/work"
DIST="${FREEFALL_DMG_DIST:-$ROOT/dist}"
PROFILE=release
DMG=0
VARIANT=preview
while [ $# -gt 0 ]; do
  case "$1" in
    --debug) PROFILE=debug ;;
    --dmg) DMG=1 ;;
    --variant) VARIANT="${2:?--variant needs preview or main}"; shift ;;
    -h|--help) sed -n '2,16p' "$0"; exit 0 ;;
    *) echo "unknown option: $1 (see --help)"; exit 2 ;;
  esac
  shift
done

step() { printf '\n==> %s\n' "$1"; }
fail() { printf '\nerror: %s\n' "$1" >&2; exit 1; }

[ "$(uname -s)" = Darwin ] || fail "the app is built on macOS"
[ "$(uname -m)" = arm64 ] || fail "the app is Apple silicon only for now"
command -v cargo >/dev/null 2>&1 || fail "cargo is missing: https://rustup.rs"
HOST_PY="${FREEFALL_HOST_PYTHON:-$(command -v python3 || true)}"
[ -n "$HOST_PY" ] || fail "the build helpers need Python 3.11+"
HELPER="$ROOT/scripts/dmg_brain.py"
NAME="$("$HOST_PY" "$ROOT/scripts/rust_app.py" name --variant "$VARIANT")"
APP="$OUT/$NAME.app"

MODE="$("$HOST_PY" "$HELPER" plan --field mode)"
IDENTITY="$("$HOST_PY" "$HELPER" plan --field identity)"
WHY="$("$HOST_PY" "$HELPER" plan --field why)"
step "Release plan: $MODE ($WHY)"
[ "$MODE" != error ] || fail "$WHY"

if [ "$PROFILE" = release ]; then
  # No build machine paths in the binaries (see build_dmg.sh); their own target dir.
  CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
  export RUSTFLAGS="--remap-path-prefix=$HOME=/build-home --remap-path-prefix=$CARGO_HOME_DIR=/cargo --remap-path-prefix=$ROOT=/freefall"
  export CARGO_TARGET_DIR="$WORK/target"
  APP_BIN="$WORK/target/release/freefall-app"
  BRAIN_BIN="$WORK/target/release/rustfall"
  FLAGS="--locked --release"
else
  # Debug: the workspaces' own target dirs, so a test build is reused.
  unset CARGO_TARGET_DIR
  APP_BIN="$ROOT/clients/target/debug/freefall-app"
  BRAIN_BIN="$ROOT/rustfall/target/debug/rustfall"
  FLAGS="--locked"
fi

step "freefall-app ($PROFILE) and the Rustfall brain ($PROFILE)"
# shellcheck disable=SC2086
cargo build $FLAGS --manifest-path "$ROOT/clients/Cargo.toml" -p freefall-mac-app --bin freefall-app
# shellcheck disable=SC2086
cargo build $FLAGS --manifest-path "$ROOT/rustfall/Cargo.toml" -p rustfall

step "$NAME.app"
mkdir -p "$OUT"
"$HOST_PY" "$ROOT/scripts/rust_app.py" bundle --variant "$VARIANT" \
  --exe "$APP_BIN" --out "$APP"
"$HOST_PY" "$HELPER" stage --app "$APP" --cache "$WORK/cache" --rustfall "$BRAIN_BIN"
if [ "$PROFILE" = release ]; then
  strip -S "$APP/Contents/MacOS/Freefall"
fi
plutil -lint "$APP/Contents/Info.plist"
"$APP/Contents/MacOS/Freefall" --version

step "Signature"
"$HOST_PY" "$HELPER" sign --app "$APP" --identity "$IDENTITY" --work "$WORK"
if [ "$PROFILE" = release ]; then
  step "Leak check"
  "$HOST_PY" "$HELPER" leaks --app "$APP"
else
  echo "    debug build: no leak check (debug binaries carry build paths; never ship one)"
fi

notarize() (  # file
  NOTARY_ARGS="$("$HOST_PY" "$HELPER" plan --field notary)"
  IFS='
'
  set -f
  # shellcheck disable=SC2086
  xcrun notarytool submit "$1" $NOTARY_ARGS --wait --timeout 30m
)

if [ "$MODE" = notarize ]; then
  step "Notarize and staple the app"
  ZIP="$WORK/notarize.zip"
  rm -f "$ZIP"
  ditto -c -k --keepParent "$APP" "$ZIP"
  notarize "$ZIP"
  xcrun stapler staple "$APP"
  rm -f "$ZIP"
fi

if [ "$DMG" = 1 ]; then
  step "DMG"
  FILE="$DIST/$(printf '%s' "$NAME" | tr ' ' '-').dmg"
  ROOTDIR="$WORK/dmgroot"
  rm -rf "$ROOTDIR" "$FILE"
  mkdir -p "$ROOTDIR" "$DIST"
  ditto "$APP" "$ROOTDIR/$NAME.app"
  ln -s /Applications "$ROOTDIR/Applications"
  hdiutil create -quiet -volname "$NAME" -srcfolder "$ROOTDIR" -fs APFS -format ULMO -ov "$FILE"
  rm -rf "$ROOTDIR"
  if [ -n "$IDENTITY" ]; then
    codesign --force --timestamp --sign "$IDENTITY" "$FILE"
  fi
  if [ "$MODE" = notarize ]; then
    notarize "$FILE"
    xcrun stapler staple "$FILE"
  fi
  hdiutil verify -quiet "$FILE"
  echo "    built $FILE"
fi
step "Built $APP ($MODE)"
