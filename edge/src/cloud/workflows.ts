import { WorkflowEntrypoint, type WorkflowEvent, type WorkflowStep } from "cloudflare:workers";
import { NonRetryableError } from "cloudflare:workflows";
import type { Env } from "../env";
import type { LifecycleParams, ProvisionParams } from "./cloud-account";
import {
  QUIESCE_ABORT_PARK_COMMAND,
  QUIESCE_BUSY_EXIT,
  QUIESCE_ENGINE_COMMAND,
  QUIESCE_PARK_COMMAND,
  RESTART_ENGINE_COMMAND,
  STOP_ENGINE_COMMAND,
  WAKE_OR_START_COMMAND,
  installCommand,
  type SessionEnv
} from "./install-script";
import { cloudAccountName, parseMachine, parseTemplate, parseTtlSeconds } from "./policy";
import { sandboxProvider } from "./providers";
import { MAX_WAKE_KICKS, fastWake, slowWakeMs, type WakeKind, type WakeStages } from "./wake";
import {
  SandboxError,
  classifyFailure,
  effectiveTtl,
  stopRetryable,
  type SandboxFailure,
  type SandboxMachine,
  type SandboxProvider,
  type SandboxState
} from "./sandbox-provider";

type StepConfig = Parameters<WorkflowStep["do"]>[1] & object;

const PROVIDER_STEP = {
  retries: { limit: 6, delay: "5 seconds", backoff: "exponential" },
  timeout: "2 minutes"
} as const satisfies StepConfig;

const FAST_WAKE_STEP = {
  retries: { limit: 3, delay: "2 seconds", backoff: "exponential" },
  timeout: "2 minutes"
} as const satisfies StepConfig;

const DO_STEP = {
  retries: { limit: 10, delay: "2 seconds", backoff: "exponential" },
  timeout: "30 seconds"
} as const satisfies StepConfig;

const STOP_STEP = {
  retries: { limit: 8, delay: "30 seconds", backoff: "exponential" },
  timeout: "2 minutes"
} as const satisfies StepConfig;

const providerCall = async <T>(doing: string, run: () => Promise<T>): Promise<T> => {
  try {
    return await run();
  } catch (e) {
    const failure = classifyFailure(e, doing);
    throw failure.retryable ? new Error(failure.message) : new NonRetryableError(failure.message);
  }
};

const failureMessage = (e: unknown): string => {
  const message = (e instanceof Error ? e.message : String(e)).replace(/^(?:[A-Za-z]*Error: )+/, "");
  return (message || "Cloud setup failed.").slice(0, 300);
};

const tail = (text: string): string => text.trim().split("\n").slice(-5).join(" | ").slice(-300);

const pollDelay = (attempt: number) => (attempt <= 5 ? "2 seconds" : "10 seconds");

const readState = (step: WorkflowStep, provider: SandboxProvider, sandboxId: string, name: string) =>
  step.do(name, PROVIDER_STEP, async () =>
    (await providerCall("check the Cloud sandbox", () => provider.get(sandboxId))).state
  );

const gone = (state: SandboxState): never => {
  throw new NonRetryableError(
    state === "deleted"
      ? "The Cloud sandbox no longer exists. Delete Cloud and enable it again."
      : "The Cloud sandbox is in an error state."
  );
};

type SandboxWebhookWaitEvent = "sandbox-ready" | "sandbox-archived";

const SCRUB_FORK_IDENTITY_COMMAND = [
  `set -eu`,
  `sudo systemctl stop pacific-cloud.service 2>/dev/null || true`,
  `sudo systemctl stop zeron-cloud.service 2>/dev/null || true`,
  `rm -rf "$HOME/.pacific/runner.json" "$HOME/.pacific/runner-key" "$HOME/.pacific/env" "$HOME/.pacific/cloud" "$HOME"/.pacific/logs/* "$HOME/.pacific/handoff-applied" "$HOME/.pacific/snapshot-booted" "$HOME/.pacific/cloud-session.json" "$HOME/.pacific/.fork-pending-scrub" "$HOME"/.pacific/docs.sqlite* "$HOME"/.ssh/* "$HOME/.netrc" "$HOME/.git-credentials" "$HOME/.config/gh/hosts.yml" "$HOME/.aws/credentials" "$HOME/.npmrc" "$HOME/.pypirc" "$HOME/.docker/config.json" "$HOME/.claude/.credentials.json" "$HOME/.codex/auth.json"`
].join("\n");

