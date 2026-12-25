import { installOnEither, quiesceOnEither, restartOnEither, startOnEither, stopOnEither } from "../upstream-names";

export const CLOUD_UNIT_NAME = "pacific-cloud.service";

export const FORK_SCRUB_MARKER_NAME = ".pacific-fork-scrubbed";

export const CLOUD_BOOT_UNIT_NAME = "pacific-cloud-boot.service";
export const CLOUD_BOOT_UNIT = `[Unit]
Description=Start the Pacific Cloud engine when the machine comes back

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'tok="\${PACIFIC_FORK_PENDING_SCRUB:-}"; [ -n "$tok" ] || tok="$(tr "\\\\0" "\\\\n" </proc/1/environ 2>/dev/null | sed -n "s/^PACIFIC_FORK_PENDING_SCRUB=//p" | head -n 1)"; if [ -n "$tok" ] && [ "$(cat /etc/systemd/system/${FORK_SCRUB_MARKER_NAME} 2>/dev/null || true)" != "$tok" ]; then exit 0; fi; exec /bin/systemctl start --no-block ${CLOUD_UNIT_NAME}'

[Install]
WantedBy=multi-user.target
`;

export const toBase64Utf8 = (input: string): string => {
  const bytes = new TextEncoder().encode(input);
  let bin = "";
  for (const byte of bytes) bin += String.fromCharCode(byte);
  return btoa(bin);
};

export const BOATIGNORE_START = "# pacific-managed-start";
export const BOATIGNORE_END = "# pacific-managed-end";

export const DEFAULT_BOATIGNORE = [
  ".pacific/cloud/codex-home/cache/",
  ".pacific/cloud/codex-home/plugins/cache/",
  ".pacific/.download.*",
  ".pacific/.repair.*",
  ".pacific/logs/*.old",
  ".npm/_cacache/",
  ".bun/install/cache/",
  ".cargo/registry/cache/",
  ".cargo/registry/src/",
  ".cache/pip/",
  ".cache/uv/",
  ".cache/go-build/",
  "**/target/*/incremental/",
  ""
].join("\n");

export const MANAGED_BOATIGNORE_BLOCK = `${BOATIGNORE_START}\n${DEFAULT_BOATIGNORE}${BOATIGNORE_END}\n`;

export const BOATIGNORE_MERGE_COMMAND = (destExpr: string): string => [
  `bi_target=${destExpr}`,
  `bi_tmp="$(mktemp)"`,
  `bi_block="$(mktemp)"`,
  `printf %s '${toBase64Utf8(MANAGED_BOATIGNORE_BLOCK)}' | base64 -d >"$bi_block"`,
  `if [ -f "$bi_target" ]; then`,
  `  awk 'BEGIN{skip=0} $0=="${BOATIGNORE_START}"{skip=1;next} $0=="${BOATIGNORE_END}"{skip=0;next} !skip{print}' "$bi_target" >"$bi_tmp"`,
  `else`,
  `  : >"$bi_tmp"`,
  `fi`,
  `cat "$bi_block" >>"$bi_tmp"`,
  `if cmp -s "$bi_tmp" "$bi_target" 2>/dev/null; then`,
  `  rm -f "$bi_tmp" "$bi_block"`,
  `else`,
  `  install -m 0644 "$bi_tmp" "$bi_target"`,
  `  rm -f "$bi_tmp" "$bi_block"`,
  `fi`
].join("\n");

export const BOAT_PRE_STOP_SCRIPT = `#!/bin/sh
# Pacific Cloud: Boat native pre-stop hook (edge/src/cloud/install-script.ts).
"$HOME/.pacific/app/current/pacific" quiesce --park --force-checkpoint || true
`;

export const DEFAULT_PLAYBOOK_PATHS: readonly string[] = [
  ".pacific/app/current/pacific-engine",
  ".pacific/app/current/pacific",
  ".pacific/runner.json",
  ".pacific/runner-key",
  ".pacific/cloud-session.json",
  ".pacific/docs.sqlite3",
  ".pacific/docs.sqlite3-wal",
  ".pacific/env",
  ".agents/resume"
];

