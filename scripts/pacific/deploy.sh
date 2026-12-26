#!/usr/bin/env bash
# Deploy Pacific's backend to Cloudflare with wrangler, in upstream's order: the vault, the
# database migrations, then the edge. Secrets live outside the repository, in
# ~/.config/pacific/{vault,edge}.secrets.json; keep a copy of VAULT_KEK, which can't be recovered.
set -euo pipefail
if [[ $# -gt 1 || ( $# -eq 1 && "$1" != --dry-run ) ]]; then
  echo "Usage: $0 [--dry-run]" >&2
  exit 2
fi
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SECRETS="${PACIFIC_SECRETS:-$HOME/.config/pacific}"
export CI=true
wr() { npx wrangler "$@" -c wrangler.pacific.jsonc; }
# Complete both bundles before making any changes to the live services.
cd "$ROOT/edge"
[[ -d node_modules ]] || npm ci
npm run card-assets
npm run admin-assets
wr deploy --dry-run
cd "$ROOT/edge/vault"
[[ -d node_modules ]] || npm ci
wr deploy --dry-run
if [[ "${1:-}" == --dry-run ]]; then exit 0; fi
for file in "$SECRETS"/{vault,edge}.secrets.json; do
  [[ -s "$file" ]] || { echo "Missing secrets file $file" >&2; exit 1; }
done
wr deploy
wr secret bulk "$SECRETS/vault.secrets.json"
cd "$ROOT/edge"
wr d1 migrations apply ERRORS_DB --remote
wr deploy
wr secret bulk "$SECRETS/edge.secrets.json"
curl -fsS --retry 10 --retry-delay 3 --retry-all-errors https://pacific.rikalabs.sh/health && echo
