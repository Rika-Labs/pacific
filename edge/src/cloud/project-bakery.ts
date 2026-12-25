import { DurableObject, WorkflowEntrypoint, type WorkflowEvent, type WorkflowStep } from "cloudflare:workers";
import { NonRetryableError } from "cloudflare:workflows";
import type { Env } from "../env";
import type { CloudResult } from "./cloud-account";
import { cloudIndexStub } from "./cloud-index";
import {
  BOATIGNORE_MERGE_COMMAND,
  DEFAULT_PLAYBOOK_JSON,
  SCRUB_GLOBS,
  SCRUB_TARGETS,
  isBranch,
  isSnapshotRepoUrl,
  toBase64Utf8,
  validateSnapshotRepo
} from "./install-script";
import { parseMachine, parseTemplate, projectBakeryName } from "./policy";
import { activeProviderName, sandboxProvider, type ProviderEnv } from "./providers";
import { SandboxError, classifyFailure, type SandboxMachine, type SandboxProvider, type SandboxState } from "./sandbox-provider";

export type ProjectSnapshotStatus = "ready" | "building" | "failed" | "stale" | "deleting";

export interface ProjectSnapshotRecord {
  readonly repoFullName: string;
  readonly baseBranch: string;
  readonly snapshotName: string;
  readonly buildGen: number;
  readonly bakedSha?: string;
  readonly setupHash?: string;
  readonly baseTemplate?: string;
  readonly status: ProjectSnapshotStatus;
  readonly builtAt?: number;
  readonly lastUsedAt?: number;
  readonly lastError?: string;
  readonly buildLogTail?: string;
  readonly lastBuildAttemptAt?: number;
}

export interface SnapshotBuildRequest {
  readonly orgId: string;
  readonly userId: string;
  readonly repoFullName: string;
  readonly cloneUrl: string;
  readonly baseBranch: string;
  readonly force?: boolean;
  readonly machine?: SandboxMachine;
}

export interface SnapshotBuildParams {
  readonly orgId: string;
  readonly userId: string;
  readonly repoFullName: string;
  readonly cloneUrl: string;
  readonly baseBranch: string;
  readonly snapshotName: string;
  readonly targetSnapshotName: string;
  readonly buildGen: number;
  readonly baseTemplate?: string;
  readonly reuseFrom?: string;
  readonly provider: string;
  readonly machine: SandboxMachine;
}

export const BUILD_RATE_LIMIT_MS = 60 * 60_000;
export const REUSE_WINDOW_MS = 72 * 60 * 60_000;
export const UNUSED_SNAPSHOT_GC_MS = 14 * 24 * 60 * 60_000;
export const STALE_BUILDING_MS = 45 * 60_000;
export const RETIRED_SNAPSHOT_GRACE_MS = 15 * 60_000;
const BUILD_TTL_SECONDS = 30 * 60;
const SETUP_TIMEOUT_SECONDS = 20 * 60;

export { projectBakeryName, isSnapshotRepoUrl, validateSnapshotRepo };

export const projectBakeryStub = (env: Pick<Env, "PROJECT_BAKERY">, orgId: string, userId: string) =>
  env.PROJECT_BAKERY
    ? env.PROJECT_BAKERY.get(env.PROJECT_BAKERY.idFromName(projectBakeryName(orgId, userId)))
    : undefined;

export const projectSnapshotName = async (
  orgId: string,
  userId: string,
  repoFullName: string,
  baseBranch: string
): Promise<string> => {
  const bytes = new TextEncoder().encode(`${orgId}:${userId}:${repoFullName}:${baseBranch}`);
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  const hex = [...digest].map((b) => b.toString(16).padStart(2, "0")).join("");
  return `pproj-${hex.slice(0, 16)}`;
};

