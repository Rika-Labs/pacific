#!/usr/bin/env bash
# Publish the runner scripts/pacific/build-runner.sh built, for Cloud machines to install from
# https://pacific.rikalabs.sh/releases. latest.txt moves only once the archive reads back whole.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
FILE="pacific-$VERSION-linux-x86_64.tar.gz"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
export CI=true
cd "$ROOT/edge"
put() { npx wrangler r2 object put "pacific-releases/$1" --file "$2" --remote -c wrangler.pacific.jsonc; }
put "$FILE" "$ROOT/target/package/$FILE"
curl -fsSL --retry 3 "https://pacific.rikalabs.sh/releases/$FILE?check=$(date +%s)" -o "$WORK/$FILE"
cmp "$ROOT/target/package/$FILE" "$WORK/$FILE"
printf '%s' "$VERSION" >"$WORK/latest.txt"
put latest.txt "$WORK/latest.txt"
echo "published $FILE"