const pollSandbox = async (
  step: WorkflowStep,
  provider: SandboxProvider,
  sandboxId: string,
  label: string,
  done: (state: SandboxState) => boolean,
  maxPolls: number,
  waitEvent?: SandboxWebhookWaitEvent
): Promise<SandboxState> => {
  let state: SandboxState = "provisioning";
  for (let i = 1; i <= maxPolls; i++) {
    state = await readState(step, provider, sandboxId, `${label}-poll-${i}`);
    if (done(state)) return state;
    if (state === "error" || state === "deleted") gone(state);
    if (i < maxPolls) {
      if (i === 1 && waitEvent && provider.capabilities.webhooks) {
        try {
          await Promise.race([
            step.waitForEvent(`${label}-evt`, { type: waitEvent, timeout: "5 seconds" }).catch(() => undefined),
            step.waitForEvent(`${label}-err-evt`, { type: "sandbox-error", timeout: "5 seconds" }).catch(() => undefined)
          ]);
        } catch {
          // Webhook did not arrive in time; fall back to polling.
        }
      } else {
        await step.sleep(`${label}-wait-${i}`, pollDelay(i));
      }
    }
  }
  return state;
};

const ensureRunning = async (
  step: WorkflowStep,
  provider: SandboxProvider,
  sandboxId: string,
  ttlSeconds: number | null,
  label: string,
  machine?: SandboxMachine
): Promise<SandboxFailure | undefined> => {
  let state = await readState(step, provider, sandboxId, `${label}-state`);
  if (state === "deleted") gone(state);
  if (state === "stopping") {
    state = await pollSandbox(step, provider, sandboxId, `${label}-stopped`, (s) => s === "stopped", 40, "sandbox-archived");
  }
  if (state === "stopped" || state === "error") {
    const refused = await step.do(`${label}-resume`, PROVIDER_STEP, async (): Promise<SandboxFailure | null> => {
      try {
        await provider.resume(sandboxId, { ttlSeconds, ...(machine ? { machine } : {}) });
        return null;
      } catch (e) {
        if (e instanceof SandboxError && e.failure) return e.failure;
        const failure = classifyFailure(e, "wake the Cloud sandbox");
        throw failure.retryable ? new Error(failure.message) : new NonRetryableError(failure.message);
      }
    });
    if (refused) return refused;
  }
  if (state !== "ready") {
    const final = await pollSandbox(step, provider, sandboxId, `${label}-ready`, (s) => s === "ready", 60, "sandbox-ready");
    if (final !== "ready") throw new NonRetryableError("The Cloud sandbox didn't start in time.");
  }
  return undefined;
};

const stopSandbox = async (
  step: WorkflowStep,
  provider: SandboxProvider,
  sandboxId: string,
  doing: string
): Promise<"stopped" | "error"> => {
  for (let round = 1; round <= 3; round++) {
    const state = await readState(step, provider, sandboxId, `state-${round}`);
    if (state === "stopped" || state === "error") return state;
    if (state === "deleted") gone(state);
    if (state !== "stopping") {
      await step.do(`stop-${round}`, STOP_STEP, async () => {
        try {
          await provider.stop(sandboxId);
        } catch (e) {
          const { message } = classifyFailure(e, doing);
          throw stopRetryable(e) ? new Error(message) : new NonRetryableError(message);
        }
        return true;
      });
    }
    if (
      (await pollSandbox(step, provider, sandboxId, `stopped-${round}`, (s) => s === "stopped", 30, "sandbox-archived")) ===
      "stopped"
    ) {
      return "stopped";
    }
  }
  throw new NonRetryableError(`Couldn't ${doing}: the Cloud sandbox didn't stop.`);
};