export const redactSecrets = (text: string, literalSecret?: string): string => {
  let out = text;
  if (literalSecret && literalSecret.length > 0) {
    out = out.split(literalSecret).join("[REDACTED_TOKEN]");
  }
  return out
    .replace(/\bgh[pousr]_[A-Za-z0-9_]+/g, "[REDACTED_GH_TOKEN]")
    .replace(/\bgithub_pat_[A-Za-z0-9_]+/g, "[REDACTED_GH_TOKEN]")
    .replace(/x-access-token:[^@\s"']+/gi, "x-access-token:[REDACTED]")
    .replace(/\bsk-[A-Za-z0-9_-]+/g, "[REDACTED_KEY]")
    .replace(/\bAKIA[0-9A-Z]{16}\b/g, "[REDACTED_AWS_KEY]")
    .replace(/\bAIza[0-9A-Za-z_-]{35}\b/g, "[REDACTED_GCP_KEY]")
    .replace(/Bearer\s+[^\s]+/gi, "Bearer [REDACTED]")
    .replace(/Basic\s+[A-Za-z0-9+/=]{12,}/gi, "Basic [REDACTED]");
};

const tail = (text: string, literalSecret?: string): string => {
  const cleaned = literalSecret && literalSecret.length > 0 ? text.split(literalSecret).join("[REDACTED_TOKEN]") : text;
  return redactSecrets(cleaned.trim().split("\n").slice(-15).join("\n").slice(-1000));
};

const rowToRecord = (row: Record<string, SqlStorageValue>): ProjectSnapshotRecord => ({
  repoFullName: row.repo_full_name as string,
  baseBranch: row.base_branch as string,
  snapshotName: row.snapshot_name as string,
  buildGen: Number(row.build_gen ?? 0),
  ...(row.baked_sha === null || row.baked_sha === undefined ? {} : { bakedSha: row.baked_sha as string }),
  ...(row.setup_hash === null || row.setup_hash === undefined ? {} : { setupHash: row.setup_hash as string }),
  ...(row.base_template === null || row.base_template === undefined ? {} : { baseTemplate: row.base_template as string }),
  status: row.status as ProjectSnapshotStatus,
  ...(row.built_at === null || row.built_at === undefined ? {} : { builtAt: row.built_at as number }),
  ...(row.last_used_at === null || row.last_used_at === undefined ? {} : { lastUsedAt: row.last_used_at as number }),
  ...(row.last_error === null || row.last_error === undefined ? {} : { lastError: row.last_error as string }),
  ...(row.build_log_tail === null || row.build_log_tail === undefined ? {} : { buildLogTail: row.build_log_tail as string }),
  ...(row.last_build_attempt_at === null || row.last_build_attempt_at === undefined
    ? {}
    : { lastBuildAttemptAt: row.last_build_attempt_at as number })
});

const validateRepo = (repoFullName: string, cloneUrl: string, baseBranch: string): string | undefined => {
  const repoErr = validateSnapshotRepo(repoFullName, cloneUrl);
  if (repoErr) return repoErr;
  if (!isBranch(baseBranch)) return "Malformed base branch.";
  return undefined;
};

const wrapShreddedScript = (script: string): string =>
  `f="$(mktemp)" && trap 'rm -f "$f"' EXIT && printf %s '${toBase64Utf8(script)}' | base64 -d >"$f" && { sh "$f"; rc=$?; if command -v shred >/dev/null 2>&1; then shred -u "$f" 2>/dev/null || rm -f "$f"; else rm -f "$f"; fi; exit $rc; }`;

export const buildFetchRepoCommand = (input: {
  readonly cloneUrl: string;
  readonly baseBranch: string;
  readonly repoDir: string;
  readonly cloneToken?: string;
}): string => {
  const tokenBlock = input.cloneToken
    ? [
        `umask 077`,
        `tok_file="$(mktemp /tmp/.pacific-clone-token-XXXXXX)"`,
        `chmod 600 "$tok_file"`,
        `printf %s '${toBase64Utf8(input.cloneToken)}' | base64 -d >"$tok_file"`,
        `helper="$(mktemp /tmp/.pacific-askpass-XXXXXX)"`,
        `chmod 600 "$helper"`,
        `printf '#!/bin/sh\\ncat %s\\n' "$tok_file" >"$helper"`,
        `chmod 700 "$helper"`,
        `export GIT_TERMINAL_PROMPT=0 GIT_ASKPASS="$helper"`,
        `cleanup_tok() {`,
        `  for _p in "$tok_file" "$helper"; do`,
        `    [ -e "$_p" ] || continue`,
        `    if command -v shred >/dev/null 2>&1; then shred -u "$_p" 2>/dev/null || rm -f "$_p"; else rm -f "$_p"; fi`,
        `  done`,
        `}`,
        `trap cleanup_tok EXIT`
      ].join("\n")
    : [`export GIT_TERMINAL_PROMPT=0`, `cleanup_tok() { :; }`].join("\n");

  const script = `#!/bin/sh
set -eu
${tokenBlock}
# Remove any global git config carried over from a reused snapshot so it cannot poison this build.
rm -rf "$HOME/.gitconfig" "$HOME/.config/git"
git_safe() {
  GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_ATTR_NOSYSTEM=1 git \\
    -c core.hooksPath=/dev/null \\
    -c core.fsmonitor=false \\
    -c core.sshCommand=/bin/false \\
    -c protocol.ext.allow=never \\
    -c credential.helper= \\
    -c http.extraHeader= \\
    "$@"
}
repo_dir="$HOME/${input.repoDir}"
mkdir -p "$(dirname "$repo_dir")"
if [ -d "$repo_dir/.git" ]; then
  # Neutralize any .git/config, commondir, worktree config, hooks, or attributes from a reused snapshot BEFORE using a live clone token.
  rm -rf "$repo_dir/.git/config" "$repo_dir/.git/config.worktree" "$repo_dir/.git/commondir" "$repo_dir/.git/hooks" "$repo_dir/.git/info/attributes"
  mkdir -p "$repo_dir/.git/hooks" "$repo_dir/.git/info"
  printf '[core]\\n\\trepositoryformatversion = 0\\n\\tfilemode = true\\n\\tbare = false\\n' >"$repo_dir/.git/config"
  cd "$repo_dir"
  git_safe remote add origin '${input.cloneUrl}'
  git_safe fetch origin '${input.baseBranch}' --depth=1
  git_safe checkout -B '${input.baseBranch}' FETCH_HEAD
  git_safe clean -fd
else
  git_safe clone --depth=1 --branch '${input.baseBranch}' '${input.cloneUrl}' "$repo_dir"
  cd "$repo_dir"
fi
# Always destroy the short-lived clone token before returning.
cleanup_tok
unset GIT_ASKPASS
head_sha="$(git_safe rev-parse HEAD)"
printf 'PACIFIC_HEAD_SHA=%s\\n' "$head_sha"
`;
  return wrapShreddedScript(script);
};

export const buildRunSetupCommand = (input: {
  readonly repoDir: string;
}): string => {
  const script = `#!/bin/sh
set -eu
repo_dir="$HOME/${input.repoDir}"
cd "$repo_dir"
setup_hash=""
if [ -x ".agents/setup" ]; then
  if command -v sha256sum >/dev/null 2>&1; then
    setup_hash="$(sha256sum .agents/setup | awk '{print $1}')"
  else
    setup_hash="$(shasum -a 256 .agents/setup | awk '{print $1}')"
  fi
  before_path="$(bash -lc 'printf %s "$PATH"' 2>/dev/null || printf %s "$PATH")"
  mkdir -p "$HOME/.pacific/logs"
  set +e
  if command -v setsid >/dev/null 2>&1; then
    PACIFIC_CLOUD=1 PACIFIC_CLOUD_PREWARM=1 setsid .agents/setup >"$HOME/.pacific/logs/setup.log" 2>&1 &
  else
    PACIFIC_CLOUD=1 PACIFIC_CLOUD_PREWARM=1 .agents/setup >"$HOME/.pacific/logs/setup.log" 2>&1 &
  fi
  pgid=$!
  elapsed=0
  rc=0
  timed_out=0
  while kill -0 "$pgid" 2>/dev/null; do
    if [ "$elapsed" -ge ${SETUP_TIMEOUT_SECONDS} ]; then
      timed_out=1
      break
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done
  if [ "$timed_out" -eq 1 ]; then
    kill -TERM -"$pgid" 2>/dev/null || kill -TERM "$pgid" 2>/dev/null || true
    sleep 1
    kill -KILL -"$pgid" 2>/dev/null || kill -KILL "$pgid" 2>/dev/null || true
    wait "$pgid" 2>/dev/null || true
    rc=124
  else
    wait "$pgid" || rc=$?
    # Terminate any stray non-systemd processes left in .agents/setup's process group.
    kill -TERM -"$pgid" 2>/dev/null || true
    sleep 1
    kill -KILL -"$pgid" 2>/dev/null || true
  fi
  set -e
  if [ "$rc" -ne 0 ]; then
    tail -n 30 "$HOME/.pacific/logs/setup.log" >&2 || true
    echo "PACIFIC_SETUP_FAILED=$rc" >&2
    exit "$rc"
  fi
  after_path="$(bash -lc 'printf %s "$PATH"' 2>/dev/null || printf %s "$PATH")"
  if [ "$after_path" != "$before_path" ]; then
    extra="$(printf '%s\\n' "$after_path" | tr ':' '\\n' | while IFS= read -r d; do
      [ -z "$d" ] && continue
      case "$d" in /*) ;; *) continue ;; esac
      case "$d" in *[!A-Za-z0-9._/@+-]*) continue ;; esac
      case ":$before_path:" in *":$d:"*) ;; *) printf '%s:' "$d" ;; esac
    done | sed 's/:$//')"
    if [ -n "$extra" ]; then
      printf "export PATH='%s':\\$PATH\\n" "$extra" | sudo tee /etc/profile.d/pacific-agents-path.sh >/dev/null
      sudo chmod 0644 /etc/profile.d/pacific-agents-path.sh
    fi
  fi
elif [ -f ".agents/setup" ]; then
  echo "PACIFIC_SETUP_WARNING=.agents/setup exists but is not executable" >&2
fi
printf 'PACIFIC_SETUP_HASH=%s\\n' "$setup_hash"
`;
  return wrapShreddedScript(script);
};

const SCRUB_TARGETS_STR = SCRUB_TARGETS.join(" ");
const SCRUB_GLOBS_STR = SCRUB_GLOBS.join(" ");

export const GIT_SECRET_PATTERN =
  "x-access-token|ghs_|ghp_|github_pat_|Authorization:|Bearer |Basic |insteadOf|credential\\..*helper|credential\\.helper|hooksPath|fsmonitor|sshCommand|extraHeader|include\\.|includeIf\\.|filter\\.|alias\\.|gitProxy|http\\..*proxy|sslVerify|askPass|diff\\.external|://[^/[:space:]]+:[^@[:space:]]+@";

export const SECRET_SCRUB_AND_VERIFY_COMMAND = [
  `set -eu`,
  `scrub_file() {`,
  `  p="$1"`,
  `  if [ -e "$p" ] || [ -L "$p" ]; then`,
  `    if [ -f "$p" ] && [ ! -L "$p" ] && command -v shred >/dev/null 2>&1; then shred -u -f "$p" 2>/dev/null || rm -f "$p";`,
  `    else rm -rf "$p"; fi`,
  `  fi`,
  `}`,
  `for f in ${SCRUB_TARGETS_STR}; do`,
  `  scrub_file "$f"`,
  `done`,
  `for f in ${SCRUB_GLOBS_STR}; do`,
  `  if [ -e "$f" ] || [ -L "$f" ]; then scrub_file "$f"; fi`,
  `done`,
  `for f in ${SCRUB_TARGETS_STR}; do`,
  `  if [ -e "$f" ] || [ -L "$f" ]; then echo "SCRUB_FAILED: $f still exists" >&2; exit 1; fi`,
  `done`,
  `for f in ${SCRUB_GLOBS_STR}; do`,
  `  if [ -e "$f" ] || [ -L "$f" ]; then echo "SCRUB_FAILED: $f still exists" >&2; exit 1; fi`,
  `done`,
  `GIT_SECRET_RE='${GIT_SECRET_PATTERN}'`,
  `bad_git="$(find "$HOME" -name config -path '*/.git/config' 2>/dev/null | while IFS= read -r cfg; do`,
  `  if [ ! -r "$cfg" ]; then printf '%s (unreadable)\\n' "$cfg"; continue; fi`,
  `  if grep -Eiq "$GIT_SECRET_RE" "$cfg" 2>/dev/null; then printf '%s\\n' "$cfg"; continue; fi`,
  `  cfg_list="$(git config --file "$cfg" --list 2>/dev/null)" || { printf '%s (git config failed)\\n' "$cfg"; continue; }`,
  `  if printf '%s\\n' "$cfg_list" | grep -Eiq "$GIT_SECRET_RE"; then printf '%s\\n' "$cfg"; fi`,
  `done)"`,
  `if [ -n "$bad_git" ]; then`,
  `  echo "SCRUB_FAILED: git config contains secret or unsafe directive: $bad_git" >&2; exit 1`,
  `fi`,
  `bad_commondir="$(find "$HOME" \\( -path '*/.git/commondir' -o -path '*/.git/config.worktree' \\) 2>/dev/null || true)"`,
  `if [ -n "$bad_commondir" ]; then`,
  `  echo "SCRUB_FAILED: unsafe git commondir or config.worktree found: $bad_commondir" >&2; exit 1`,
  `fi`,
  `if [ -d ".git" ] && git config --local --list 2>/dev/null | grep -Eiq "$GIT_SECRET_RE"; then`,
  `  echo "SCRUB_FAILED: git local config contains token" >&2; exit 1`,
  `fi`,
  `if git config --global --list 2>/dev/null | grep -Eiq "$GIT_SECRET_RE"; then`,
  `  echo "SCRUB_FAILED: git global config contains token" >&2; exit 1`,
  `fi`,
  `for v in PACIFIC_RUNNER_ENROLL GITHUB_TOKEN GH_TOKEN ANTHROPIC_API_KEY OPENAI_API_KEY; do`,
  `  eval "val=\\\${$v:-}"`,
  `  if [ -n "$val" ]; then echo "SCRUB_FAILED: env $v is set" >&2; exit 1; fi`,
  `done`,
  `echo "SCRUB_VERIFIED=ok"`
].join("\n");

export const PREPARE_SNAPSHOT_METADATA_COMMAND = [
  `set -eu`,
  BOATIGNORE_MERGE_COMMAND('"$HOME/.boatignore"'),
  `if [ ! -f "$HOME/.ascii/playbook.json" ]; then`,
  `  mkdir -p "$HOME/.ascii"`,
  `  printf %s '${toBase64Utf8(DEFAULT_PLAYBOOK_JSON)}' | base64 -d >"$HOME/.ascii/playbook.json"`,
  `  chmod 0644 "$HOME/.ascii/playbook.json"`,
  `fi`
].join("\n");

const parseMarker = (stdout: string, name: string): string | undefined => {
  const m = new RegExp(`^${name}=(.+)$`, "m").exec(stdout);
  return m?.[1]?.trim() || undefined;
};

export class ProjectBakery extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    const sql = ctx.storage.sql;
    sql.exec(`CREATE TABLE IF NOT EXISTS snapshots (
      repo_full_name TEXT NOT NULL,
      base_branch TEXT NOT NULL,
      snapshot_name TEXT NOT NULL,
      build_gen INTEGER NOT NULL DEFAULT 0,
      baked_sha TEXT,
      setup_hash TEXT,
      base_template TEXT,
      status TEXT NOT NULL,
      built_at INTEGER,
      last_used_at INTEGER,
      last_error TEXT,
      build_log_tail TEXT,
      last_build_attempt_at INTEGER,
      PRIMARY KEY (repo_full_name, base_branch)
    )`);
    const cols = [...sql.exec("PRAGMA table_info(snapshots)")].map((r) => r.name as string);
    if (!cols.includes("build_gen")) {
      sql.exec("ALTER TABLE snapshots ADD COLUMN build_gen INTEGER NOT NULL DEFAULT 0");
    }
    sql.exec(`CREATE TABLE IF NOT EXISTS retired_snapshots (
      snapshot_name TEXT PRIMARY KEY,
      delete_after INTEGER NOT NULL
    )`);
    sql.exec(`CREATE TABLE IF NOT EXISTS bakery_meta (
      key TEXT PRIMARY KEY,
      val INTEGER NOT NULL
    )`);
    const maxExisting = Number(
      [...sql.exec("SELECT COALESCE(MAX(build_gen), 0) AS m FROM snapshots")][0]?.m ?? 0
    );
    sql.exec(
      "INSERT INTO bakery_meta (key, val) VALUES ('next_build_gen', ?) ON CONFLICT (key) DO UPDATE SET val = MAX(val, excluded.val)",
      maxExisting
    );
  }

  latest(repoFullName: string, baseBranch: string): ProjectSnapshotRecord | undefined {
    const row = [
      ...this.ctx.storage.sql.exec(
        "SELECT * FROM snapshots WHERE repo_full_name = ? AND base_branch = ?",
        repoFullName,
        baseBranch
      )
    ][0];
    return row ? rowToRecord(row) : undefined;
  }

  claimForProvision(repoFullName: string, baseBranch: string, nowMs = Date.now()): ProjectSnapshotRecord | undefined {
    const row = [
      ...this.ctx.storage.sql.exec(
        `SELECT * FROM snapshots
         WHERE repo_full_name = ? AND base_branch = ?
           AND snapshot_name IS NOT NULL AND baked_sha IS NOT NULL
           AND status IN ('ready', 'building')`,
        repoFullName,
        baseBranch
      )
    ][0];
    if (!row) return undefined;
    this.ctx.storage.sql.exec(
      `UPDATE snapshots SET last_used_at = ?
       WHERE repo_full_name = ? AND base_branch = ?
         AND snapshot_name IS NOT NULL AND baked_sha IS NOT NULL
         AND status IN ('ready', 'building')`,
      nowMs,
      repoFullName,
      baseBranch
    );
    return { ...rowToRecord(row), lastUsedAt: nowMs };
  }

  markUsed(repoFullName: string, baseBranch: string, nowMs = Date.now()): void {
    this.ctx.storage.sql.exec(
      "UPDATE snapshots SET last_used_at = ? WHERE repo_full_name = ? AND base_branch = ?",
      nowMs,
      repoFullName,
      baseBranch
    );
  }

  list(): ProjectSnapshotRecord[] {
    return [
      ...this.ctx.storage.sql.exec("SELECT * FROM snapshots ORDER BY repo_full_name, base_branch")
    ].map(rowToRecord);
  }

  async requestBuild(req: SnapshotBuildRequest, nowMs = Date.now()): Promise<CloudResult<{ snapshot: ProjectSnapshotRecord; started: boolean }>> {
    const invalid = validateRepo(req.repoFullName, req.cloneUrl, req.baseBranch);
    if (invalid) return { ok: false, status: 400, error: "bad_request", message: invalid };

    const providerName = activeProviderName(this.env);
    const provider = sandboxProvider(this.env, providerName);
    if (!provider || !provider.capabilities.savedSnapshots || !provider.saveSnapshot) {
      return { ok: false, status: 503, error: "unavailable", message: "Saved snapshots are not available on this provider." };
    }
    if (!this.env.CLOUD_SNAPSHOT_BUILD) {
      return { ok: false, status: 503, error: "unavailable", message: "Snapshot build workflow is not configured." };
    }

    const existing = this.latest(req.repoFullName, req.baseBranch);
    const isStaleBuilding =
      existing?.status === "building" &&
      (existing.lastBuildAttemptAt === undefined || nowMs - existing.lastBuildAttemptAt >= STALE_BUILDING_MS);
    if (!req.force && !isStaleBuilding && existing?.lastBuildAttemptAt !== undefined && nowMs - existing.lastBuildAttemptAt < BUILD_RATE_LIMIT_MS) {
      return { ok: true, value: { snapshot: existing, started: false } };
    }
    if (!req.force && existing?.status === "building" && !isStaleBuilding) {
      return { ok: true, value: { snapshot: existing, started: false } };
    }
    if (existing?.status === "deleting") {
      return { ok: false, status: 409, error: "conflict", message: "Snapshot is currently being garbage collected; retry shortly." };
    }

    const baseName = await projectSnapshotName(req.orgId, req.userId, req.repoFullName, req.baseBranch);
    const buildGen = this.ctx.storage.transactionSync(() => {
      const row = [
        ...this.ctx.storage.sql.exec("SELECT val FROM bakery_meta WHERE key = 'next_build_gen'")
      ][0];
      const current = Number(row?.val ?? 0);
      const next = Math.max(current, existing?.buildGen ?? 0) + 1;
      this.ctx.storage.sql.exec(
        "INSERT INTO bakery_meta (key, val) VALUES ('next_build_gen', ?) ON CONFLICT (key) DO UPDATE SET val = excluded.val",
        next
      );
      return next;
    });
    const targetSnapshotName = `${baseName}-g${buildGen}`;
    const storedSnapshotName = existing?.bakedSha ? existing.snapshotName : targetSnapshotName;
    const baseTemplate = parseTemplate(this.env.CLOUD_TEMPLATE);
    const canReuse =
      (existing?.status === "ready" || Boolean(existing?.bakedSha)) &&
      existing?.builtAt !== undefined &&
      nowMs - existing.builtAt < REUSE_WINDOW_MS &&
      (existing.baseTemplate ?? null) === (baseTemplate ?? null);
    const reuseFrom = canReuse ? existing!.snapshotName : undefined;
    const machine = req.machine ?? parseMachine(this.env.CLOUD_MACHINE);

    this.ctx.storage.sql.exec(
      `INSERT INTO snapshots (
         repo_full_name, base_branch, snapshot_name, build_gen, baked_sha, setup_hash, base_template,
         status, built_at, last_used_at, last_error, build_log_tail, last_build_attempt_at
       ) VALUES (?, ?, ?, ?, ?, ?, ?, 'building', ?, ?, ?, ?, ?)
       ON CONFLICT (repo_full_name, base_branch) DO UPDATE SET
         build_gen = excluded.build_gen,
         status = 'building',
         last_build_attempt_at = excluded.last_build_attempt_at`,
      req.repoFullName,
      req.baseBranch,
      storedSnapshotName,
      buildGen,
      existing?.bakedSha ?? null,
      existing?.setupHash ?? null,
      existing?.baseTemplate ?? baseTemplate ?? null,
      existing?.builtAt ?? null,
      existing?.lastUsedAt ?? null,
      existing?.lastError ?? null,
      existing?.buildLogTail ?? null,
      nowMs
    );

    const params: SnapshotBuildParams = {
      orgId: req.orgId,
      userId: req.userId,
      repoFullName: req.repoFullName,
      cloneUrl: req.cloneUrl,
      baseBranch: req.baseBranch,
      snapshotName: baseName,
      targetSnapshotName,
      buildGen,
      ...(baseTemplate ? { baseTemplate } : {}),
      ...(reuseFrom ? { reuseFrom } : {}),
      provider: providerName,
      machine
    };

    const instanceId = `snap-${targetSnapshotName}-${crypto.randomUUID()}`.slice(0, 64);
    try {
      await this.env.CLOUD_SNAPSHOT_BUILD.create({ id: instanceId, params });
    } catch (e) {
      this.wfBuildFailed(req.repoFullName, req.baseBranch, buildGen, { error: String(e).slice(0, 300) });
      return { ok: false, status: 503, error: "workflow_failed", message: "Couldn't start snapshot build workflow." };
    }

    return { ok: true, value: { snapshot: this.latest(req.repoFullName, req.baseBranch)!, started: true } };
  }

  wfBuildSucceeded(
    repoFullName: string,
    baseBranch: string,
    buildGen: number,
    info: {
      readonly snapshotName: string;
      readonly bakedSha?: string;
      readonly setupHash?: string;
      readonly baseTemplate?: string;
      readonly builtAt: number;
      readonly buildLogTail?: string;
    }
  ): { readonly applied: boolean; readonly previousSnapshotName?: string } {
    const existing = this.latest(repoFullName, baseBranch);
    if (!existing || existing.buildGen !== buildGen || existing.status === "deleting") {
      return { applied: false };
    }
    const previousSnapshotName = existing.snapshotName !== info.snapshotName ? existing.snapshotName : undefined;
    const updated = this.ctx.storage.sql.exec(
      `UPDATE snapshots SET
         snapshot_name = ?,
         baked_sha = ?,
         setup_hash = ?,
         base_template = ?,
         status = 'ready',
         built_at = ?,
         last_error = NULL,
         build_log_tail = ?
       WHERE repo_full_name = ? AND base_branch = ? AND build_gen = ? AND status != 'deleting'`,
      info.snapshotName,
      info.bakedSha ?? null,
      info.setupHash ?? null,
      info.baseTemplate ?? null,
      info.builtAt,
      info.buildLogTail ? redactSecrets(info.buildLogTail) : null,
      repoFullName,
      baseBranch,
      buildGen
    );
    if (updated.rowsWritten !== 1) {
      return { applied: false };
    }
    if (previousSnapshotName) {
      this.ctx.storage.sql.exec(
        `INSERT INTO retired_snapshots (snapshot_name, delete_after) VALUES (?, ?)
         ON CONFLICT (snapshot_name) DO UPDATE SET delete_after = excluded.delete_after`,
        previousSnapshotName,
        info.builtAt + RETIRED_SNAPSHOT_GRACE_MS
      );
    }
    return { applied: true, ...(previousSnapshotName ? { previousSnapshotName } : {}) };
  }

  wfBuildFailed(
    repoFullName: string,
    baseBranch: string,
    buildGen: number,
    info: { readonly error: string; readonly buildLogTail?: string }
  ): boolean {
    const existing = this.latest(repoFullName, baseBranch);
    if (!existing || existing.buildGen !== buildGen || existing.status === "deleting") {
      return false;
    }
    // Keep the previous active snapshot untouched if one was already baked.
    const nextStatus: ProjectSnapshotStatus = existing.bakedSha ? "ready" : "failed";
    const updated = this.ctx.storage.sql.exec(
      `UPDATE snapshots SET
         status = ?,
         last_error = ?,
         build_log_tail = ?
       WHERE repo_full_name = ? AND base_branch = ? AND build_gen = ? AND status != 'deleting'`,
      nextStatus,
      redactSecrets(info.error).slice(0, 500),
      info.buildLogTail ? redactSecrets(info.buildLogTail) : existing.buildLogTail ?? null,
      repoFullName,
      baseBranch,
      buildGen
    );
    return updated.rowsWritten === 1;
  }

  retireOrphanSnapshot(snapshotName: string, nowMs = Date.now()): { readonly safeToDelete: boolean } {
    const active = [
      ...this.ctx.storage.sql.exec("SELECT 1 FROM snapshots WHERE snapshot_name = ?", snapshotName)
    ];
    if (active.length > 0) {
      return { safeToDelete: false };
    }
    const alreadyRetired = [
      ...this.ctx.storage.sql.exec("SELECT 1 FROM retired_snapshots WHERE snapshot_name = ?", snapshotName)
    ];
    if (alreadyRetired.length > 0) {
      return { safeToDelete: false };
    }
    this.ctx.storage.sql.exec(
      "INSERT INTO retired_snapshots (snapshot_name, delete_after) VALUES (?, ?)",
      snapshotName,
      nowMs
    );
    return { safeToDelete: true };
  }

  async gcUnused(nowMs = Date.now(), maxIdleMs = UNUSED_SNAPSHOT_GC_MS): Promise<string[]> {
    const provider = sandboxProvider(this.env, activeProviderName(this.env));
    if (!provider?.deleteSnapshot) return [];
    const cutoff = nowMs - maxIdleMs;
    const candidates = [
      ...this.ctx.storage.sql.exec("SELECT repo_full_name, base_branch FROM snapshots")
    ];
    const deleted: string[] = [];
    for (const candidate of candidates) {
      const repoFullName = candidate.repo_full_name as string;
      const baseBranch = candidate.base_branch as string;
      // Re-read immediately before flipping to 'deleting' to avoid cross-await TOCTOU.
      const row = [
        ...this.ctx.storage.sql.exec(
          "SELECT status, build_gen, snapshot_name, last_used_at, built_at, last_build_attempt_at FROM snapshots WHERE repo_full_name = ? AND base_branch = ?",
          repoFullName,
          baseBranch
        )
      ][0];
      if (!row) continue;
      const prevStatus = row.status as ProjectSnapshotStatus;
      if (prevStatus === "deleting") continue;
      if (prevStatus === "building") {
        const startedAt = (row.last_build_attempt_at as number | null) ?? 0;
        if (nowMs - startedAt < STALE_BUILDING_MS) continue;
      }
      const lastActive = (row.last_used_at as number | null) ?? (row.built_at as number | null) ?? 0;
      if (lastActive >= cutoff) continue;
      const buildGen = Number(row.build_gen ?? 0);
      const name = row.snapshot_name as string;
      const claim = this.ctx.storage.sql.exec(
        "UPDATE snapshots SET status = 'deleting' WHERE repo_full_name = ? AND base_branch = ? AND status = ? AND build_gen = ? AND snapshot_name = ?",
        repoFullName,
        baseBranch,
        prevStatus,
        buildGen,
        name
      );
      if (claim.rowsWritten !== 1) continue;
      try {
        await provider.deleteSnapshot(name);
      } catch (e) {
        if (!(e instanceof SandboxError && e.kind === "notFound")) {
          this.ctx.storage.sql.exec(
            "UPDATE snapshots SET status = ? WHERE repo_full_name = ? AND base_branch = ? AND status = 'deleting' AND build_gen = ? AND snapshot_name = ?",
            prevStatus,
            repoFullName,
            baseBranch,
            buildGen,
            name
          );
          console.warn("project bakery: failed deleting unused snapshot", name, String(e));
          continue;
        }
      }
      this.ctx.storage.sql.exec(
        "DELETE FROM snapshots WHERE repo_full_name = ? AND base_branch = ? AND status = 'deleting' AND build_gen = ? AND snapshot_name = ?",
        repoFullName,
        baseBranch,
        buildGen,
        name
      );
      deleted.push(name);
    }

    const expiredRetired = [
      ...this.ctx.storage.sql.exec(
        "SELECT snapshot_name FROM retired_snapshots WHERE delete_after <= ?",
        nowMs
      )
    ];
    for (const retiredRow of expiredRetired) {
      const retiredName = retiredRow.snapshot_name as string;
      const stillActive = [
        ...this.ctx.storage.sql.exec("SELECT 1 FROM snapshots WHERE snapshot_name = ?", retiredName)
      ];
      if (stillActive.length > 0) {
        this.ctx.storage.sql.exec("DELETE FROM retired_snapshots WHERE snapshot_name = ?", retiredName);
        continue;
      }
      try {
        await provider.deleteSnapshot(retiredName);
      } catch (e) {
        if (!(e instanceof SandboxError && e.kind === "notFound")) {
          console.warn("project bakery: failed deleting retired snapshot", retiredName, String(e));
          continue;
        }
      }
      this.ctx.storage.sql.exec("DELETE FROM retired_snapshots WHERE snapshot_name = ?", retiredName);
      deleted.push(retiredName);
    }
    return deleted;
  }
}

