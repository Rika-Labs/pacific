#!/usr/bin/env bash
# Put the Pacific.app scripts/pacific/build-macos.sh built in /Applications and open it.
# Pacific restarts: agents running in local threads stop, those on Cloud go on.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
NEW="$ROOT/target/package-zgx/Pacific.app"
APP="/Applications/Pacific.app"
for name in $(env | grep -oE '^(ZERON|PACIFIC)_[A-Z_]*' || true); do unset "$name"; done
codesign --verify --deep --strict "$NEW"
running() { pgrep -f "^$APP/Contents/MacOS/" >/dev/null; }
ui_running() { pgrep -f "^$APP/Contents/MacOS/pacific([[:space:]]|$)" >/dev/null; }

# Verify the staged copy before asking Pacific to stop any local work.
STAGED="$(mktemp -d /Applications/.pacific-install.XXXXXX)"
cleanup() {
  local rc=$?
  trap - EXIT
  if [[ $rc -ne 0 && -e "$STAGED/old.app" ]]; then
    if running; then
      echo "Pacific is still running. Previous build retained at $STAGED/old.app" >&2
      exit "$rc"
    fi
    if [[ -e "$APP" ]]; then mv "$APP" "$STAGED/failed.app"; fi
    mv "$STAGED/old.app" "$APP"
    echo "Install failed. Restored the previous Pacific build." >&2
    open "$APP" || true
  fi
  rm -rf "$STAGED"
  exit "$rc"
}
trap cleanup EXIT
ditto "$NEW" "$STAGED/Pacific.app"
codesign --verify --deep --strict "$STAGED/Pacific.app"
VERSION="$("$STAGED/Pacific.app/Contents/MacOS/Pacific Engine" --version)"
osascript -e 'quit app id "sh.rikalabs.pacific"' >/dev/null 2>&1 || true
for _ in $(seq 20); do running || break; sleep 0.5; done
if running; then
  pkill -TERM -f "^$APP/Contents/MacOS/" || true
  for _ in $(seq 40); do running || break; sleep 0.5; done
fi
if running; then
  pkill -KILL -f "^$APP/Contents/MacOS/" || true
  for _ in $(seq 10); do running || break; sleep 0.5; done
fi
running && { echo "Pacific is still running: quit it and run this again." >&2; exit 1; }
# Before the rename the interface kept its settings in Zeron's folder: copied once, never moved.
SUPPORT="$HOME/Library/Application Support"
if [[ -d "$SUPPORT/zeron" && ! -e "$SUPPORT/pacific" ]]; then cp -Rp "$SUPPORT/zeron" "$SUPPORT/pacific"; fi
if [[ -e "$APP" ]]; then mv "$APP" "$STAGED/old.app"; fi
mv "$STAGED/Pacific.app" "$APP"
for binary in pacific "Pacific Engine"; do
  cmp "$NEW/Contents/MacOS/$binary" "$APP/Contents/MacOS/$binary"
done
open "$APP"
for _ in $(seq 30); do ui_running && break; sleep 0.5; done
sleep 2
ui_running || { echo "Pacific did not stay open." >&2; exit 1; }
echo "Installed $VERSION"