const awaitSignal = async (
  step: WorkflowStep,
  type: "enrolled" | "online",
  suffix: string,
  check: () => Promise<boolean>,
  timeout: "90 seconds" | "5 minutes" | "10 minutes" | number
): Promise<boolean> => {
  if (await step.do(`check-${type}${suffix}`, DO_STEP, check)) return true;
  try {
    await step.waitForEvent(`wait-${type}${suffix}`, { type, timeout });
    return true;
  } catch {
    return step.do(`recheck-${type}${suffix}`, DO_STEP, check);
  }
};

const accountStub = (env: Env, p: { orgId: string; userId: string }) => {
  const ns = env.CLOUD_ACCOUNTS;
  if (!ns) throw new NonRetryableError("Cloud is not configured on this server.");
  return ns.get(ns.idFromName(cloudAccountName(p.orgId, p.userId)));
};

const requireProvider = (env: Env, name: string): SandboxProvider => {
  const provider = sandboxProvider(env, name);
  if (!provider) throw new NonRetryableError(`Cloud is not configured on this server (no "${name}" sandbox provider).`);
  return provider;
};

const ttlFor = (env: Env, provider: SandboxProvider) =>
  effectiveTtl(provider.capabilities, parseTtlSeconds(env.CLOUD_TTL_SECONDS));

const sessionEnv = (p: ProvisionParams): SessionEnv => ({
  PACIFIC_RUNNER_ENROLL: `${p.orgId}.${p.userId}.${p.deviceId}.${p.enrollCode}`,
  PACIFIC_EDGE_URL: p.edgeUrl,
  PACIFIC_DEVICE_NAME: "Cloud session",
  PACIFIC_DEVICE_PLATFORM: "cloud",
  PACIFIC_CLOUD_ACCOUNT: p.accountDeviceId,
  PACIFIC_CLOUD_CHAT: p.chatId,
  PACIFIC_CLOUD_REPO: p.project.cloneUrl,
  PACIFIC_CLOUD_PATH: p.project.path,
  PACIFIC_CLOUD_BRANCH: p.project.defaultBranch,
  ...(p.snapshotSha ? { PACIFIC_CLOUD_SNAPSHOT_SHA: p.snapshotSha } : {}),
  ...(p.handoffEpoch !== undefined ? { PACIFIC_CLOUD_HANDOFF_EPOCH: String(p.handoffEpoch) } : {})
});

