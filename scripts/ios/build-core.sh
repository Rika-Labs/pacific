#!/bin/bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
PLATFORM="${1:-${PLATFORM_NAME:-iphonesimulator}}"
case "$PLATFORM" in
  iphonesimulator) TARGET=aarch64-apple-ios-sim ;;
  iphoneos) TARGET=aarch64-apple-ios ;;
  *) echo "error: unsupported platform $PLATFORM" >&2; exit 1 ;;
esac
PROFILE=mobile
if [[ "${CONFIGURATION:-Debug}" == "Release" ]]; then PROFILE=mobile-dist; fi
LUAU_ENV=""
if [[ "$PROFILE" == "mobile-dist" ]]; then LUAU_ENV="LUAU_CXXFLAGS=-DNDEBUG"; fi

OUT="$ROOT/target/ios-core/$PLATFORM"
mkdir -p "$OUT/include"

if [[ "${PACIFIC_SKIP_CORE:-}" == "1" && -f "$OUT/libpacific_mobile.a" ]]; then
  echo "note: PACIFIC_SKIP_CORE=1 — reusing $OUT/libpacific_mobile.a"
  exit 0
fi

CARGO_DIRS="$HOME/.cargo/bin"
if FOUND="$(command -v cargo)"; then CARGO_DIRS="$(dirname "$FOUND"):$CARGO_DIRS"; fi
KEEP=()
# DEVELOPER_DIR: without it xcrun falls back to xcode-select, which may be the Command Line Tools.
for name in CARGO_HOME RUSTUP_HOME DEVELOPER_DIR; do
  if [[ -n "${!name:-}" ]]; then KEEP+=("$name=${!name}"); fi
done
run_cargo() {
  env -i HOME="$HOME" USER="${USER:-}" TERM="${TERM:-dumb}" \
    ${KEEP[@]+"${KEEP[@]}"} \
    PATH="$CARGO_DIRS:/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
    IPHONEOS_DEPLOYMENT_TARGET=26.0 \
    CARGO_TARGET_DIR="$ROOT/target" \
    ${CORE_ENV:-} \
    cargo "$@"
}

cd "$ROOT"
CORE_ENV="$LUAU_ENV" run_cargo build --locked -p pacific-mobile --lib --profile "$PROFILE" --target "$TARGET"
run_cargo build --locked -p pacific-mobile --bin uniffi-bindgen --features bindgen --profile mobile

LIB="$ROOT/target/$TARGET/$PROFILE/libpacific_mobile.a"
if [[ "$PROFILE" == "mobile-dist" ]] && LC_ALL=C grep -aqE 'VM[\\/]src[\\/]l[a-z]+\.cpp' "$LIB"; then
  echo "error: $LIB was built with Luau's asserts: build it with LUAU_CXXFLAGS=-DNDEBUG" >&2
  exit 1
fi
cp -p "$LIB" "$OUT/libpacific_mobile.a"

GEN="$OUT/gen"
"$ROOT/target/mobile/uniffi-bindgen" generate --library "$LIB" --language swift --out-dir "$GEN" >/dev/null
cp "$GEN/pacific_coreFFI.h" "$OUT/include/pacific_coreFFI.h"
cp "$GEN/pacific_coreFFI.modulemap" "$OUT/include/module.modulemap"
refresh() { mkdir -p "$(dirname "$2")"; cmp -s "$1" "$2" || cp "$1" "$2"; }
refresh "$GEN/pacific_core.swift" "$ROOT/apps/ios/Pacific/Core/Generated/pacific_core.swift"
refresh "$GEN/pacific_coreFFI.h" "$ROOT/apps/ios/CoreFFI/pacific_coreFFI.h"
refresh "$GEN/pacific_coreFFI.modulemap" "$ROOT/apps/ios/CoreFFI/module.modulemap"