export const DEFAULT_PLAYBOOK_JSON = `${JSON.stringify({ paths: DEFAULT_PLAYBOOK_PATHS }, null, 2)}\n`;

export const REPAIR_ENGINE_SCRIPT = `#!/bin/sh
# Pacific Cloud: put back a missing pacific-engine (edge/src/cloud/install-script.ts).
home="\${PACIFIC_CLOUD_HOME:-$HOME}"
cur="$home/.pacific/app/current"
# A \`current\` naming no installed version (a machine restored from a snapshot
# got back the link from before an update that had removed its version):
# pointed at the newest version installed, or the unit can't start at all.
if [ ! -x "$cur/pacific" ]; then
  best="$(ls -1 "$home/.pacific/app" 2>/dev/null | grep -E '^[0-9]+[.][0-9]+[.][0-9]+' | sort -V |
    while read -r v; do [ -x "$home/.pacific/app/$v/pacific" ] && echo "$v"; done | tail -n 1)"
  [ -n "$best" ] && ln -sfn "$home/.pacific/app/$best" "$cur" &&
    echo "pacific cloud: current named a missing version; now $best"
fi
[ -x "$cur/pacific" ] || exit 0
[ -f "$cur/pacific-engine" ] && exit 0
dest="$(readlink -f "$cur")" || exit 0
ver="$(basename "$dest")"
case "$ver" in
  "" | *[!A-Za-z0-9._+-]*) exit 0 ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=x86_64 ;;
  aarch64 | arm64) arch=aarch64 ;;
  *) exit 0 ;;
esac
[ -n "\${PACIFIC_EDGE_URL:-}" ] || exit 0
tmp="$(mktemp -d "$home/.pacific/.repair.XXXXXX")" || exit 0
trap 'rm -rf "$tmp"' EXIT
curl -fsSL --retry 3 --connect-timeout 15 --speed-limit 1048576 --speed-time 15 \\
  -o "$tmp/pacific.tar.gz" "$PACIFIC_EDGE_URL/releases/pacific-$ver-linux-$arch.tar.gz" || exit 0
tar -xzf "$tmp/pacific.tar.gz" -C "$tmp" "pacific-$ver-linux-$arch/pacific-engine" || exit 0
chmod 755 "$tmp/pacific-$ver-linux-$arch/pacific-engine"
mv -f "$tmp/pacific-$ver-linux-$arch/pacific-engine" "$dest/pacific-engine"
echo "pacific cloud: put back pacific-engine for $ver"
`;

export const ENSURE_REPAIR =
  `{ h="\${PACIFIC_CLOUD_HOME:-$HOME}"; r="$h/.pacific/repair-engine"; ` +
  `dd="\${PACIFIC_CLOUD_UNIT_DIR:-/etc/systemd/system}/${CLOUD_UNIT_NAME}.d"; c=0; ` +
  `t="$(mktemp)" && printf %s '${btoa(REPAIR_ENGINE_SCRIPT)}' | base64 -d >"$t" && ` +
  `{ cmp -s "$t" "$r" || install -m 0700 "$t" "$r"; } && ` +
  `printf '[Service]\\nExecStartPre=-%s\\n' "$r" >"$t" && ` +
  `{ cmp -s "$t" "$dd/repair-engine.conf" || { sudo mkdir -p "$dd" && sudo install -m 0644 "$t" "$dd/repair-engine.conf" && c=1; }; } && ` +
  `printf '[Service]\\nOOMPolicy=continue\\n' >"$t" && ` +
  `{ cmp -s "$t" "$dd/oom-policy.conf" || { sudo mkdir -p "$dd" && sudo install -m 0644 "$t" "$dd/oom-policy.conf" && c=1; }; } && ` +
  `{ [ "$c" = 0 ] || sudo systemctl daemon-reload; }; ` +
  `rm -f "$t"; } >/dev/null 2>&1 || true`;