export class ProvisionWorkflow extends WorkflowEntrypoint<Env, ProvisionParams> {
  async run(event: WorkflowEvent<ProvisionParams>, step: WorkflowStep): Promise<void> {
    const p = event.payload;
    const account = accountStub(this.env, p);
    try {
      const provider = requireProvider(this.env, p.provider);
      const ttlSeconds = ttlFor(this.env, provider);
      const machine = p.machine ?? parseMachine(this.env.CLOUD_MACHINE);
      const template = p.snapshotName ?? parseTemplate(this.env.CLOUD_TEMPLATE);
      const env = sessionEnv(p);
      let sandboxId = p.sandboxId;
      let forkedFromParent = false;
      if (!sandboxId) {
        const created = await step.do("create-sandbox", { ...PROVIDER_STEP, sensitive: "output" }, async () => {
          if (p.forkFromSandboxId && provider.fork) {
            try {
              const forked = await provider.fork(p.forkFromSandboxId, {
                idempotencyKey: `${p.deviceId}-g${p.generation}-fork`,
                machine,
                ttlSeconds,
                env: { ...env, PACIFIC_FORK_PENDING_SCRUB: "1" },
                noEnv: true
              });
              return { id: forked.sandboxId, createdAt: forked.createdAt ?? Date.now(), forked: true };
            } catch (e) {
              const failure = classifyFailure(e, "fork the Cloud sandbox");
              const isNotFound = e instanceof SandboxError && e.kind === "notFound";
              if (failure.retryable && !isNotFound) {
                throw e;
              }
              console.warn("cloud provision: fork failed with non-retryable error, falling back to create", p.forkFromSandboxId, failure.message);
            }
          }
          const sandbox = await providerCall("create the Cloud sandbox", () =>
            provider.create({
              idempotencyKey: `${p.deviceId}-g${p.generation}-create`,
              machine,
              ttlSeconds,
              env: { ...env },
              ...(template ? { from: template } : {})
            })
          );
          return { id: sandbox.sandboxId, createdAt: sandbox.createdAt ?? Date.now(), forked: false };
        });
        sandboxId = created.id;
        forkedFromParent = created.forked;
        const current = await step.do("record-sandbox", DO_STEP, () =>
          account.wfSandboxCreated(p.chatId, p.generation, p.provider, created.id, machine, created.createdAt)
        );
        if (!current) {
          const adopted = await step.do("sandbox-adopted", DO_STEP, () => account.wfSandboxAdopted(created.id));
          if (!adopted) {
            await stopSandbox(step, provider, created.id, "stop a superseded Cloud sandbox");
            await step.do("drop-superseded-sandbox", PROVIDER_STEP, async () => {
              try {
                await provider.delete(created.id);
              } catch (e) {
                if (e instanceof SandboxError && e.kind === "notFound") return {};
                const failure = classifyFailure(e, "delete a superseded Cloud sandbox");
                throw failure.retryable ? new Error(failure.message) : new NonRetryableError(failure.message);
              }
              return {};
            });
          }
          return;
        }
      }
      const id = sandboxId;
      const refused = await ensureRunning(step, provider, id, ttlSeconds, "boot");
      if (refused) throw new NonRetryableError(refused.kind === "data_expired" ? "The Cloud sandbox's data was deleted." : "The Cloud sandbox's disk doesn't fit its machine size.");
      if (forkedFromParent) {
        await step.do(
          "scrub-fork-identity",
          { retries: { limit: 2, delay: "5 seconds", backoff: "constant" }, timeout: "2 minutes" },
          async () => {
            const result = await providerCall("scrub forked sandbox identity", () =>
              provider.exec(id, { command: SCRUB_FORK_IDENTITY_COMMAND, timeoutSeconds: 60 })
            );
            if (result.exitCode !== 0) {
              throw new Error(`Fork identity scrub failed (exit ${result.exitCode ?? "?"}): ${tail(result.stderr || result.stdout)}`);
            }
            return { scrubbed: true };
          }
        );
      }
      await step.do(
        "install-engine",
        { retries: { limit: 3, delay: "15 seconds", backoff: "exponential" }, timeout: "11 minutes", sensitive: "output" },
        async () => {
          const result = await providerCall("install the Cloud engine", () =>
            provider.exec(id, { command: installCommand(env), timeoutSeconds: 600 })
          );
          if (result.exitCode !== 0) {
            throw new Error(
              `Cloud engine install failed (exit ${result.exitCode ?? "?"}${result.timedOut ? ", timed out" : ""}): ${tail(result.stderr || result.stdout)}`
            );
          }
          return { installed: true };
        }
      );
      if (!(await awaitSignal(step, "enrolled", "", () => account.wfEnrolled(p.chatId, p.generation), "10 minutes"))) {
        throw new NonRetryableError("The Cloud engine didn't come online (no enrollment within 10 minutes).");
      }
      await step.do("mark-ready", DO_STEP, () => account.wfReady(p.chatId, p.generation));
    } catch (e) {
      await step.do("mark-error", DO_STEP, () => account.wfFailed(p.chatId, p.generation, failureMessage(e)));
    }
  }
}

