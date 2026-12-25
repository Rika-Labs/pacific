import { DurableObject, WorkflowEntrypoint, type WorkflowEvent, type WorkflowStep } from "cloudflare:workers";
import { NonRetryableError } from "cloudflare:workflows";
import type { Env } from "../env";
import type { CloudResult } from "./cloud-account";
import { cloudIndexStub } from "./cloud-index";
import { DEFAULT_BOATIGNORE, DEFAULT_PLAYBOOK_JSON, isBranch, isRepoUrl } from "./install-script";
import { parseMachine, parseTemplate, projectBakeryName } from "./policy";
import { activeProviderName, sandboxProvider, type ProviderEnv } from "./providers";
import { SandboxError, classifyFailure, type SandboxMachine, type SandboxProvider, type SandboxState } from "./sandbox-provider";

export type ProjectSnapshotStatus = "ready" | "building" | "failed" | "stale";

export interface ProjectSnapshotRecord {
  readonly repoFullName: string;
  readonly baseBranch: string;
  readonly snapshotName: string;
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
  readonly repoFullName: string;
  readonly cloneUrl: string;
  readonly baseBranch: string;
  readonly cloneToken?: string;
  readonly force?: boolean;
  readonly machine?: SandboxMachine;
}

export interface SnapshotBuildParams {
  readonly orgId: string;
  readonly repoFullName: string;
  readonly cloneUrl: string;
  readonly baseBranch: string;
  readonly snapshotName: string;
  readonly baseTemplate?: string;
  readonly reuseFrom?: string;
  readonly provider: string;
  readonly machine: SandboxMachine;
  readonly cloneToken?: string;
}

const FULL_NAME_RE = /^[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}$/;
export const BUILD_RATE_LIMIT_MS = 60 * 60_000;
export const REUSE_WINDOW_MS = 72 * 60 * 60_000;
export const UNUSED_SNAPSHOT_GC_MS = 14 * 24 * 60 * 60_000;
const BUILD_TTL_SECONDS = 30 * 60;
const SETUP_TIMEOUT_SECONDS = 20 * 60;

export { projectBakeryName };

export const projectBakeryStub = (env: Pick<Env, "PROJECT_BAKERY">, orgId: string) =>
  env.PROJECT_BAKERY ? env.PROJECT_BAKERY.get(env.PROJECT_BAKERY.idFromName(projectBakeryName(orgId))) : undefined;

export const projectSnapshotName = async (orgId: string, repoFullName: string, baseBranch: string): Promise<string> => {
  const bytes = new TextEncoder().encode(`${orgId}:${repoFullName}:${baseBranch}`);
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  const hex = [...digest].map((b) => b.toString(16).padStart(2, "0")).join("");
  return `pproj-${hex.slice(0, 16)}`;
};

const tail = (text: string): string => text.trim().split("\n").slice(-15).join("\n").slice(-1000);

