#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."

skip=" codex_availability windows_native managed_install muse_account_live pi_live omp_live real_acp_lifecycle real_quiet_survey coordinator "
tests=()
for f in crates/harness/tests/*.rs crates/preview/tests/*.rs crates/doc/tests/*.rs; do
  name="$(basename "$f" .rs)"
  [[ "$skip" == *" $name "* ]] || tests+=(--test "$name")
done
for t in misc geometry session_publication restart_resume side_chats message_queue voice_runtime device_routing device_room plugin_services restart_hook; do
  tests+=(--test "$t")
done

exec cargo nextest run --config-file scripts/ci/nextest.toml --locked --no-fail-fast \
  -p pacific-harness -p pacific-engine -p pacific-sync -p pacific-update -p pacific-doc -p pacific-preview \
  -p pacific-mcp -p pacific-proto -p pacific-rpc -p pacific-orb -p pacific-voice-session -p pacific-voice-media \
  -p pacific-cli -p pacific-launch -p pacific-notify -p pacific-voice \
  --features pacific-harness/native-fixture \
  --lib --bins "${tests[@]}" \
  -E 'not ((package(pacific-proto) & not test(voice)) | (package(pacific-rpc) & kind(lib)))' "$@"