export class WakeWorkflow extends WorkflowEntrypoint<Env, LifecycleParams> {
  async run(event: WorkflowEvent<LifecycleParams>, step: WorkflowStep): Promise<void> {
    const p = event.payload;
    const account = accountStub(this.env, p);
    try {
      const provider = requireProvider(this.env, p.provider);
      const ttlSeconds = ttlFor(this.env, provider);
      const machine = p.machine;
      const wakeKind: WakeKind =
        p.wakeKind ?? (!machine && p.warmUntil !== undefined && Date.now() < p.warmUntil ? "warm" : "cold");
      if (machine) await stopSandbox(step, provider, p.sandboxId, "change the machine's size");
      const slowMs = slowWakeMs(this.env.CLOUD_WAKE_SLOW_SECONDS);
      const wakeUp = (name: string) =>
        step.do(name, FAST_WAKE_STEP, () =>
          providerCall("wake the Cloud sandbox", () =>
            fastWake(provider, p.sandboxId, {
              ttlSeconds,
              startCommand: WAKE_OR_START_COMMAND,
              deadlineMs: slowMs,
              ...(machine ? { machine } : {})
            })
          )
        );
      let wake = await wakeUp("wake-up");
      if (wake.state === "error" || wake.state === "deleted") gone(wake.state);
      const slow: Pick<WakeStages, "slow" | "slowReason" | "kickedAt" | "kicks"> = {};
      for (let kick = 1; !wake.refused && wake.state !== "ready" && kick <= MAX_WAKE_KICKS; kick++) {
        if (slow.slow === undefined) {
          const reason = `resume still ${wake.state} after ${Math.round(slowMs / 1000)} s`;
          slow.slow = await step.do("say-slow", DO_STEP, () => account.wfSlowWake(p.chatId, p.generation, reason));
          slow.slowReason = reason;
        }
        const stopped = await step.do(`kick-stop-${kick}`, PROVIDER_STEP, async () => {
          try {
            await provider.stop(p.sandboxId);
            return true;
          } catch (e) {
            console.warn("cloud wake: stopping a stuck resume failed", failureMessage(e));
            return false;
          }
        });
        if (!stopped) break;
        const state = await pollSandbox(step, provider, p.sandboxId, `kick-stopped-${kick}`, (s) => s === "stopped", 30, "sandbox-archived");
        if (state !== "stopped") break;
        wake = await wakeUp(`wake-up-kick-${kick}`);
        slow.kickedAt = wake.stages.started;
        slow.kicks = kick;
        if (wake.state === "error" || wake.state === "deleted") gone(wake.state);
      }
      const refused =
        wake.refused ??
        (wake.state === "ready" ? undefined : await ensureRunning(step, provider, p.sandboxId, ttlSeconds, "wake", machine));
      if (refused) {
        await step.do("mark-refused", DO_STEP, () => account.wfWakeRefused(p.chatId, p.generation, refused));
        return;
      }
      if (machine) {
        await step.do("record-size", DO_STEP, () => account.wfResumedOn(p.chatId, p.generation, machine));
      }
      const online = () => account.wfOnline(p.chatId, p.generation);
      const stages: WakeStages = { ...wake.stages, ...slow, wakeKind };
      if (wake.stages.engineExit !== 0 && !(await step.do("check-online-first", DO_STEP, online))) {
        stages.engineRetried = await step.do(
          "start-engine",
          { retries: { limit: 2, delay: "5 seconds", backoff: "constant" }, timeout: "2 minutes" },
          async () => {
            try {
              await provider.exec(p.sandboxId, { command: WAKE_OR_START_COMMAND, timeoutSeconds: 60 });
            } catch (e) {
              console.warn("cloud wake: starting the engine failed", String(e));
            }
            return Date.now();
          }
        );
      }
      const onlineMs = 90_000;
      let up = await awaitSignal(step, "online", "", online, Math.min(slowMs, onlineMs));
      if (!up) {
        const reason = `machine up, engine not heard from after ${Math.round(Math.min(slowMs, onlineMs) / 1000)} s`;
        if (stages.slow === undefined) {
          stages.slow = await step.do("say-slow-engine", DO_STEP, () => account.wfSlowWake(p.chatId, p.generation, reason));
          stages.slowReason = reason;
        }
        up = await awaitSignal(step, "online", "-slow", online, Math.max(onlineMs - slowMs, 30_000));
      }
      if (!up) {
        await step.do(
          "restart-engine",
          { retries: { limit: 2, delay: "10 seconds", backoff: "constant" }, timeout: "2 minutes" },
          async () => {
            const result = await providerCall("restart the Cloud engine", () =>
              provider.exec(p.sandboxId, { command: RESTART_ENGINE_COMMAND, timeoutSeconds: 60 })
            );
            return { exitCode: result.exitCode };
          }
        );
        up = await awaitSignal(step, "online", "-2", online, "5 minutes");
      }
      if (!up) {
        throw new NonRetryableError("The Cloud engine didn't come back after waking (no contact within 7 minutes).");
      }
      await step.do("mark-ready", DO_STEP, () => account.wfReady(p.chatId, p.generation, stages));
    } catch (e) {
      const refused = await step.do("read-refusal", PROVIDER_STEP, async (): Promise<SandboxFailure | null> => {
        try {
          return (await requireProvider(this.env, p.provider).get(p.sandboxId)).failure ?? null;
        } catch {
          return null;
        }
      });
      if (refused) {
        await step.do("mark-refused", DO_STEP, () => account.wfWakeRefused(p.chatId, p.generation, refused));
        return;
      }
      await step.do("stop-after-failure", PROVIDER_STEP, async () => {
        try {
          await requireProvider(this.env, p.provider).stop(p.sandboxId);
        } catch (stop) {
          console.warn("cloud wake: stopping after a failed wake failed", String(stop));
        }
        return true;
      });
      await step.do("mark-error", DO_STEP, () => account.wfFailed(p.chatId, p.generation, failureMessage(e)));
    }
  }
}