const rowToRecord = (row: Record<string, SqlStorageValue>): ProjectSnapshotRecord => ({
  repoFullName: row.repo_full_name as string,
  baseBranch: row.base_branch as string,
  snapshotName: row.snapshot_name as string,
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
  if (!FULL_NAME_RE.test(repoFullName) || repoFullName.split("/").some((part) => part === "." || part === "..")) {
    return "Malformed repository name.";
  }
  if (!isRepoUrl(cloneUrl)) return "Expected an https cloneUrl.";
  if (!isBranch(baseBranch)) return "Malformed base branch.";
  return undefined;
};

export const buildFetchAndSetupCommand = (input: {
  readonly cloneUrl: string;
  readonly baseBranch: string;
  readonly repoDir: string;
  readonly cloneToken?: string;
}): string => {
  const tokenBlock = input.cloneToken
    ? [
        `tok_file="/tmp/.pacific-clone-token-$$"`,
        `umask 077`,
        `printf %s '${btoa(input.cloneToken)}' | base64 -d >"$tok_file"`,
        `helper="/tmp/.pacific-askpass-$$"`,
        `printf '#!/bin/sh\\ncat %s\\n' "$tok_file" >"$helper"`,
        `chmod 700 "$helper"`,
        `export GIT_TERMINAL_PROMPT=0 GIT_ASKPASS="$helper"`,
        `cleanup_tok() { rm -f "$tok_file" "$helper"; }`,
        `trap cleanup_tok EXIT`
      ].join("\n")
    : `export GIT_TERMINAL_PROMPT=0`;

  const script = `#!/bin/sh
set -eu
${tokenBlock}
repo_dir="$HOME/${input.repoDir}"
mkdir -p "$(dirname "$repo_dir")"
if [ -d "$repo_dir/.git" ]; then
  cd "$repo_dir"
  git remote set-url origin '${input.cloneUrl}'
  git fetch origin '${input.baseBranch}' --depth=1
  git checkout -B '${input.baseBranch}' FETCH_HEAD
  git clean -fd
else
  git clone --depth=1 --branch '${input.baseBranch}' '${input.cloneUrl}' "$repo_dir"
  cd "$repo_dir"
fi
head_sha="$(git rev-parse HEAD)"
setup_hash=""
if [ -f ".agents/setup" ]; then
  if command -v sha256sum >/dev/null 2>&1; then
    setup_hash="$(sha256sum .agents/setup | awk '{print $1}')"
  else
    setup_hash="$(shasum -a 256 .agents/setup | awk '{print $1}')"
  fi
fi
if [ -x ".agents/setup" ]; then
  before_path="$(bash -lc 'printf %s "$PATH"' 2>/dev/null || printf %s "$PATH")"
  mkdir -p "$HOME/.pacific/logs"
  set +e
  if command -v setsid >/dev/null 2>&1 && command -v timeout >/dev/null 2>&1; then
    PACIFIC_CLOUD=1 PACIFIC_CLOUD_PREWARM=1 timeout -k 15 ${SETUP_TIMEOUT_SECONDS} setsid .agents/setup >"$HOME/.pacific/logs/setup.log" 2>&1
    rc=$?
  elif command -v timeout >/dev/null 2>&1; then
    PACIFIC_CLOUD=1 PACIFIC_CLOUD_PREWARM=1 timeout -k 15 ${SETUP_TIMEOUT_SECONDS} .agents/setup >"$HOME/.pacific/logs/setup.log" 2>&1
    rc=$?
  else
    PACIFIC_CLOUD=1 PACIFIC_CLOUD_PREWARM=1 .agents/setup >"$HOME/.pacific/logs/setup.log" 2>&1
    rc=$?
  fi
  set -e
  if [ "$rc" -ne 0 ]; then
    tail -n 30 "$HOME/.pacific/logs/setup.log" >&2 || true
    echo "PACIFIC_SETUP_FAILED=$rc" >&2
    exit "$rc"
  fi
  # Terminate any stray non-systemd child processes left by .agents/setup.
  pkill -P $$ -TERM 2>/dev/null || true
  sleep 0.2
  pkill -P $$ -KILL 2>/dev/null || true
  after_path="$(bash -lc 'printf %s "$PATH"' 2>/dev/null || printf %s "$PATH")"
  if [ "$after_path" != "$before_path" ]; then
    extra="$(printf '%s\\n' "$after_path" | tr ':' '\\n' | while IFS= read -r d; do
      [ -z "$d" ] && continue
      case ":$before_path:" in *":$d:"*) ;; *) printf '%s:' "$d" ;; esac
    done | sed 's/:$//')"
    if [ -n "$extra" ]; then
      printf 'export PATH="%s:$PATH"\\n' "$extra" | sudo tee /etc/profile.d/pacific-agents-path.sh >/dev/null
      sudo chmod 0644 /etc/profile.d/pacific-agents-path.sh
    fi
  fi
fi
printf 'PACIFIC_HEAD_SHA=%s\\nPACIFIC_SETUP_HASH=%s\\n' "$head_sha" "$setup_hash"
`;
  return `f="$(mktemp)" && printf %s '${btoa(script)}' | base64 -d >"$f" && { sh "$f"; rc=$?; rm -f "$f"; exit $rc; }`;
};

export const SECRET_SCRUB_AND_VERIFY_COMMAND = [
  `set -eu`,
  `scrub_file() {`,
  `  p="$1"`,
  `  if [ -e "$p" ] || [ -L "$p" ]; then`,
  `    if [ -f "$p" ] && command -v shred >/dev/null 2>&1; then shred -u -f "$p" 2>/dev/null || rm -f "$p";`,
  `    else rm -rf "$p"; fi`,
  `  fi`,
  `}`,
  `for f in "$HOME/.pacific/env" "$HOME/.pacific/runner-key" "$HOME/.pacific/runner.json" "$HOME/.git-credentials" "$HOME/.netrc"; do`,
  `  scrub_file "$f"`,
  `done`,
  `for f in /tmp/*token* /tmp/.pacific-clone-token-* /tmp/.pacific-askpass-*; do`,
  `  [ -e "$f" ] && scrub_file "$f" || true`,
  `done`,
  `for f in "$HOME/.pacific/env" "$HOME/.pacific/runner-key" "$HOME/.pacific/runner.json" "$HOME/.git-credentials" "$HOME/.netrc"; do`,
  `  if [ -e "$f" ] || [ -L "$f" ]; then echo "SCRUB_FAILED: $f still exists" >&2; exit 1; fi`,
  `done`,
  `for f in /tmp/*token*; do`,
  `  if [ -e "$f" ]; then echo "SCRUB_FAILED: $f still exists" >&2; exit 1; fi`,
  `done`,
  `for v in PACIFIC_RUNNER_ENROLL GITHUB_TOKEN GH_TOKEN ANTHROPIC_API_KEY OPENAI_API_KEY; do`,
  `  eval "val=\\\${$v:-}"`,
  `  if [ -n "$val" ]; then echo "SCRUB_FAILED: env $v is set" >&2; exit 1; fi`,
  `done`,
  `echo "SCRUB_VERIFIED=ok"`
].join("\n");

export const PREPARE_SNAPSHOT_METADATA_COMMAND = [
  `set -eu`,
  `printf %s '${DEFAULT_BOATIGNORE}' >"$HOME/.boatignore"`,
  `chmod 0644 "$HOME/.boatignore"`,
  `if [ ! -f "$HOME/.ascii/playbook.json" ]; then`,
  `  mkdir -p "$HOME/.ascii"`,
  `  printf %s '${btoa(DEFAULT_PLAYBOOK_JSON)}' | base64 -d >"$HOME/.ascii/playbook.json"`,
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
    ctx.storage.sql.exec(`CREATE TABLE IF NOT EXISTS snapshots (
      repo_full_name TEXT NOT NULL,
      base_branch TEXT NOT NULL,
      snapshot_name TEXT NOT NULL,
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
    if (!req.force && existing?.lastBuildAttemptAt !== undefined && nowMs - existing.lastBuildAttemptAt < BUILD_RATE_LIMIT_MS) {
      return { ok: true, value: { snapshot: existing, started: false } };
    }
    if (!req.force && existing?.status === "building") {
      return { ok: true, value: { snapshot: existing, started: false } };
    }

    const snapshotName = existing?.snapshotName ?? (await projectSnapshotName(req.orgId, req.repoFullName, req.baseBranch));
    const baseTemplate = parseTemplate(this.env.CLOUD_TEMPLATE);
    const canReuse =
      existing?.status === "ready" &&
      existing.builtAt !== undefined &&
      nowMs - existing.builtAt < REUSE_WINDOW_MS &&
      (existing.baseTemplate ?? null) === (baseTemplate ?? null);
    const reuseFrom = canReuse ? existing.snapshotName : undefined;
    const machine = req.machine ?? parseMachine(this.env.CLOUD_MACHINE);

    this.ctx.storage.sql.exec(
      `INSERT INTO snapshots (
         repo_full_name, base_branch, snapshot_name, baked_sha, setup_hash, base_template,
         status, built_at, last_used_at, last_error, build_log_tail, last_build_attempt_at
       ) VALUES (?, ?, ?, ?, ?, ?, 'building', ?, ?, ?, ?, ?)
       ON CONFLICT (repo_full_name, base_branch) DO UPDATE SET
         status = 'building',
         last_build_attempt_at = excluded.last_build_attempt_at`,
      req.repoFullName,
      req.baseBranch,
      snapshotName,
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
      repoFullName: req.repoFullName,
      cloneUrl: req.cloneUrl,
      baseBranch: req.baseBranch,
      snapshotName,
      ...(baseTemplate ? { baseTemplate } : {}),
      ...(reuseFrom ? { reuseFrom } : {}),
      provider: providerName,
      machine,
      ...(req.cloneToken ? { cloneToken: req.cloneToken } : {})
    };
    const index = cloudIndexStub(this.env);
    if (index) {
      try {
        await index.registerBakeryOrg(req.orgId, nowMs);
      } catch (e) {
        console.warn("project bakery: registerBakeryOrg failed", req.orgId, String(e));
      }
    }

    const instanceId = `snap-${snapshotName}-${nowMs}`.slice(0, 64);
    try {
      await this.env.CLOUD_SNAPSHOT_BUILD.create({ id: instanceId, params });
    } catch (e) {
      this.wfBuildFailed(req.repoFullName, req.baseBranch, { error: String(e).slice(0, 300) });
      return { ok: false, status: 503, error: "workflow_failed", message: "Couldn't start snapshot build workflow." };
    }

    return { ok: true, value: { snapshot: this.latest(req.repoFullName, req.baseBranch)!, started: true } };
  }

  wfBuildSucceeded(
    repoFullName: string,
    baseBranch: string,
    info: {
      readonly bakedSha?: string;
      readonly setupHash?: string;
      readonly baseTemplate?: string;
      readonly builtAt: number;
      readonly buildLogTail?: string;
    }
  ): void {
    this.ctx.storage.sql.exec(
      `UPDATE snapshots SET
         baked_sha = ?,
         setup_hash = ?,
         base_template = ?,
         status = 'ready',
         built_at = ?,
         last_error = NULL,
         build_log_tail = ?
       WHERE repo_full_name = ? AND base_branch = ?`,
      info.bakedSha ?? null,
      info.setupHash ?? null,
      info.baseTemplate ?? null,
      info.builtAt,
      info.buildLogTail ?? null,
      repoFullName,
      baseBranch
    );
  }

  wfBuildFailed(
    repoFullName: string,
    baseBranch: string,
    info: { readonly error: string; readonly buildLogTail?: string }
  ): void {
    const existing = this.latest(repoFullName, baseBranch);
    // Keep the previous active snapshot untouched if one was already baked.
    const nextStatus: ProjectSnapshotStatus = existing?.bakedSha ? "ready" : "failed";
    this.ctx.storage.sql.exec(
      `UPDATE snapshots SET
         status = ?,
         last_error = ?,
         build_log_tail = ?
       WHERE repo_full_name = ? AND base_branch = ?`,
      nextStatus,
      info.error.slice(0, 500),
      info.buildLogTail ?? existing?.buildLogTail ?? null,
      repoFullName,
      baseBranch
    );
  }

  async gcUnused(nowMs = Date.now(), maxIdleMs = UNUSED_SNAPSHOT_GC_MS): Promise<string[]> {
    const provider = sandboxProvider(this.env, activeProviderName(this.env));
    if (!provider?.deleteSnapshot) return [];
    const cutoff = nowMs - maxIdleMs;
    const rows = [
      ...this.ctx.storage.sql.exec(
        "SELECT repo_full_name, base_branch, snapshot_name, last_used_at, built_at, status FROM snapshots"
      )
    ];
    const deleted: string[] = [];
    for (const row of rows) {
      if (row.status === "building") continue;
      const lastActive = (row.last_used_at as number | null) ?? (row.built_at as number | null) ?? 0;
      if (lastActive >= cutoff) continue;
      const name = row.snapshot_name as string;
      try {
        await provider.deleteSnapshot(name);
      } catch (e) {
        if (!(e instanceof SandboxError && e.kind === "notFound")) {
          console.warn("project bakery: failed deleting unused snapshot", name, String(e));
          continue;
        }
      }
      this.ctx.storage.sql.exec(
        "DELETE FROM snapshots WHERE repo_full_name = ? AND base_branch = ?",
        row.repo_full_name as string,
        row.base_branch as string
      );
      deleted.push(name);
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

export class SnapshotBuildWorkflow extends WorkflowEntrypoint<Env, SnapshotBuildParams> {
  async run(event: WorkflowEvent<SnapshotBuildParams>, step: WorkflowStep): Promise<void> {
    const p = event.payload;
    const bakery = projectBakeryStub(this.env, p.orgId);
    if (!bakery) throw new NonRetryableError("PROJECT_BAKERY is not configured.");
    const provider = sandboxProvider(this.env, p.provider);
    if (!provider || !provider.saveSnapshot) {
      await step.do("fail-no-provider", () =>
        bakery.wfBuildFailed(p.repoFullName, p.baseBranch, { error: "Provider does not support saved snapshots." })
      );
      return;
    }

    let buildId: string | undefined;
    try {
      const from = p.reuseFrom ?? p.baseTemplate;
      buildId = await step.do("create-build-sandbox", { timeout: "2 minutes" }, async () => {
        const created = await providerCall("create snapshot build sandbox", () =>
          provider.create({
            idempotencyKey: `snap-build-${p.snapshotName}-${event.instanceId}`,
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
      const setup = await step.do(
        "fetch-and-setup",
        { retries: { limit: 1, delay: "5 seconds", backoff: "constant" }, timeout: "22 minutes" },
        async () => {
          const result = await providerCall("run .agents/setup in build sandbox", () =>
            provider.exec(id, {
              command: buildFetchAndSetupCommand({
                cloneUrl: p.cloneUrl,
                baseBranch: p.baseBranch,
                repoDir,
                ...(p.cloneToken ? { cloneToken: p.cloneToken } : {})
              }),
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
            bakedSha: parseMarker(result.stdout, "PACIFIC_HEAD_SHA"),
            setupHash: parseMarker(result.stdout, "PACIFIC_SETUP_HASH"),
            logTail: tail(result.stdout)
          };
        }
      );

      if (!setup.ok) {
        await step.do("record-setup-failure", () =>
          bakery.wfBuildFailed(p.repoFullName, p.baseBranch, { error: setup.error, buildLogTail: setup.logTail })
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
          bakery.wfBuildFailed(p.repoFullName, p.baseBranch, {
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

      await step.do("save-snapshot", { timeout: "5 minutes" }, async () => {
        await providerCall("save project snapshot", () => provider.saveSnapshot!(id, p.snapshotName));
        return true;
      });

      await step.do("record-build-success", () =>
        bakery.wfBuildSucceeded(p.repoFullName, p.baseBranch, {
          ...(setup.bakedSha ? { bakedSha: setup.bakedSha } : {}),
          ...(setup.setupHash ? { setupHash: setup.setupHash } : {}),
          ...(p.baseTemplate ? { baseTemplate: p.baseTemplate } : {}),
          builtAt: Date.now(),
          ...(setup.logTail ? { buildLogTail: setup.logTail } : {})
        })
      );
    } catch (e) {
      const message = (e instanceof Error ? e.message : String(e)).slice(0, 300);
      await step.do("record-build-error", () =>
        bakery.wfBuildFailed(p.repoFullName, p.baseBranch, { error: message })
      );
    } finally {
      if (buildId) {
        const idToDelete = buildId;
        await step.do("delete-build-sandbox", { timeout: "2 minutes" }, async () => {
          try {
            await provider.delete(idToDelete);
          } catch (e) {
            if (!(e instanceof SandboxError && e.kind === "notFound")) {
              console.warn("project bakery: failed deleting build sandbox", idToDelete, String(e));
            }
          }
          return true;
        });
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
  const bakeryOrgs = await index.bakeryOrgs();
  const orgIds = [...new Set([...entries.map((entry) => entry.orgId), ...bakeryOrgs])];
  const deleted: string[] = [];
  for (const orgId of orgIds) {
    try {
      const bakery = projectBakeryStub(env, orgId);
      if (bakery) deleted.push(...(await bakery.gcUnused(nowMs)));
    } catch (e) {
      console.warn("project bakery: gcUnused failed", orgId, String(e));
    }
  }
  return deleted;
};