export const SCRUB_TARGETS: readonly string[] = [
  '"$HOME/.pacific/env"',
  '"$HOME/.pacific/runner-key"',
  '"$HOME/.pacific/runner.json"',
  '"$HOME/.pacific/cloud-session.json"',
  '"$HOME/.pacific/cloud"',
  '"$HOME/.pacific/logs/setup.log"',
  '"$HOME/.gitconfig"',
  '"$HOME/.git-credentials"',
  '"$HOME/.netrc"',
  '"$HOME/.config/gh/hosts.yml"',
  '"$HOME/.config/gcloud"',
  '"$HOME/.aws/credentials"',
  '"$HOME/.azure"',
  '"$HOME/.kube/config"',
  '"$HOME/.gnupg"',
  '"$HOME/.npmrc"',
  '"$HOME/.pypirc"',
  '"$HOME/.docker/config.json"',
  '"$HOME/.claude.json"',
  '"$HOME/.claude/.credentials.json"',
  '"$HOME/.codex/auth.json"',
  '"$HOME/.bash_history"',
  '"$HOME/.zsh_history"',
  '"$HOME/.local/share/keyrings"'
];

export const SCRUB_GLOBS: readonly string[] = [
  '"$HOME"/.pacific/docs.sqlite*',
  '"$HOME"/.pacific/logs/*',
  '"$HOME"/.config/git/*',
  '"$HOME"/.ssh/*',
  '/tmp/.pacific-*',
  '/tmp/*token*',
  '/var/tmp/*token*'
];

export const FORK_SCRUB_EXTRA_TARGETS: readonly string[] = [
  '"$HOME/.pacific/.fork-pending-scrub"',
  '"$HOME/.pacific/handoff-applied"',
  '"$HOME/.pacific/snapshot-booted"'
];

export const CLOUD_SERVICE_UNIT = `[Unit]
Description=Pacific Cloud engine
StartLimitIntervalSec=0

[Service]
User=$run_user
WorkingDirectory=$home
Environment=HOME=$home
EnvironmentFile=$data/env
ExecStartPre=+/bin/sh -c 'tok="\\\${PACIFIC_FORK_PENDING_SCRUB:-}"; [ -n "\\$tok" ] || tok="\\$(tr "\\\\\\\\0" "\\\\\\\\n" </proc/1/environ 2>/dev/null | sed -n "s/^PACIFIC_FORK_PENDING_SCRUB=//p" | head -n 1)"; if [ -n "\\$tok" ] && [ "\\$(cat $unit_dir/${FORK_SCRUB_MARKER_NAME} 2>/dev/null || true)" != "\\$tok" ]; then exit 78; fi'
ExecStart=$app/current/pacific headless
Restart=always
RestartSec=1
RestartPreventExitStatus=78
# A program an agent runs that the kernel kills for memory dies alone: the
# engine (and every thread on the machine) carries on. systemd's default stops
# the whole unit, so one runaway build or test restarted the engine.
OOMPolicy=continue
`;

