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
STAGED="$(mktemp -d /Applications/.pacific-install.XXXXXX)"
ditto "$NEW" "$STAGED/Pacific.app"
if [[ -e "$APP" ]]; then mv "$APP" "$STAGED/old.app"; fi
mv "$STAGED/Pacific.app" "$APP"
rm -rf "$STAGED"
open "$APP"
echo "Installed $("$APP/Contents/MacOS/Pacific Engine" --version)"
