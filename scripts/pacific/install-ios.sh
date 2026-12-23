#!/usr/bin/env bash
# Build Pacific for iPhone, sign it with the free Apple team and install it on a paired phone.
# Free signing lasts 7 days: run this again to renew it. The phone must be unlocked.
#   scripts/pacific/install-ios.sh [device-udid]
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
for name in $(env | grep -oE '^(ZERON|PACIFIC)_[A-Z_]*' || true); do unset "$name"; done
export PATH="$HOME/.cargo/bin:$PATH" DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
OUT="$ROOT/target/ios-derived"
APP="$OUT/Build/Products/Release-iphoneos/Pacific.app"
if [[ "${SKIP_BUILD:-}" != 1 ]]; then
  xcodebuild -project "$ROOT/apps/ios/Pacific.xcodeproj" -scheme Pacific -configuration Release \
    -destination 'generic/platform=iOS' -derivedDataPath "$OUT" -allowProvisioningUpdates build
fi
DEVICE="${1:-$(xcrun devicectl list devices 2>/dev/null | awk '/iPhone/ && /(connected|available)/ {for (i=1;i<=NF;i++) if ($i ~ /^[0-9A-F]{8}-[0-9A-F]{16}$/) {print $i; exit}}')}"
[[ -n "$DEVICE" ]] || { echo "No paired iPhone found: plug it in, unlock it and trust this Mac." >&2; exit 1; }
xcrun devicectl device install app --device "$DEVICE" "$APP"
echo "Installed. Works until $(security cms -D -i "$APP/embedded.mobileprovision" | plutil -extract ExpirationDate raw -)"