export const CLOUD_INSTALL_SCRIPT = `#!/bin/sh
# Pacific Cloud engine installer (edge/src/cloud/install-script.ts).
# POSIX sh, idempotent, provider-neutral.
set -eu

: "\${PACIFIC_RUNNER_ENROLL:?PACIFIC_RUNNER_ENROLL is required}"
: "\${PACIFIC_EDGE_URL:?PACIFIC_EDGE_URL is required}"

run_user="$(id -un)"
home="\${PACIFIC_CLOUD_HOME:-$HOME}"
unit_dir="\${PACIFIC_CLOUD_UNIT_DIR:-/etc/systemd/system}"
data="$home/.pacific"
app="$data/app"
unit="$unit_dir/${CLOUD_UNIT_NAME}"

# Everything this script writes is private to the sandbox user.
umask 077
mkdir -p "$app"

# One installer at a time: a retried step may overlap a still-running one.
exec 9>"$data/.cloud-install.lock"
flock 9

case "$(uname -m)" in
  x86_64 | amd64) arch=x86_64 ;;
  aarch64 | arm64) arch=aarch64 ;;
  *) echo "pacific cloud install: unsupported architecture $(uname -m)" >&2; exit 1 ;;
esac

# (No pipefail in POSIX sh: a failed fetch yields an empty version, refused below.)
ver="$(curl -fsSL --retry 3 --max-time 30 "$PACIFIC_EDGE_URL/releases/latest.txt" | tr -d '[:space:]')"
case "$ver" in
  "" | *[!A-Za-z0-9._+-]*) echo "pacific cloud install: bad release version '$ver'" >&2; exit 1 ;;
esac

restart=0
dest="$app/$ver"
# (Whole, its pacific-engine too: \`pacific headless\` runs it, and installs
# made before 2026-11-15 left it out.)
if [ -x "$dest/pacific" ] && [ -f "$dest/pacific-engine" ]; then
  echo "pacific $ver already installed"
else
  tmp="$(mktemp -d "$data/.download.XXXXXX")"
  trap 'rm -rf "$tmp"' EXIT
  # A stalled connection is dropped and redialed (curl retries the timeout):
  # without a floor one bad connection trickled for good, holding the lock
  # every retried install then queued behind.
  curl -fsSL --retry 3 --connect-timeout 15 --speed-limit 1048576 --speed-time 15 \\
    -o "$tmp/pacific.tar.gz" "$PACIFIC_EDGE_URL/releases/pacific-$ver-linux-$arch.tar.gz"
  mkdir "$tmp/unpacked"
  tar -xzf "$tmp/pacific.tar.gz" -C "$tmp/unpacked" --strip-components=1
  # Probe before switching: a binary that cannot start must not replace one that can.
  "$tmp/unpacked/pacific" --version >/dev/null
  # (pacific-engine stays: \`pacific headless\` runs it. Without it the unit
  # exits at once and the machine never enrolls.)
  rm -rf "$dest"
  mv "$tmp/unpacked" "$dest"
fi
if [ "$(readlink "$app/current" 2>/dev/null || true)" != "$dest" ]; then
  ln -sfn "$dest" "$app/current"
  restart=1
fi

# EnvironmentFile for the unit (0600: it holds the one-time enrollment
# code): the session's identity and project, exactly as provisioned.
put() { if [ -n "$2" ]; then printf '%s=%s\\n' "$1" "$2"; fi; }
env_new="$(mktemp "$data/.env.XXXXXX")"
{
  put PACIFIC_RUNNER_ENROLL "$PACIFIC_RUNNER_ENROLL"
  put PACIFIC_EDGE_URL "$PACIFIC_EDGE_URL"
  printf 'PACIFIC_DEVICE_NAME="%s"\\n' "\${PACIFIC_DEVICE_NAME:-Cloud session}"
  put PACIFIC_DEVICE_PLATFORM "\${PACIFIC_DEVICE_PLATFORM:-cloud}"
  put PACIFIC_CLOUD_ACCOUNT "\${PACIFIC_CLOUD_ACCOUNT:-}"
  put PACIFIC_CLOUD_CHAT "\${PACIFIC_CLOUD_CHAT:-}"
  put PACIFIC_CLOUD_REPO "\${PACIFIC_CLOUD_REPO:-}"
  put PACIFIC_CLOUD_PATH "\${PACIFIC_CLOUD_PATH:-}"
  put PACIFIC_CLOUD_BRANCH "\${PACIFIC_CLOUD_BRANCH:-}"
  put PACIFIC_CLOUD_SNAPSHOT_SHA "\${PACIFIC_CLOUD_SNAPSHOT_SHA:-}"
  put PACIFIC_CLOUD_HANDOFF_EPOCH "\${PACIFIC_CLOUD_HANDOFF_EPOCH:-}"
  put PACIFIC_AUTO_UPDATE 1
  put HOME "$home"
} >"$env_new"
chmod 600 "$env_new"
if cmp -s "$env_new" "$data/env"; then
  rm -f "$env_new"
else
  mv -f "$env_new" "$data/env"
  restart=1
fi

unit_new="$(mktemp "$data/.unit.XXXXXX")"
cat >"$unit_new" <<UNIT
${CLOUD_SERVICE_UNIT}UNIT
if sudo cmp -s "$unit_new" "$unit"; then
  rm -f "$unit_new"
else
  sudo install -m 0644 "$unit_new" "$unit"
  rm -f "$unit_new"
  restart=1
fi

boot_new="$(mktemp "$data/.unit.XXXXXX")"
cat >"$boot_new" <<'UNIT'
${CLOUD_BOOT_UNIT}UNIT
if sudo cmp -s "$boot_new" "$unit_dir/${CLOUD_BOOT_UNIT_NAME}"; then
  rm -f "$boot_new"
else
  sudo install -m 0644 "$boot_new" "$unit_dir/${CLOUD_BOOT_UNIT_NAME}"
  rm -f "$boot_new"
fi

# Boat-native snapshot speed: ignore rebuildable caches (preserving user lines
# outside the managed markers), park cleanly on provider auto-stop, and seed
# the hydration playbook without overwriting it.
${BOATIGNORE_MERGE_COMMAND('"$home/.boatignore"')}

mkdir -p "$home/.boat"
ps_new="$(mktemp "$data/.pre-stop.XXXXXX")"
printf %s '${btoa(BOAT_PRE_STOP_SCRIPT)}' | base64 -d >"$ps_new"
if cmp -s "$ps_new" "$home/.boat/pre-stop"; then
  rm -f "$ps_new"
else
  install -m 0755 "$ps_new" "$home/.boat/pre-stop"
  rm -f "$ps_new"
fi

if [ ! -f "$home/.ascii/playbook.json" ]; then
  mkdir -p "$home/.ascii"
  printf %s '${btoa(DEFAULT_PLAYBOOK_JSON)}' | base64 -d >"$home/.ascii/playbook.json"
  chmod 0644 "$home/.ascii/playbook.json"
fi

rm -f "$data/.fork-pending-scrub"
fork_tok="\${PACIFIC_FORK_PENDING_SCRUB:-}"
if [ -z "$fork_tok" ]; then
  fork_tok="$(sudo sh -c 'tr "\\0" "\\n" </proc/1/environ 2>/dev/null | sed -n "s/^PACIFIC_FORK_PENDING_SCRUB=//p" | head -n 1' 2>/dev/null || true)"
fi
if [ -n "$fork_tok" ]; then
  fork_tmp="$(mktemp "$data/.fork-scrub.XXXXXX")"
  printf '%s\\n' "$fork_tok" >"$fork_tmp"
  sudo install -m 0644 "$fork_tmp" "$unit_dir/${FORK_SCRUB_MARKER_NAME}"
  rm -f "$fork_tmp"
fi
# A pacific-engine an update leaves out is put back before each start.
${ENSURE_REPAIR}
sudo systemctl daemon-reload
sudo systemctl disable ${CLOUD_UNIT_NAME} 2>/dev/null || true
sudo systemctl enable ${CLOUD_BOOT_UNIT_NAME} >/dev/null
sudo systemctl start ${CLOUD_BOOT_UNIT_NAME}
if [ "$restart" = 1 ]; then
  sudo systemctl restart ${CLOUD_UNIT_NAME}
else
  sudo systemctl start ${CLOUD_UNIT_NAME}
fi
echo "pacific cloud: $ver ready"
`;