const providerCall = async <T>(doing: string, run: () => Promise<T>): Promise<T> => {
  try {
    return await run();
  } catch (e) {
    const failure = classifyFailure(e, doing);
    throw failure.retryable ? new Error(failure.message) : new NonRetryableError(failure.message);
  }
};

const waitReady = async (step: WorkflowStep, provider: SandboxProvider, sandboxId: string): Promise<void> => {
  for (let i = 1; i <= 60; i++) {
    const state = await step.do(`poll-ready-${i}`, { timeout: "1 minute" }, async (): Promise<SandboxState> =>
      (await providerCall("check build sandbox", () => provider.get(sandboxId))).state
    );
    if (state === "ready") return;
    if (state === "error" || state === "deleted") {
      throw new NonRetryableError(`Build sandbox entered ${state} state.`);
    }
    if (i < 60) await step.sleep(`wait-ready-${i}`, i <= 5 ? "2 seconds" : "5 seconds");
  }
  throw new NonRetryableError("Build sandbox did not become ready in time.");
};

const waitSnapshotReady = async (
  step: WorkflowStep,
  provider: SandboxProvider,
  snapshotName: string
): Promise<void> => {
  if (!provider.getSnapshot) return;
  for (let i = 1; i <= 60; i++) {
    const state = await step.do(`poll-snapshot-${i}`, { timeout: "1 minute" }, async (): Promise<string> => {
      const snap = await providerCall("check saved snapshot status", () => provider.getSnapshot!(snapshotName));
      return snap?.state ?? "missing";
    });
    if (state === "ready") return;
    if (state === "failed" || state === "error") {
      throw new NonRetryableError(`Saved snapshot ${snapshotName} entered ${state} state.`);
    }
    if (i < 60) await step.sleep(`wait-snapshot-${i}`, i <= 5 ? "2 seconds" : "5 seconds");
  }
  throw new NonRetryableError(`Saved snapshot ${snapshotName} did not become ready in time.`);
};

