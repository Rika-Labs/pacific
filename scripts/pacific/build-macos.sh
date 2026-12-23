#!/usr/bin/env bash
# Build Pacific.app (the interface and its engine) into target/package-zgx.
# Needs Xcode, Rust, cmake and Homebrew's zig@0.16.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# A shell inside an official Zeron carries its ZERON_* settings: never build with them.
for name in $(env | grep -o '^ZERON_[A-Z_]*' || true); do unset "$name"; done
export PATH="$HOME/.cargo/bin:$PATH" ZIG="${ZIG:-/opt/homebrew/opt/zig@0.16/bin/zig}"
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
cd "$ROOT"
LUAU_CXXFLAGS=-DNDEBUG cargo build --release --locked -p zeron --bin zeron-engine &
engine=$!
(cd apps/zgx && ZERON_BETA_VERSION="$VERSION" cargo build --release --locked --features beta --target-dir "$PWD/target") &
app=$!
wait "$engine"
wait "$app"
# A development certificate keeps one identity across builds, so macOS remembers the app's permissions.
if [[ -z "${CODESIGN_IDENTITY:-}" ]]; then
  CODESIGN_IDENTITY="$(security find-identity -v -p codesigning | sed -n 's/.*"\(Apple Development: .*\)"/\1/p' | head -1)"
  export CODESIGN_IDENTITY
fi
ZGX_VERSION="$VERSION" ZGX_ENGINE="$ROOT/target/release/zeron-engine" ZGX_BIN="$ROOT/apps/zgx/target/release/zeron-zgx" \
  ZGX_DMG=0 scripts/package-zgx-macos.sh