const ENROLL_RE = /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/;
const ORIGIN_RE = /^https?:\/\/[A-Za-z0-9.-]+(:\d{1,5})?$/;
const ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
const REPO_RE = /^https:\/\/[A-Za-z0-9.-]+(\/[A-Za-z0-9._-]+)+$/;
const GITHUB_SNAPSHOT_REPO_RE = /^https:\/\/github\.com\/[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}(?:\.git)?$/;
const FULL_NAME_RE = /^[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}$/;
const PATH_RE = /^\/[A-Za-z0-9._\/-]{1,255}$/;
const BRANCH_RE = /^[A-Za-z0-9._\/-]{1,200}$/;
const SHA_RE = /^[A-Fa-f0-9]{7,64}$/;
const EPOCH_RE = /^[0-9]{1,20}$/;

const isIpOrLocalhost = (hostname: string): boolean => {
  const host = hostname.toLowerCase().replace(/^\[|\]$/g, "");
  if (host === "localhost" || host.endsWith(".localhost") || host.endsWith(".local")) return true;
  if (/^\d+$/.test(host)) return true; // decimal IP literal
  if (/^0x[0-9a-f]+$/i.test(host)) return true; // hex IP literal
  if (host.includes(":")) return true; // IPv6 literal
  if (/^\d{1,3}(?:\.\d{1,3}){3}$/.test(host)) return true; // IPv4 literal
  return false;
};