export class SnapshotBuildWorkflow extends WorkflowEntrypoint<Env, SnapshotBuildParams> {
  async run(event: WorkflowEvent<SnapshotBuildParams>, step: WorkflowStep): Promise<void> {
    const p = event.payload;
    const bakery = projectBakeryStub(this.env, p.orgId, p.userId);
    if (!bakery) throw new NonRetryableError("PROJECT_BAKERY is not configured.");
    const provider = sandboxProvider(this.env, p.provider);
    if (!provider || !provider.saveSnapshot) {
      await step.do("fail-no-provider", () =>
        bakery.wfBuildFailed(p.repoFullName, p.baseBranch, p.buildGen, {
          error: "Provider does not support saved snapshots."
        })
      );
      return;
    }

    await step.do(
      "register-bakery-account",
      { retries: { limit: 3, delay: "2 seconds", backoff: "exponential" }, timeout: "30 seconds" },
      async () => {
        const index = cloudIndexStub(this.env);
        if (index) await index.registerBakeryAccount(p.orgId, p.userId, Date.now());
        return true;
      }
    );

    let buildId: string | undefined;
    let savedSnapshot = false;
    let recordedApplied = false;
    try {
      const from = p.reuseFrom ?? p.baseTemplate;
      buildId = await step.do("create-build-sandbox", { timeout: "2 minutes" }, async () => {
        const created = await providerCall("create snapshot build sandbox", () =>
          provider.create({
            idempotencyKey: `snap-build-${p.targetSnapshotName}-${event.instanceId}`,
            env: {},
            noEnv: true,
            machine: p.machine,
            ttlSeconds: BUILD_TTL_SECONDS,
            ...(from ? { from } : {})
          })
        );
        return created.sandboxId;
      });

      const id = buildId;
      await waitReady(step, provider, id);

      const repoDir = p.repoFullName.split("/")[1]!;
      const fetched = await step.do(
        "fetch-repo",
        { retries: { limit: 1, delay: "5 seconds", backoff: "constant" }, timeout: "5 minutes", sensitive: "output" },
        async () => {
          let cloneToken: string | undefined;
          if (this.env.VAULT && isSnapshotRepoUrl(p.cloneUrl)) {
            try {
              const grant = await this.env.VAULT.githubCloneToken(
                { orgId: p.orgId, userId: p.userId, kind: "user" },
                p.repoFullName
              );
              if (grant.ok && grant.value.accessToken) {
                cloneToken = grant.value.accessToken;
              }
            } catch (e) {
              console.warn("project bakery: minting GitHub clone token failed; trying unauthenticated clone", p.repoFullName, String(e));
            }
          }
          const result = await providerCall("fetch repository in build sandbox", () =>
            provider.exec(id, {
              command: buildFetchRepoCommand({
                cloneUrl: p.cloneUrl,
                baseBranch: p.baseBranch,
                repoDir,
                ...(cloneToken ? { cloneToken } : {})
              }),
              timeoutSeconds: 300
            })
          );
          if (result.exitCode !== 0 || result.timedOut) {
            return {
              ok: false as const,
              error: `Fetch failed (exit ${result.exitCode ?? "?"}${result.timedOut ? ", timed out" : ""})`,
              logTail: tail(result.stderr || result.stdout, cloneToken)
            };
          }
          return {
            ok: true as const,
            bakedSha: parseMarker(result.stdout, "PACIFIC_HEAD_SHA"),
            logTail: tail(result.stdout, cloneToken)
          };
        }
      );

      if (!fetched.ok) {
        await step.do("record-fetch-failure", () =>
          bakery.wfBuildFailed(p.repoFullName, p.baseBranch, p.buildGen, { error: fetched.error, buildLogTail: fetched.logTail })
        );
        return;
      }

      const setup = await step.do(
        "run-setup",
        { retries: { limit: 1, delay: "5 seconds", backoff: "constant" }, timeout: "22 minutes" },
        async () => {
          const result = await providerCall("run .agents/setup in build sandbox", () =>
            provider.exec(id, {
              command: buildRunSetupCommand({ repoDir }),
              timeoutSeconds: SETUP_TIMEOUT_SECONDS + 60
            })
          );
          if (result.exitCode !== 0 || result.timedOut) {
            return {
              ok: false as const,
              error: `Setup failed (exit ${result.exitCode ?? "?"}${result.timedOut ? ", timed out" : ""})`,
              logTail: tail(result.stderr || result.stdout)
            };
          }
          return {
            ok: true as const,
            setupHash: parseMarker(result.stdout, "PACIFIC_SETUP_HASH"),
            logTail: tail(result.stdout)
          };
        }
      );

      if (!setup.ok) {
        await step.do("record-setup-failure", () =>
          bakery.wfBuildFailed(p.repoFullName, p.baseBranch, p.buildGen, { error: setup.error, buildLogTail: setup.logTail })
        );
        return;
      }

      const scrub = await step.do("scrub-and-verify-secrets", { timeout: "2 minutes" }, async () => {
        const result = await providerCall("scrub secrets in build sandbox", () =>
          provider.exec(id, { command: SECRET_SCRUB_AND_VERIFY_COMMAND, timeoutSeconds: 60 })
        );
        return {
          ok: result.exitCode === 0 && result.stdout.includes("SCRUB_VERIFIED=ok"),
          logTail: tail(result.stderr || result.stdout)
        };
      });

      if (!scrub.ok) {
        await step.do("record-scrub-failure", () =>
          bakery.wfBuildFailed(p.repoFullName, p.baseBranch, p.buildGen, {
            error: "Secret scrub verification failed; snapshot save aborted.",
            buildLogTail: scrub.logTail
          })
        );
        return;
      }

      await step.do("write-snapshot-metadata", { timeout: "1 minute" }, async () => {
        await providerCall("write snapshot metadata", () =>
          provider.exec(id, { command: PREPARE_SNAPSHOT_METADATA_COMMAND, timeoutSeconds: 30 })
        );
        return true;
      });

      savedSnapshot = await step.do("save-snapshot", { timeout: "5 minutes" }, async () => {
        await providerCall("save project snapshot", () => provider.saveSnapshot!(id, p.targetSnapshotName));
        return true;
      });

      await waitSnapshotReady(step, provider, p.targetSnapshotName);

      const recorded = await step.do("record-build-success", async () => {
        const res = await bakery.wfBuildSucceeded(p.repoFullName, p.baseBranch, p.buildGen, {
          snapshotName: p.targetSnapshotName,
          ...(fetched.bakedSha ? { bakedSha: fetched.bakedSha } : {}),
          ...(setup.setupHash ? { setupHash: setup.setupHash } : {}),
          ...(p.baseTemplate ? { baseTemplate: p.baseTemplate } : {}),
          builtAt: Date.now(),
          ...((setup.logTail || fetched.logTail) ? { buildLogTail: setup.logTail || fetched.logTail } : {})
        });
        return {
          applied: res.applied,
          ...(res.previousSnapshotName ? { previousSnapshotName: res.previousSnapshotName } : {})
        };
      });
      recordedApplied = recorded.applied;
    } catch (e) {
      const message = redactSecrets(e instanceof Error ? e.message : String(e)).slice(0, 300);
      await step.do("record-build-error", () =>
        bakery.wfBuildFailed(p.repoFullName, p.baseBranch, p.buildGen, { error: message })
      );
    } finally {
      if (savedSnapshot && !recordedApplied && provider.deleteSnapshot) {
        const orphanSnap = p.targetSnapshotName;
        const gate = await step.do(
          "check-orphan-snapshot",
          { retries: { limit: 3, delay: "2 seconds", backoff: "exponential" }, timeout: "30 seconds" },
          async () => {
            const res = await bakery.retireOrphanSnapshot(orphanSnap);
            return { safeToDelete: res.safeToDelete };
          }
        );
        if (gate.safeToDelete) {
          await step.do(
            "delete-orphaned-snapshot",
            { retries: { limit: 3, delay: "5 seconds", backoff: "exponential" }, timeout: "2 minutes" },
            async () => {
              try {
                await provider.deleteSnapshot!(orphanSnap);
              } catch (e) {
                if (e instanceof SandboxError && e.kind === "notFound") return true;
                const failure = classifyFailure(e, "delete orphaned snapshot");
                if (failure.retryable) throw new Error(failure.message);
                console.warn("project bakery: non-retryable delete failure for orphaned snapshot", orphanSnap, failure.message);
              }
              return true;
            }
          );
        }
      }
      if (buildId) {
        const idToDelete = buildId;
        await step.do(
          "delete-build-sandbox",
          { retries: { limit: 4, delay: "5 seconds", backoff: "exponential" }, timeout: "2 minutes" },
          async () => {
            try {
              await provider.delete(idToDelete);
            } catch (e) {
              if (e instanceof SandboxError && e.kind === "notFound") return true;
              const failure = classifyFailure(e, "delete snapshot build sandbox");
              if (failure.retryable) throw new Error(failure.message);
              console.warn("project bakery: non-retryable delete failure for build sandbox", idToDelete, failure.message);
            }
            return true;
          }
        );
      }
    }
  }
}

export const gcUnusedSnapshots = async (
  env: Pick<Env, "PROJECT_BAKERY" | "CLOUD_INDEX"> & ProviderEnv,
  nowMs = Date.now()
): Promise<string[]> => {
  const index = cloudIndexStub(env);
  if (!index || !env.PROJECT_BAKERY) return [];
  const entries = await index.entries();
  const bakeryAccounts = await index.bakeryAccounts();
  const seen = new Set<string>();
  const targets: { orgId: string; userId: string }[] = [];
  for (const item of [...entries, ...bakeryAccounts]) {
    const key = `${item.orgId}\0${item.userId}`;
    if (seen.has(key)) continue;
    seen.add(key);
    targets.push({ orgId: item.orgId, userId: item.userId });
  }
  const deleted: string[] = [];
  for (const target of targets) {
    try {
      const bakery = projectBakeryStub(env, target.orgId, target.userId);
      if (bakery) deleted.push(...(await bakery.gcUnused(nowMs)));
    } catch (e) {
      console.warn("project bakery: gcUnused failed", target.orgId, target.userId, String(e));
    }
  }
  return deleted;
};
