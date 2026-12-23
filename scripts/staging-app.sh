#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
unset PACIFIC_APP PACIFIC_ORIGIN PACIFIC_MANAGED_ENGINE PACIFIC_DATA_DIR PACIFIC_IPC_PORT \
  PACIFIC_EDGE_URL PACIFIC_WORKOS_CLIENT_ID PACIFIC_CALLBACK_PORT PACIFIC_IPC_TOKEN PACIFIC_IPC_TOKEN_FILE

(cd "$ROOT" && LUAU_CXXFLAGS=-DNDEBUG cargo build --release -p pacific --bin pacific-engine)
cd "$ROOT/apps/zgx"
PACIFIC_ZGX_ENGINE_BIN="$ROOT/target/release/pacific-engine" exec cargo run --release -- "${@:-main}"