export const isEdgeOrigin = (value: string): boolean => ORIGIN_RE.test(value);
export const isRepoUrl = (value: string): boolean => REPO_RE.test(value) && !value.includes("..");
export const isSnapshotRepoUrl = (value: string): boolean => {
  if (!GITHUB_SNAPSHOT_REPO_RE.test(value) || value.includes("..")) return false;
  try {
    const parsed = new URL(value);
    if (parsed.protocol !== "https:" || parsed.username || parsed.password || parsed.port) return false;
    if (parsed.hostname.toLowerCase() !== "github.com" || isIpOrLocalhost(parsed.hostname)) return false;
    const parts = parsed.pathname.split("/").filter(Boolean);
    if (parts.length !== 2) return false;
    return !parts.some((p) => p === "." || p === ".." || p.toLowerCase() === ".git");
  } catch {
    return false;
  }
};
export const validateSnapshotRepo = (repoFullName: string, cloneUrl: string): string | undefined => {
  const parts = repoFullName.split("/");
  if (
    !FULL_NAME_RE.test(repoFullName) ||
    parts.length !== 2 ||
    parts.some((part) => part === "." || part === ".." || part.toLowerCase() === ".git")
  ) {
    return "Malformed repository name.";
  }
  if (!isSnapshotRepoUrl(cloneUrl)) return "Snapshot cloneUrl must be https://github.com/<owner>/<repo>(.git)?.";
  try {
    const parsed = new URL(cloneUrl);
    const normalized = parsed.pathname.replace(/^\/+/, "").replace(/\.git$/i, "");
    if (normalized.toLowerCase() !== repoFullName.toLowerCase()) {
      return "Snapshot cloneUrl must match repoFullName.";
    }
  } catch {
    return "Snapshot cloneUrl must be https://github.com/<owner>/<repo>(.git)?.";
  }
  return undefined;
};
export const isCheckoutPath = (value: string): boolean => PATH_RE.test(value) && !value.split("/").includes("..");
export const isBranch = (value: string): boolean =>
  BRANCH_RE.test(value) &&
  !value.includes("..") &&
  !value.includes("//") &&
  !value.startsWith("-") &&
  !value.startsWith("/") &&
  !value.endsWith("/") &&
  !value.endsWith(".lock");
export const isSnapshotSha = (value: string): boolean => SHA_RE.test(value);
export const isHandoffEpoch = (value: string): boolean => EPOCH_RE.test(value);

export interface SessionEnv {
  readonly PACIFIC_RUNNER_ENROLL: string;
  readonly PACIFIC_EDGE_URL: string;
  readonly PACIFIC_DEVICE_NAME: string;
  readonly PACIFIC_DEVICE_PLATFORM: string;
  readonly PACIFIC_CLOUD_ACCOUNT: string;
  readonly PACIFIC_CLOUD_CHAT: string;
  readonly PACIFIC_CLOUD_REPO: string;
  readonly PACIFIC_CLOUD_PATH: string;
  readonly PACIFIC_CLOUD_BRANCH: string;
  readonly PACIFIC_CLOUD_SNAPSHOT_SHA?: string;
  readonly PACIFIC_CLOUD_HANDOFF_EPOCH?: string;
}

const REQUIRED_CHECKS: Record<
  Exclude<keyof SessionEnv, "PACIFIC_CLOUD_SNAPSHOT_SHA" | "PACIFIC_CLOUD_HANDOFF_EPOCH">,
  (v: string) => boolean