export class SleepWorkflow extends WorkflowEntrypoint<Env, LifecycleParams> {
  async run(event: WorkflowEvent<LifecycleParams>, step: WorkflowStep): Promise<void> {
    const p = event.payload;
    const account = accountStub(this.env, p);
    try {
      const provider = requireProvider(this.env, p.provider);
      const before = await step.do("state-before", PROVIDER_STEP, async (): Promise<SandboxState | null> => {
        try {
          return (await provider.get(p.sandboxId)).state;
        } catch {
          return null;
        }
      });
      if (before === "stopped" || before === "stopping") {
        if ((await stopSandbox(step, provider, p.sandboxId, "put Cloud to sleep")) === "error") {
          throw new NonRetryableError("The Cloud sandbox is in an error state.");
        }
        await step.do("mark-sleeping", DO_STEP, () => account.wfStopped(p.chatId, p.generation));
        return;
      }
      const supportsWarm = Boolean(provider.capabilities.warmResumeWindowMs);
      const quiesce = await step.do(
        "quiesce-engine",
        { retries: { limit: 1, delay: "5 seconds", backoff: "constant" }, timeout: "2 minutes" },
        async () => {
          try {
            const result = await provider.exec(p.sandboxId, {
              command: supportsWarm ? QUIESCE_PARK_COMMAND : QUIESCE_ENGINE_COMMAND,
              timeoutSeconds: 60
            });
            return { exitCode: result.exitCode, stdout: result.stdout, output: tail(result.stderr || result.stdout) };
          } catch (e) {
            return { exitCode: null, stdout: "", output: failureMessage(e) };
          }
        }
      );
      if (quiesce.exitCode === QUIESCE_BUSY_EXIT && !p.force) {
        await step.do("decline-sleep", DO_STEP, () => account.wfSleepDeclined(p.chatId, p.generation, quiesce.output));
        return;
      }
      const parked = supportsWarm && quiesce.exitCode === 0 && quiesce.stdout.includes("parked");
      if (quiesce.exitCode !== 0) {
        console.warn("cloud sleep: the engine didn't quiesce; stopping it anyway", quiesce.exitCode, quiesce.output);
      }
      if (!parked) {
        await step.do("stop-engine", { retries: { limit: 1, delay: "5 seconds", backoff: "constant" }, timeout: "2 minutes" }, async () => {
          try {
            const result = await provider.exec(p.sandboxId, { command: STOP_ENGINE_COMMAND, timeoutSeconds: 60 });
            return { exitCode: result.exitCode };
          } catch (e) {
            console.warn("cloud sleep: stopping the engine failed; stopping the sandbox anyway", failureMessage(e));
            return { exitCode: null };
          }
        });
      }
      let stopped: "stopped" | "error";
      try {
        stopped = await stopSandbox(step, provider, p.sandboxId, "put Cloud to sleep");
      } catch (stopErr) {
        if (parked) {
          let abortSucceeded = false;
          try {
            await step.do("abort-park", { retries: { limit: 1, delay: "2 seconds", backoff: "constant" }, timeout: "1 minute" }, async () => {
              const res = await provider.exec(p.sandboxId, { command: QUIESCE_ABORT_PARK_COMMAND, timeoutSeconds: 30 });
              if (res.exitCode !== 0) {
                throw new Error(`abort-park exited ${res.exitCode ?? "?"}: ${tail(res.stderr || res.stdout)}`);
              }
              return true;
            });
            abortSucceeded = true;
          } catch (abortErr) {
            console.warn("cloud sleep: aborting park failed; escalating to stop-engine", failureMessage(abortErr));
          }
          if (!abortSucceeded) {
            await step.do("stop-engine-after-abort-fail", { retries: { limit: 1, delay: "2 seconds", backoff: "constant" }, timeout: "1 minute" }, async () => {
              try {
                await provider.exec(p.sandboxId, { command: STOP_ENGINE_COMMAND, timeoutSeconds: 60 });
              } catch (e) {
                console.warn("cloud sleep: stop-engine after abort failure failed", failureMessage(e));
              }
              return true;
            });
          }
        }
        throw stopErr;
      }
      if (stopped === "error") {
        throw new NonRetryableError("The Cloud sandbox is in an error state.");
      }
      await step.do("mark-sleeping", DO_STEP, () => account.wfStopped(p.chatId, p.generation));
    } catch (e) {
      await step.do("mark-error", DO_STEP, () => account.wfFailed(p.chatId, p.generation, failureMessage(e)));
    }
  }
}

