#!/bin/sh
# Renders each mockup screen to a PNG beside this file (macOS, Google Chrome).
cd "$(dirname "$0")" || exit 1
for s in ${*:-create new space phone}; do
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --headless=new --disable-gpu --allow-file-access-from-files \
    --hide-scrollbars --force-device-scale-factor=2 --window-size=1440,900 --virtual-time-budget=2000 \
    --user-data-dir="${TMPDIR:-/tmp}/spaces-mockups" --screenshot="$PWD/$s.png" "file://$PWD/mockups.html?s=$s" 2>/dev/null
done