> = {
  PACIFIC_RUNNER_ENROLL: (v) => ENROLL_RE.test(v),
  PACIFIC_EDGE_URL: isEdgeOrigin,
  PACIFIC_DEVICE_NAME: (v) => /^[A-Za-z0-9 ._-]{1,64}$/.test(v),
  PACIFIC_DEVICE_PLATFORM: (v) => ID_RE.test(v),
  PACIFIC_CLOUD_ACCOUNT: (v) => ID_RE.test(v),
  PACIFIC_CLOUD_CHAT: (v) => ID_RE.test(v),
  PACIFIC_CLOUD_REPO: isRepoUrl,
  PACIFIC_CLOUD_PATH: isCheckoutPath,
  PACIFIC_CLOUD_BRANCH: isBranch
};

const OPTIONAL_CHECKS: Record<
  "PACIFIC_CLOUD_SNAPSHOT_SHA" | "PACIFIC_CLOUD_HANDOFF_EPOCH",
  (v: string) => boolean
> = {
  PACIFIC_CLOUD_SNAPSHOT_SHA: isSnapshotSha,
  PACIFIC_CLOUD_HANDOFF_EPOCH: isHandoffEpoch
};

export const installCommand = (env: SessionEnv): string => {
  const assignments = (Object.keys(REQUIRED_CHECKS) as (keyof typeof REQUIRED_CHECKS)[]).map((name) => {
    const value = env[name];
    if (!REQUIRED_CHECKS[name](value)) throw new Error(`bad ${name}`);
    return `${name}='${value}'`;
  });
  for (const name of Object.keys(OPTIONAL_CHECKS) as (keyof typeof OPTIONAL_CHECKS)[]) {
    const value = env[name];
    if (value === undefined || value === "") continue;
    if (!OPTIONAL_CHECKS[name](value)) throw new Error(`bad ${name}`);
    assignments.push(`${name}='${value}'`);
  }
  const script = btoa(CLOUD_INSTALL_SCRIPT);
  return installOnEither(
    `f="$(mktemp)" && printf %s '${script}' | base64 -d >"$f" && ` +
    `{ ${assignments.join(" ")} sh "$f"; rc=$?; rm -f "$f"; exit $rc; }`
  );
};

export const RESTART_ENGINE_COMMAND = restartOnEither(`sudo systemctl restart ${CLOUD_UNIT_NAME}`);

export const START_ENGINE_COMMAND = startOnEither(
  `sudo systemctl start --no-block ${CLOUD_UNIT_NAME} || ` +
  `{ sudo systemctl daemon-reload; sudo systemctl start --no-block ${CLOUD_UNIT_NAME}; }`
);

export const WAKE_OR_START_COMMAND = startOnEither(
  `"$HOME/.pacific/app/current/pacific" wake || ` +
  `sudo systemctl start --no-block ${CLOUD_UNIT_NAME} || ` +
  `{ sudo systemctl daemon-reload; sudo systemctl start --no-block ${CLOUD_UNIT_NAME}; }`
);

export const QUIESCE_ENGINE_COMMAND = quiesceOnEither(`"$HOME/.pacific/app/current/pacific" quiesce`);
export const QUIESCE_PARK_COMMAND =
  `if [ -f "\${PACIFIC_CLOUD_UNIT_DIR:-/etc/systemd/system}/zeron-cloud.service" ]; then "$HOME/.zeron/app/current/zeron" quiesce; else "$HOME/.pacific/app/current/pacific" quiesce --park; fi`;
export const QUIESCE_ABORT_PARK_COMMAND =
  `if [ -f "\${PACIFIC_CLOUD_UNIT_DIR:-/etc/systemd/system}/zeron-cloud.service" ]; then true; else "$HOME/.pacific/app/current/pacific" wake --abort-sleep; fi`;
export const QUIESCE_BUSY_EXIT = 75;

export const STOP_ENGINE_COMMAND = stopOnEither(
  `sudo systemctl stop ${CLOUD_UNIT_NAME}`
);