export class DeleteWorkflow extends WorkflowEntrypoint<Env, LifecycleParams> {
  async run(event: WorkflowEvent<LifecycleParams>, step: WorkflowStep): Promise<void> {
    const p = event.payload;
    const account = accountStub(this.env, p);
    const ref = { provider: p.provider, sandboxId: p.sandboxId };
    try {
      const provider = requireProvider(this.env, p.provider);
      if ((await readState(step, provider, p.sandboxId, "initial-state")) === "deleted") {
        await step.do("final-usage-gone", DO_STEP, () => account.wfCaptureFinalUsage(p.chatId, p.generation, ref, true));
        await step.do("mark-deleted", DO_STEP, () => account.wfDeleted(p.chatId, p.generation, ref));
        return;
      }
      await stopSandbox(step, provider, p.sandboxId, "stop Cloud before deleting it");
      for (let attempt = 1; attempt <= 6; attempt++) {
        const outcome = await step.do(`final-usage-${attempt}`, { ...DO_STEP, timeout: "2 minutes" }, () =>
          account.wfCaptureFinalUsage(p.chatId, p.generation, ref, attempt === 6)
        );
        if (outcome === "stale") return;
        if (outcome === "final" || attempt === 6) break;
        await step.sleep(`final-usage-wait-${attempt}`, "10 seconds");
      }
      const deleted = await step.do("delete-sandbox", PROVIDER_STEP, async () => {
        try {
          return await provider.delete(p.sandboxId);
        } catch (e) {
          if (e instanceof SandboxError && e.kind === "notFound") return {};
          const failure = classifyFailure(e, "delete the Cloud sandbox");
          throw failure.retryable ? new Error(failure.message) : new NonRetryableError(failure.message);
        }
      });
      await step.do("mark-deleted", DO_STEP, () => account.wfDeleted(p.chatId, p.generation, ref, deleted.operationId));
    } catch (e) {
      await step.do("mark-error", DO_STEP, () => account.wfDeleteFailed(p.chatId, p.generation, failureMessage(e)));
    }
  }
}
