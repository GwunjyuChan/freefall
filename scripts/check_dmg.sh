#!/bin/sh
# Prove a Freefall.dmg works on this Mac without any outside Python or Rust:
# mount it read-only, run the app's own self-test from the mounted volume with
# a PATH that has no Homebrew, pyenv, uv or system Python, and check that the
# app started its bundled brain, picked the Demo model and finished a dry run.
#
#   scripts/check_dmg.sh [path/to/Freefall.dmg]      default: dist/Freefall.dmg
#
# Uses only tools every Mac has (hdiutil, codesign, plutil, grep). Writes the
# self-test output (result.json, brain.log, three onboarding PNGs) to
# a new run directory under build/dmg/check/ (FREEFALL_CHECK_OUT to move it). Nothing is clicked or
# typed, no permission is asked, no key is read, the user's settings and
# history are untouched (see app/Sources/FreefallApp/SelfTest.swift).
set -eu
# Resolved (pwd -P), as dmg_brain.py resolves the paths it builds from, so a
# checkout reached through a symlink is still found by the leak check below.
ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
DMG="${1:-$ROOT/dist/Freefall.dmg}"
OUTPUT_ROOT="${FREEFALL_CHECK_OUT:-$ROOT/build/dmg/check}"
MNT="$ROOT/build/dmg/mnt"
CLEAN_PATH=/bin:/sbin

fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }
[ -f "$DMG" ] || fail "no DMG at $DMG (run scripts/build_dmg.sh)"
mkdir -p "$OUTPUT_ROOT" "$MNT"
OUT="$(mktemp -d "$OUTPUT_ROOT/run.XXXXXX")"
echo "== self-test output: $OUT"

echo "== mount $DMG (read-only)"
hdiutil attach -quiet -nobrowse -readonly -noautoopen -mountpoint "$MNT" "$DMG"
trap 'hdiutil detach -quiet "$MNT" 2>/dev/null || hdiutil detach -quiet -force "$MNT" 2>/dev/null || true' EXIT INT TERM
APP="$MNT/Freefall.app"
BRAIN="$APP/Contents/Resources/brain/rustfall"
[ -x "$BRAIN" ] || fail "no bundled brain at $BRAIN"
[ -f "$APP/Contents/Resources/brain/libonnxruntime.dylib" ] || fail "no ONNX Runtime next to the brain"
codesign --verify --strict --deep "$APP" || fail "the app's signature does not verify"
echo "   signature ok: $(codesign -dv "$APP" 2>&1 | grep -E '^(Authority|Signature)=' | head -1)"
echo "   runtime flags: $(codesign -dv "$APP" 2>&1 | grep -o 'flags=[^ ]*' | head -1)"
if spctl --assess --type execute "$APP" 2>/dev/null; then
  echo "   Gatekeeper: accepted"
else
  echo "   Gatekeeper: not accepted (expected for an ad-hoc or un-notarized build)"
fi

echo "== no build paths inside the app (the build root anywhere, the home folder in our files)"
[ -n "${HOME:-}" ] || fail "HOME is not set"
HOME_P="$(cd "$HOME" && pwd -P)"
LEAKS="$(grep -r -l -a -F -e "$ROOT" "$APP" 2>/dev/null | head -5 || true)"
[ -z "$LEAKS" ] || fail "the build root inside the app (strip or rebuild): $LEAKS"
# The home folder is checked in the files we build, as dmg_brain.py does:
# everything but ONNX Runtime, built by Microsoft (on GitHub's macOS runners
# every build has the same home folder, theirs and ours).
ORT_DIR="$APP/Contents/Resources/brain"
LEAKS="$(find "$APP" -type f ! -path "$ORT_DIR/libonnxruntime.dylib" ! -path "$ORT_DIR/onnxruntime-*" \
  -exec grep -l -a -F -e "$HOME" -e "$HOME_P" {} + 2>/dev/null | head -5 || true)"
[ -z "$LEAKS" ] || fail "the home folder inside our own files (strip or rebuild): $LEAKS"
echo "   none"

echo "== no outside Python on the self-test PATH ($CLEAN_PATH)"
if env -i PATH="$CLEAN_PATH" /bin/sh -c 'command -v python3 || command -v python || command -v uv' >/dev/null; then
  fail "a Python or uv is reachable on $CLEAN_PATH"
fi
echo "   none"

echo "== Freefall --self-test (onboarding > Demo model > disclosure > dry run)"
START=$(date +%s)
env -i HOME="$HOME" USER="${USER:-}" LOGNAME="${LOGNAME:-}" PATH="$CLEAN_PATH" \
  "$APP/Contents/MacOS/Freefall" --self-test "$OUT" >"$OUT/self-test.out" 2>"$OUT/self-test.err" || true
END=$(date +%s)
[ -f "$OUT/result.json" ] || { cat "$OUT/self-test.err" >&2; fail "the self-test wrote no result"; }

field() { plutil -extract "$1" raw -o - "$OUT/result.json" 2>/dev/null || echo ""; }
OK="$(field ok)"
GATE="$(field disclosure_gate_held)"
DEMO="$(field demo)"
PROVIDER="$(field provider_spec)"
EXE="$(field brain_executable)"
BUNDLED="$(field brain_bundled)"
LINE="$(grep -m1 '^brain: ' "$OUT/brain.log" || true)"
echo "   provider:  $PROVIDER"
echo "   disclosure: dry run asked before accepting it held at the gate (no brain, no session, no frame): $GATE"
echo "   brain:     $EXE (bundled=$BUNDLED)"
echo "   brain log: $LINE"
echo "   dry run:   $DEMO, $(field planned_steps) steps planned in $(field seconds) s (self-test total $((END - START)) s)"
echo "   said:      $(field said)"

# The brain reports its executable as it was launched, which can differ from
# BRAIN by a symlinked folder on the way (/var and /private/var, a symlinked
# checkout). Compare folders resolved on both sides; the file name is kept.
resolve() {
  d="$(dirname -- "$1")"
  if [ -d "$d" ]; then printf '%s/%s\n' "$(cd "$d" && pwd -P)" "$(basename -- "$1")"; else printf '%s\n' "$1"; fi
}
BRAIN_R="$(resolve "$BRAIN")"
LOGGED="${LINE#brain: }"
LOGGED="${LOGGED%% (rustfall *}"

[ "$PROVIDER" = "fake:demo" ] || fail "onboarding did not reach the Demo model"
[ "$GATE" = "true" ] || fail "something connected before the disclosure was accepted"
[ "$BUNDLED" = "true" ] && [ "$(resolve "$EXE")" = "$BRAIN_R" ] || fail "the app did not start its bundled brain"
case "$LINE" in
  "brain: "*" (rustfall "*", bundled in Freefall.app)") ;;
  *) fail "the brain's startup log does not name the bundled brain" ;;
esac
[ "$(resolve "$LOGGED")" = "$BRAIN_R" ] || fail "the brain's startup log names another brain: $LOGGED"
[ "$OK" = "true" ] && [ "$DEMO" = "done" ] || fail "the dry run did not finish: $DEMO"
echo "PASS ($OUT)"
