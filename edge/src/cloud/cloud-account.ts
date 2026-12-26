import { DurableObject } from "cloudflare:workers";
import { AUTH_USER_HEADER, type Env } from "../env";
import { encodeHlc } from "../registry-core";
import type { RunnerReach } from "../registry-runner";
import { mintRunnerToken, type RunnerToken } from "../runner-token";
import { cloudIndexStub } from "./cloud-index";
import {
  constantTimeEqual,
  parseEd25519PublicKey,
  randomCode,
  runnerTokenMessage,
  sha256B64url,
  verifyEd25519
} from "./crypto";
import { isBranch, isCheckoutPath, isRepoUrl } from "./install-script";
import {
  RECONCILE_EVERY_MS,
  STARTING_CREDITS,
  addCredits,
  appendLedger,
  creditBreakdown,
  creditRate,
  creditsGranted,
  creditsPerDay,
  ensureBillingTables,
  firstSeen,
  hasGrant,
  listPeriods,
  readBillingState,
  upsertPeriod,
  writeBillingState,
  closeUsageRow,
  ensureMeteringTables,
  listLedger,
  listSandboxes,
  listUsage,
  markSandboxDeleted,
  markSandboxFinal,
  meteringOpen,
  planReconcile,
  recordSandbox,
  recordUsageFailure,
  sandboxType,
  setSandboxType,
  sizeMultiplier,
  summarizeMonth,
  unmeteredCredits,
  upsertUsage,
  type CloudUsage,
  type CreditRate,
  type LedgerEntry,
  type MonthUsage,
  type LedgerEvent,
  type ReconcileTask,
  type SandboxRef
} from "./metering";
import {
  AWAKE_STATES,
  HEARTBEAT_STALE_MS,
  heartbeatStaleMs,
  MACHINES,
  diskLevel,
  idleDecision,
  machineName,
  machineSpec,
  newCloudDeviceId,
  parseMachine,
  refreshDueAt,
  parseIdleMs,
  parseMaxAwake,
  parseTtlSeconds,
  planEviction,
  shouldExtendTtl,
  tokenTimestampCheck,
  workflowInstanceId,
  type CloudState,
  type DiskLevel,
  type MachineSpec,
  type WorkflowKind,
  isUnlimited,
  NO_LIMIT,
  NO_LIMIT_CREDITS
} from "./policy";
import {
  MAX_ACCOUNT_CATALOGS,
  MAX_USAGE_REPORTS,
  isCloudAgent,
  type CloudAgent,
  type PublishedCatalog,
  type PublishedCatalogs,
  type PublishedModel,
  type ReportedUsage,
  type UsageWindow
} from "./models";
import { activeProviderName, sandboxProvider } from "./providers";
import { projectBakeryStub } from "./project-bakery";
import { WAKE_STAGE_TTL_MS, wakeTiming, type EngineTiming, type WakeKind, type WakeStage, type WakeStages, type WakeTrace } from "./wake";
import type { SandboxWebhookEvent } from "./webhooks";
import {
  CREDIT_PACK,
  PLANS,
  StripeError,
  createCheckout,
  createPortal,
  planById,
  type BillingEvent,
  type CheckoutRequest,
  type CreditPack,
  type Plan,
  type StripeEnv,
  type SubscriptionState
} from "./stripe";
import { SandboxError, effectiveTtl, type HostedPortInfo, type SandboxFailure, type SandboxMachine, type SandboxUsage } from "./sandbox-provider";

export interface CloudCaller {
  readonly orgId: string;
  readonly userId: string;
  readonly deviceId?: string;
}

export type CloudAction = "enable" | "wake" | "sleep" | "delete";

const ACTION_OF: Record<WorkflowKind, CloudAction> = {
  provision: "enable",
  wake: "wake",
  sleep: "sleep",
  delete: "delete"
};

export interface CloudStatusView {
  readonly state: CloudState;
  readonly deviceId?: string;
  readonly error?: string;
  readonly failedAction?: CloudAction;
  readonly lastActiveAt?: number;
  readonly awakeSessions: number;
  readonly maxAwakeSessions: number;
  readonly available: boolean;
  readonly credits: number;
  readonly machines: readonly MachineSpec[];
  readonly machine: SandboxMachine;
  readonly reach: RunnerReach;
}

const SUBSCRIBED: ReadonlySet<string> = new Set(["active", "trialing", "past_due"]);

const stripeFailure = (e: unknown): CloudResult<never> => {
  if (e instanceof StripeError) return fail(e.status, e.status === 503 ? "unavailable" : "billing_failed", e.message);
  console.error("billing: Stripe call failed", String(e));
  return fail(502, "billing_failed", "Couldn't reach the payment service; try again.");
};

export interface BillingView {
  readonly available: boolean;
  readonly plan?: Plan & {
    readonly status: string;
    readonly periodEnd: number;
    readonly cancelAtPeriodEnd: boolean;
  };
  readonly credits: {
    readonly monthly: number;
    readonly monthlyTotal: number;
    readonly monthlyEndsAt?: number;
    readonly extra: number;
    readonly total: number;
  };
  readonly plans: readonly Plan[];
  readonly pack: CreditPack;
  readonly hasCustomer: boolean;
  readonly unlimited?: boolean;
}

export interface CloudSessionView {
  readonly chatId: string;
  readonly deviceId: string;
  readonly spaceId: string;
  readonly repo: string;
  readonly path: string;
  readonly state: CloudState;
  readonly error?: string;
  readonly failedAction?: CloudAction;
  readonly lastActiveAt?: number;
  readonly createdAt: number;
  readonly sandbox?: { readonly provider: string; readonly id: string };
  readonly machine: SandboxMachine;
  readonly reach: RunnerReach;
  readonly disk?: { readonly usedGiB: number; readonly capacityGiB: number; readonly level: DiskLevel };
  readonly wakeBlocked?: { readonly reason: "disk_too_small"; readonly neededGiB: number };
  readonly storeRecoveredAt?: number;
  readonly expiresAt?: number;
  readonly stage?: WakeStage;
  readonly keepAwakeUntil?: number;
  readonly warmUntil?: number;
  readonly diskHydrating?: boolean;
  readonly healthCode?: string;
  readonly snapshotName?: string;
  readonly snapshotSha?: string;
  readonly detached?: boolean;
  readonly handoffEpoch?: number;
  readonly sharedSandbox?: boolean;
}

export type CloudResult<T> =
  | { readonly ok: true; readonly value: T }
  | {
      readonly ok: false;
      readonly status: number;
      readonly error: string;
      readonly message: string;
      readonly details?: Readonly<Record<string, string | number>>;
    };

export interface SessionProject {
  readonly cloneUrl: string;
  readonly path: string;
  readonly defaultBranch: string;
}

export interface ProvisionParams {
  readonly orgId: string;
  readonly userId: string;
  readonly chatId: string;
  readonly deviceId: string;
  readonly accountDeviceId: string;
  readonly generation: number;
  readonly provider: string;
  readonly enrollCode: string;
  readonly edgeUrl: string;
  readonly project: SessionProject;
  readonly sandboxId?: string;
  readonly machine?: SandboxMachine;
  readonly snapshotName?: string;
  readonly snapshotSha?: string;
  readonly handoffEpoch?: number;
  readonly forkFromSandboxId?: string;
}

export interface LifecycleParams {
  readonly orgId: string;
  readonly userId: string;
  readonly chatId: string;
  readonly deviceId: string;
  readonly generation: number;
  readonly provider: string;
  readonly sandboxId: string;
  readonly force?: boolean;
  readonly machine?: SandboxMachine;
  readonly wakeKind?: WakeKind;
  readonly warmUntil?: number;
}

export interface EnrollRequest extends CloudCaller {
  readonly deviceId: string;
  readonly code: string;
  readonly publicKey: string;
}

export interface TokenRequest extends CloudCaller {
  readonly deviceId: string;
  readonly ts: number;
  readonly sig: string;
}

export interface Heartbeat {
  readonly activeRuns: number;
  readonly clients: number;
  readonly backgroundRuns?: number;
  readonly waitingRuns?: number;
  readonly diskUsedBytes?: number;
  readonly everySecs?: number;
  readonly storeRecoveredAt?: number;
}

export interface RepoInput {
  readonly fullName: string;
  readonly cloneUrl: string;
  readonly defaultBranch: string;
}

interface SessionRepo extends RepoInput {
  readonly path: string;
}

export interface CloudBillingRow extends MonthUsage {
  readonly orgId?: string;
  readonly userId?: string;
  readonly deviceId?: string;
  readonly errors: readonly string[];
}

interface AccountRecord {
  state: "off" | "ready" | "deleting" | "error";
  generation: number;
  orgId?: string;
  userId?: string;
  deviceId?: string;
  deviceCreatedAt?: number;
  deletingSince?: number;
  error?: string;
  failedAction?: CloudAction;
  nextReconcileAt?: number;
  sweepDevicesAt?: number;
  nextOrphanSweepAt?: number;
  retiredDeviceIds?: string[];
  lastReconcileAt?: number;
  machine?: SandboxMachine;
  reach?: RunnerReach;
  maxAwake?: number;
  maxSessions?: number;
  lastFullReconcileAt?: number;
}

interface SessionRecord {
  chatId: string;
  spaceId: string;
  repo: SessionRepo;
  baseBranch?: string;
  deviceId: string;
  createdAt: number;
  state: CloudState;
  generation: number;
  provider?: string;
  sandboxId?: string;
  runnerKey?: string;
  enrollHash?: string;
  enrolledAt?: number;
  lastTokenTs?: number;
  awaitingOnline?: boolean;
  wakeTrace?: WakeTrace;
  wakeStage?: { stage: WakeStage; at: number };
  lastActiveAt?: number;
  lastHeartbeatAt?: number;
  activeRuns: number;
  clients: number;
  backgroundRuns?: number;
  waitingRuns?: number;
  beatEveryMs?: number;
  lastTtlExtendAt?: number;
  lastProbeAt?: number;
  lastNudgeAt?: number;
  workflow?: { kind: WorkflowKind; id: string };
  pendingWake?: boolean;
  pendingDelete?: boolean;
  deletingSince?: number;
  error?: string;
  failedAction?: CloudAction;
  idleCheckAt?: number;
  awakeSince?: number;
  // Provisioning lineage (also used for wake and grants), independent of registry grouping.
  parentChatId?: string;
  ofSpace?: boolean;
  depth?: number;
  rootChatId?: string;
  treePath?: string;
  maxDepth?: number;
  stackedOn?: string;
  labels?: string[];
  deleteAttempts?: number;
  deleteRetryAt?: number;
  machine?: SandboxMachine;
  pendingMachine?: SandboxMachine;
  reach?: RunnerReach;
  wakeBlocked?: { reason: "disk_too_small"; neededGiB: number };
  storeRecoveredAt?: number;
  disk?: { usedGiB: number; at: number };
  diskHydrating?: boolean;
  lastHydrationProbeAt?: number;
  stoppedAt?: number;
  expiryCheckAt?: number;
  refreshing?: boolean;
  keepAwakeUntil?: number;
  warmUntil?: number;
  healthCode?: string;
  snapshotName?: string;
  snapshotSha?: string;
  detached?: boolean;
  handoffEpoch?: number;
  sharedSandbox?: boolean;
  lastWebhookAt?: number;
}

const ACCOUNT_KEY = "account";
const REACH_IS_THE_PERSONS = "Only you can change what a Cloud thread reaches.";
const REACH_PUSH_TRIES = 5;
const RETIRED_DEVICES_KEPT = 8;
const CREDIT_CHECK_MS = 5 * 60_000;
const SESSION_PREFIX = "session:";
const MODELS_PREFIX = "models:";
const ACCOUNT_CATALOG_PREFIX = "catalog:";
const USAGE_PREFIX = "usage:";
const DELETE_STUCK_MS = 5 * 60_000;
const DELETE_RETRY_MS = [60_000, 5 * 60_000, 15 * 60_000, 60 * 60_000];
const ORPHAN_SWEEP_MS = 10 * 60_000;
const ORPHAN_GRACE_MS = 15 * 60_000;
const REGISTRY_WRITER = "cloud-edge";
const CLOUD_SESSION_CAPABILITY = "cloud-session";
const SWEEP_RETRY_MS = 5 * 60_000;
const GIB = 1024 ** 3;
const MAX_KEEP_AWAKE_HOURS = 4;
const HYDRATION_PROBE_MS = 5 * 60_000;
const EXPIRY_RETRY_MS = 60 * 60_000;
const EXPIRY_NO_ROOM_MS = 15 * 60_000;
const REFRESHES_PER_PASS = 2;
const DATA_EXPIRED_MESSAGE =
  "This machine's files were deleted after it slept for too long. The thread is safe; start a fresh machine to carry on.";
const FULL_NAME_RE = /^[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}$/;
const CLOUD_PROJECTS_ROOT = "/home/user";
const ID_RE = /^[A-Za-z0-9_-]{1,128}$/;

const freshAccount = (generation: number, caller?: CloudCaller): AccountRecord => ({
  state: "off",
  generation,
  ...(caller ? { orgId: caller.orgId, userId: caller.userId } : {})
});

const fail = <T>(
  status: number,
  error: string,
  message: string,
  details?: Readonly<Record<string, string | number>>
): CloudResult<T> => ({
  ok: false,
  status,
  error,
  message,
  ...(details ? { details } : {})
});

const BOAT_RESERVED_PORTS = new Set([22, 6080, 8090, 8911]);
const isBoatReservedPort = (port: number): boolean =>
  BOAT_RESERVED_PORTS.has(port) || (port >= 47984 && port <= 48010);

const DNS_LABEL_RE = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;

export const isHttpsUrl = (raw: string): boolean => {
  if (raw.length === 0 || raw.length > 1024 || /[\s\u0000-\u001f\u007f]/.test(raw)) return false;
  try {
    const parsed = new URL(raw);
    if (parsed.protocol !== "https:") return false;
    if (parsed.username || parsed.password) return false;
    const host = parsed.hostname.toLowerCase();
    if (host === "localhost" || /^\d{1,3}(?:\.\d{1,3}){3}$/.test(host) || host.includes(":")) return false;
    if (!host.endsWith(".on.boat.dev")) return false;
    const sub = host.slice(0, -".on.boat.dev".length);
    if (!sub || sub.startsWith(".") || sub.endsWith(".")) return false;
    const labels = sub.split(".");
    if (!labels.every((label) => DNS_LABEL_RE.test(label))) return false;
    return true;
  } catch {
    return false;
  }
};

const roundGiB = (value: number): number => Math.round(value * 10) / 10;

const explain = (e: unknown): string =>
  e instanceof SandboxError ? `${e.provider} ${e.providerCode}: ${e.message}` : String(e);

export class CloudAccount extends DurableObject<Env> {
  private acct: AccountRecord = freshAccount(0);
  private readonly sessions = new Map<string, SessionRecord>();
  private readonly byDevice = new Map<string, string>();
  private reachChanges: Promise<void> = Promise.resolve();
  private tablesReady = false;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    void ctx.blockConcurrencyWhile(async () => {
      this.acct = (await ctx.storage.get<AccountRecord>(ACCOUNT_KEY)) ?? freshAccount(0);
      for (const [, session] of await ctx.storage.list<SessionRecord>({ prefix: SESSION_PREFIX })) {
        this.sessions.set(session.chatId, session);
        if (!session.sharedSandbox) this.byDevice.set(session.deviceId, session.chatId);
      }
    });
  }

  private sql(): SqlStorage {
    if (!this.tablesReady) {
      ensureMeteringTables(this.ctx.storage.sql);
      ensureBillingTables(this.ctx.storage.sql);
      this.tablesReady = true;
    }
    return this.ctx.storage.sql;
  }

  private async saveAccount(): Promise<void> {
    await this.ctx.storage.put(ACCOUNT_KEY, this.acct);
    await this.armAlarm();
  }

  private async saveSession(s: SessionRecord): Promise<void> {
    await this.ctx.storage.put(`${SESSION_PREFIX}${s.chatId}`, s);
    await this.armAlarm();
  }

  private async dropSession(s: SessionRecord): Promise<void> {
    this.sessions.delete(s.chatId);
    if (!s.sharedSandbox) this.byDevice.delete(s.deviceId);
    await this.ctx.storage.delete(`${SESSION_PREFIX}${s.chatId}`);
    await this.armAlarm();
  }

  private async armAlarm(): Promise<void> {
    const due: number[] = [];
    for (const s of this.sessions.values()) {
      if (s.state === "ready" && s.idleCheckAt !== undefined) due.push(s.idleCheckAt);
      if (s.deleteRetryAt !== undefined) due.push(s.deleteRetryAt);
      if (s.state === "deleting") due.push((s.deletingSince ?? 0) + DELETE_STUCK_MS);
      if (this.awaitingExpiry(s) && s.expiryCheckAt !== undefined) due.push(s.expiryCheckAt);
    }
    if (this.sessions.size > 0) {
      this.acct.nextOrphanSweepAt ??= Date.now() + ORPHAN_SWEEP_MS;
      due.push(this.acct.nextOrphanSweepAt);
    }
    if (this.acct.nextReconcileAt !== undefined) due.push(this.acct.nextReconcileAt);
    if (this.acct.sweepDevicesAt !== undefined) due.push(this.acct.sweepDevicesAt);
    if (due.length === 0) await this.ctx.storage.deleteAlarm();
    else await this.ctx.storage.setAlarm(Math.min(...due));
  }

  private matches(caller: CloudCaller): boolean {
    return this.acct.orgId === caller.orgId && this.acct.userId === caller.userId;
  }

  private bind(caller: CloudCaller): boolean {
    if (this.acct.orgId === undefined) {
      this.acct.orgId = caller.orgId;
      this.acct.userId = caller.userId;
      return true;
    }
    return this.matches(caller);
  }

  private workflowsBound(): boolean {
    const e = this.env;
    return Boolean(e.CLOUD_PROVISION && e.CLOUD_WAKE && e.CLOUD_SLEEP && e.CLOUD_DELETE);
  }

  private providerOf(s: SessionRecord) {
    return sandboxProvider(this.env, s.provider ?? activeProviderName(this.env));
  }

  private idleMs(): number {
    return parseIdleMs(this.env.CLOUD_IDLE_MINUTES);
  }

  private unlimited(userId = this.acct.userId): boolean {
    return isUnlimited(this.env, userId);
  }

  private isOut(now = Date.now()): boolean {
    return !this.unlimited() && this.balance(now) <= 0;
  }

  /** The credits clients show, and hold sends back at none of. */
  private shownCredits(now = Date.now()): number {
    return this.unlimited() ? NO_LIMIT_CREDITS : Math.floor(this.balance(now) * 100) / 100;
  }

  private maxAwake(): number {
    if (this.unlimited()) return NO_LIMIT;
    return this.acct.maxAwake ?? parseMaxAwake(this.env.CLOUD_MAX_AWAKE);
  }

  private ledger(event: LedgerEvent, s?: SessionRecord, extra: Omit<LedgerEntry, "at" | "event"> = {}): void {
    appendLedger(this.sql(), {
      at: Date.now(),
      event,
      ...(s
        ? { chatId: s.chatId, provider: s.provider, sandboxId: s.sandboxId, workflowId: s.workflow?.id }
        : {}),
      ...extra
    });
  }

  private awakeCount(): number {
    let n = 0;
    for (const s of this.sessions.values()) {
      if (!s.sharedSandbox && AWAKE_STATES.has(s.state)) n++;
    }
    return n;
  }

  private accountView(): CloudStatusView {
    const a = this.acct;
    let lastActiveAt: number | undefined;
    for (const s of this.sessions.values()) {
      if (s.lastActiveAt !== undefined && (lastActiveAt === undefined || s.lastActiveAt > lastActiveAt)) {
        lastActiveAt = s.lastActiveAt;
      }
    }
    return {
      state: a.state,
      ...(a.deviceId ? { deviceId: a.deviceId } : {}),
      ...(a.error ? { error: a.error } : {}),
      ...(a.state === "error" && a.failedAction ? { failedAction: a.failedAction } : {}),
      ...(lastActiveAt ? { lastActiveAt } : {}),
      awakeSessions: this.awakeCount(),
      maxAwakeSessions: this.maxAwake(),
      available: true,
      credits: this.shownCredits(),
      machines: MACHINES,
      machine: this.defaultMachine(),
      reach: this.acct.reach ?? "devices"
    };
  }

  private defaultMachine(): SandboxMachine {
    return this.acct.machine ?? parseMachine(this.env.CLOUD_MACHINE);
  }

  private currentMachine(s: SessionRecord): SandboxMachine {
    if (s.machine) return s.machine;
    const recorded =
      s.provider && s.sandboxId && this.acct.orgId
        ? machineName(sandboxType(this.sql(), { provider: s.provider, sandboxId: s.sandboxId }))
        : undefined;
    return recorded ?? this.defaultMachine();
  }

  private shownMachine(s: SessionRecord): SandboxMachine {
    return s.pendingMachine ?? this.currentMachine(s);
  }

  private blockedOnDisk(s: SessionRecord, machine = this.shownMachine(s)): boolean {
    return s.wakeBlocked !== undefined && (machineSpec(machine)?.diskGiB ?? 0) < s.wakeBlocked.neededGiB;
  }

  private retentionMs(s: SessionRecord): number | undefined {
    return this.providerOf(s)?.capabilities.stoppedRetentionMs;
  }

  private awaitingExpiry(s: SessionRecord): boolean {
    return (s.state === "sleeping" || s.state === "error") && Boolean(s.sandboxId) && !s.pendingDelete;
  }

  private expiresAt(s: SessionRecord): number | undefined {
    if (s.stoppedAt === undefined || !(this.awaitingExpiry(s) || s.state === "data_expired")) return undefined;
    const retention = this.retentionMs(s);
    return retention === undefined ? undefined : s.stoppedAt + retention;
  }

  private diskView(s: SessionRecord): CloudSessionView["disk"] {
    const capacityGiB = machineSpec(this.shownMachine(s))?.diskGiB;
    if (!s.disk || capacityGiB === undefined) return undefined;
    return { usedGiB: roundGiB(s.disk.usedGiB), capacityGiB, level: diskLevel(s.disk.usedGiB, capacityGiB) };
  }

  private balance(now = Date.now()): number {
    if (!this.acct.orgId) return 0;
    const credits = this.breakdown(now);
    let unmetered = 0;
    const rate = this.rate();
    let sizes: Map<string, string> | undefined;
    for (const s of this.sessions.values()) {
      if (!AWAKE_STATES.has(s.state)) continue;
      const since = Math.max(s.awakeSince ?? now, this.acct.lastReconcileAt ?? 0);
      sizes ??= new Map(listSandboxes(this.sql()).map((row) => [row.sandboxId, row.type]));
      const type = s.machine ?? (s.sandboxId ? sizes.get(s.sandboxId) : this.acct.machine);
      unmetered += unmeteredCredits(since, now, sizeMultiplier(type), rate);
    }
    return credits.monthly + credits.extra - unmetered;
  }

  private breakdown(now = Date.now()) {
    const sql = this.sql();
    return creditBreakdown(creditsGranted(sql), listPeriods(sql), listUsage(sql), now, this.rate());
  }

  private rate(): CreditRate {
    return creditRate(this.env.CLOUD_CREDIT_SECONDS, this.env.CLOUD_CREDIT_RATE_FROM);
  }

  private outOfCredits(): CloudResult<never> {
    return fail(402, "no_credits", "You're out of Cloud credits. Add more in Settings → Billing.");
  }

  private resolveHostSession(s: SessionRecord): SessionRecord | undefined {
    if (!s.sharedSandbox || !s.parentChatId) return s;
    return this.sessions.get(s.parentChatId);
  }

  /** Resolve the immediate owner's machine, including pre-upgrade shared threads. */
  private parentHost(s: SessionRecord): SessionRecord | undefined {
    const parent = s.parentChatId ? this.sessions.get(s.parentChatId) : undefined;
    return parent && this.resolveHostSession(parent);
  }

  private sessionView(s: SessionRecord): CloudSessionView {
    const disk = this.diskView(s);
    const host = this.resolveHostSession(s);
    const state =
      s.sharedSandbox && s.state !== "deleting" && !s.pendingDelete
        ? (host?.state ?? "error")
        : s.state;
    const expiresAt = this.expiresAt(s.sharedSandbox && host ? host : s);
    const sandboxProviderName = s.sharedSandbox ? host?.provider : s.provider;
    const sandboxId = s.sharedSandbox ? host?.sandboxId : s.sandboxId;
    return {
      chatId: s.chatId,
      deviceId: s.deviceId,
      spaceId: s.spaceId,
      repo: s.repo.fullName,
      path: s.repo.path,
      state,
      ...(s.error ? { error: s.error } : {}),
      ...(state === "error" && s.failedAction ? { failedAction: s.failedAction } : {}),
      ...(s.lastActiveAt ? { lastActiveAt: s.lastActiveAt } : {}),
      createdAt: s.createdAt,
      ...(sandboxProviderName && sandboxId ? { sandbox: { provider: sandboxProviderName, id: sandboxId } } : {}),
      machine: this.shownMachine(s),
      reach: s.reach ?? "devices",
      ...(disk ? { disk } : {}),
      ...(s.wakeStage && Date.now() - s.wakeStage.at < WAKE_STAGE_TTL_MS ? { stage: s.wakeStage.stage } : {}),
      ...(s.wakeBlocked ? { wakeBlocked: { reason: s.wakeBlocked.reason, neededGiB: s.wakeBlocked.neededGiB } } : {}),
      ...(s.storeRecoveredAt === undefined ? {} : { storeRecoveredAt: s.storeRecoveredAt }),
      ...(expiresAt === undefined ? {} : { expiresAt }),
      ...(s.keepAwakeUntil === undefined ? {} : { keepAwakeUntil: s.keepAwakeUntil }),
      ...(s.warmUntil === undefined ? {} : { warmUntil: s.warmUntil }),
      ...(s.diskHydrating === undefined ? {} : { diskHydrating: s.diskHydrating }),
      ...(s.healthCode === undefined ? {} : { healthCode: s.healthCode }),
      ...(s.snapshotName === undefined ? {} : { snapshotName: s.snapshotName }),
      ...(s.snapshotSha === undefined ? {} : { snapshotSha: s.snapshotSha }),
      ...(s.detached ? { detached: true } : {}),
      ...(s.handoffEpoch === undefined ? {} : { handoffEpoch: s.handoffEpoch }),
      ...(s.sharedSandbox ? { sharedSandbox: true } : {})
    };
  }

  private okAccount(): CloudResult<CloudStatusView> {
    return { ok: true, value: this.accountView() };
  }

  private okSession(s: SessionRecord): CloudResult<CloudSessionView> {
    return { ok: true, value: this.sessionView(s) };
  }

  private workflowBinding(kind: WorkflowKind): Workflow | undefined {
    switch (kind) {
      case "provision":
        return this.env.CLOUD_PROVISION;
      case "wake":
        return this.env.CLOUD_WAKE;
      case "sleep":
        return this.env.CLOUD_SLEEP;
      case "delete":
        return this.env.CLOUD_DELETE;
    }
  }

  private register(): void {
    const index = cloudIndexStub(this.env);
    const { orgId, userId, deviceId } = this.acct;
    if (!index || !orgId || !userId) return;
    const sandboxes = listSandboxes(this.sql()).map(({ provider, sandboxId, chatId }) => ({
      provider,
      sandboxId,
      ...(chatId ? { chatId } : {})
    }));
    this.ctx.waitUntil(
      index
        .register({ orgId, userId, deviceId, sandboxes })
        .catch((e: unknown) => console.warn("cloud.index register failed", String(e)))
    );
  }

  private nextReconcile(sql: SqlStorage, now: number): number | undefined {
    if (this.awakeCount() > 0) return now + CREDIT_CHECK_MS;
    return meteringOpen(listSandboxes(sql), listUsage(sql), now) ? now + RECONCILE_EVERY_MS : undefined;
  }

  private scheduleReconcile(at = Date.now() + 1_000): void {
    this.acct.nextReconcileAt = Math.min(this.acct.nextReconcileAt ?? Infinity, at);
  }

  private sendEvent(
    s: SessionRecord,
    kind: WorkflowKind,
    type: "enrolled" | "online" | "sandbox-ready" | "sandbox-archived" | "sandbox-error"
  ): void {
    const workflow = s.workflow;
    const binding = this.workflowBinding(kind);
    if (!workflow || workflow.kind !== kind || !binding) return;
    this.ctx.waitUntil(
      (async () => {
        try {
          const instance = await binding.get(workflow.id);
          await instance.sendEvent({ type, payload: {} });
        } catch (e) {
          console.warn("cloud workflow event failed", type, workflow.id, String(e));
        }
      })()
    );
  }

  private async startWorkflow<P>(
    s: SessionRecord,
    kind: WorkflowKind,
    params: (generation: number) => P
  ): Promise<CloudResult<CloudSessionView>> {
    const binding = this.workflowBinding(kind);
    const generation = ++s.generation;
    const id = workflowInstanceId(kind, s.deviceId, generation);
    s.workflow = { kind, id };
    s.failedAction = undefined;
    await this.saveSession(s);
    if (!binding) return this.failNow(s, ACTION_OF[kind], 503, "unavailable", "Cloud is not configured on this server.");
    try {
      await binding.create({ id, params: params(generation) });
    } catch (e) {
      if (!/exist/i.test(String(e))) {
        console.error("cloud workflow create failed", kind, id, String(e));
        return this.failNow(s, ACTION_OF[kind], 503, "workflow_failed", "Couldn't start the Cloud workflow; try again.");
      }
    }
    return this.okSession(s);
  }

  private async failNow(
    s: SessionRecord,
    action: CloudAction,
    status: number,
    error: string,
    message: string
  ): Promise<CloudResult<CloudSessionView>> {
    if (s.state === "deleting") this.noteDeleteFailure(s);
    s.state = "error";
    s.error = message;
    s.failedAction = action;
    this.ledger("error", s, { detail: message });
    await this.saveSession(s);
    return fail(status, error, message);
  }

  private markReady(s: SessionRecord, now: number): void {
    s.state = "ready";
    s.error = undefined;
    s.failedAction = undefined;
    s.wakeBlocked = undefined;
    s.stoppedAt = undefined;
    s.expiryCheckAt = undefined;
    s.warmUntil = undefined;
    s.healthCode = undefined;
    s.lastActiveAt = now;
    s.idleCheckAt = Math.max(now + this.idleMs(), s.keepAwakeUntil ?? 0);
    this.ledger("ready", s);
    this.scheduleReconcile();
  }

  private markAlive(s: SessionRecord, now: number): void {
    if (s.awaitingOnline) {
      s.awaitingOnline = false;
      if (s.wakeTrace) s.wakeTrace.online = now;
      this.sendEvent(s, "wake", "online");
    }
    if (s.wakeStage?.stage === "slow") s.wakeStage = undefined;
    if (s.state === "sleeping" || (s.state === "error" && !s.pendingDelete)) this.markReady(s, now);
  }

  private async makeRoomFor(threadId: string): Promise<boolean> {
    const now = Date.now();
    const candidates = [...this.sessions.values()].filter((s) => !s.sharedSandbox);
    const plan = planEviction(candidates, threadId, this.maxAwake(), now);
    if (plan === undefined) return false;
    for (const evict of plan) {
      const s = this.sessions.get(evict);
      if (s) await this.beginSleep(s, "evicted to make room for another session");
    }
    return true;
  }

  private tooManyAwake(): CloudResult<never> {
    return fail(
      409,
      "too_many_awake",
      `All ${this.maxAwake()} of your Cloud sessions that may run at once are busy. Wait for one to finish, or put one to sleep.`
    );
  }

  private accountOf(caller: CloudCaller): CloudResult<never> | undefined {
    if (this.acct.orgId !== undefined && !this.matches(caller)) return fail(403, "forbidden", "Not your Cloud.");
    if (this.acct.state !== "ready" || !this.acct.deviceId) {
      return fail(409, "cloud_off", "Cloud isn't enabled. Turn it on in Settings → Cloud.");
    }
    return undefined;
  }

  status(caller: CloudCaller): CloudResult<CloudStatusView> {
    if (this.acct.orgId !== undefined && !this.matches(caller)) return fail(403, "forbidden", "Not your Cloud.");
    return this.okAccount();
  }

  async setDefaultMachine(caller: CloudCaller, machine: SandboxMachine): Promise<CloudResult<CloudStatusView>> {
    if (!this.bind(caller)) return fail(403, "forbidden", "Not your Cloud.");
    this.acct.machine = machine;
    await this.saveAccount();
    return this.okAccount();
  }

  async setDefaultReach(caller: CloudCaller, reach: RunnerReach): Promise<CloudResult<CloudStatusView>> {
    if (caller.deviceId !== undefined) return fail(403, "forbidden", REACH_IS_THE_PERSONS);
    if (!this.bind(caller)) return fail(403, "forbidden", "Not your Cloud.");
    this.acct.reach = reach;
    await this.saveAccount();
    return this.okAccount();
  }

  async setSessionReach(caller: CloudCaller, threadId: string, reach: RunnerReach): Promise<CloudResult<CloudSessionView>> {
    if (caller.deviceId !== undefined) return fail(403, "forbidden", REACH_IS_THE_PERSONS);
    const s = this.session(caller, threadId);
    if ("ok" in s) return s;
    if (s.pendingDelete || s.state === "deleting") return fail(409, "deleting", "That Cloud thread is being deleted.");
    const run = this.reachChanges.then(async (): Promise<CloudResult<CloudSessionView>> => {
      const applied = await this.pushReach(s.deviceId, reach);
      if (applied === "failed") return fail(503, "unavailable", "Couldn't change what this Cloud thread reaches; try again.");
      if (this.sessions.get(threadId) === s) {
        s.reach = reach;
        await this.saveSession(s);
      }
      if (applied === "pending") {
        return fail(503, "unavailable", "This Cloud thread is isolated, but some of its connections are still open; try again.");
      }
      return this.okSession(s);
    });
    this.reachChanges = run.then(
      () => undefined,
      () => undefined
    );
    return run;
  }

  private async pushReach(deviceId: string, reach: RunnerReach): Promise<"applied" | "pending" | "failed"> {
    const { orgId, userId } = this.acct;
    if (!orgId || !userId) return "failed";
    const room = this.env.REGISTRY_ROOMS.get(this.env.REGISTRY_ROOMS.idFromName(`reg1/${orgId}/${userId}`));
    let taken = false;
    for (let attempt = 0; attempt < REACH_PUSH_TRIES; attempt++) {
      try {
        const res = await room.fetch(
          new Request("https://registry/runner-reach", {
            method: "POST",
            headers: { [AUTH_USER_HEADER]: userId, "content-type": "application/json" },
            body: JSON.stringify({ device: deviceId, reach })
          })
        );
        if (!res.ok) throw new Error(`registry ${res.status}`);
        taken = true;
        if (((await res.json()) as { pending?: unknown }).pending === 0) return "applied";
      } catch (e) {
        console.warn("cloud: setting a session's reach failed", deviceId, String(e));
        break;
      }
    }
    return taken ? "pending" : "failed";
  }

  private async forgetReach(deviceId: string): Promise<void> {
    const { orgId, userId } = this.acct;
    if (!orgId || !userId) return;
    const room = this.env.REGISTRY_ROOMS.get(this.env.REGISTRY_ROOMS.idFromName(`reg1/${orgId}/${userId}`));
    try {
      const res = await room.fetch(
        new Request("https://registry/runner-forget", {
          method: "POST",
          headers: { [AUTH_USER_HEADER]: userId, "content-type": "application/json" },
          body: JSON.stringify({ device: deviceId })
        })
      );
      if (!res.ok) throw new Error(`registry ${res.status}`);
    } catch (e) {
      console.warn("cloud: forgetting a deleted session's reach failed", deviceId, String(e));
    }
  }

  async enable(caller: CloudCaller): Promise<CloudResult<CloudStatusView>> {
    if (!this.bind(caller)) return fail(403, "forbidden", "Not your Cloud.");
    const a = this.acct;
    if (a.state === "ready" || a.state === "deleting") return this.okAccount();
    if (!this.workflowsBound() || !sandboxProvider(this.env, activeProviderName(this.env))) {
      return fail(503, "unavailable", "Cloud is not available on this server.");
    }
    if (!a.deviceId) {
      a.deviceId = newCloudDeviceId();
      a.deviceCreatedAt = Date.now();
    }
    a.state = "ready";
    a.error = undefined;
    a.failedAction = undefined;
    const starting = Number(this.env.CLOUD_STARTING_CREDITS ?? "0");
    if (Number.isFinite(starting) && starting > 0 && !hasGrant(this.sql(), STARTING_CREDITS)) {
      addCredits(this.sql(), { at: Date.now(), credits: starting, reason: STARTING_CREDITS });
    }
    await this.saveAccount();
    this.ledger("ready", undefined, { detail: `account ${a.deviceId}` });
    this.register();
    await this.moveConnections(caller, a.deviceId);
    return this.okAccount();
  }

  private async moveConnections(caller: CloudCaller, deviceId: string): Promise<void> {
    const retired = this.acct.retiredDeviceIds ?? [];
    const vault = this.env.VAULT;
    if (retired.length === 0 || !vault) return;
    const user = { userId: caller.userId, orgId: caller.orgId, kind: "user" as const };
    try {
      const status = await vault.status(user);
      if (!status.ok) throw new Error(`${status.error}: ${status.message}`);
      for (const connection of status.value.connections) {
        if (!connection.authorizedDevices.some((id) => retired.includes(id))) continue;
        const devices = [
          ...new Set(connection.authorizedDevices.map((id) => (retired.includes(id) ? deviceId : id)))
        ];
        const moved = await vault.authorize(user, connection.provider, devices);
        if (!moved.ok) throw new Error(`${connection.provider}: ${moved.error}: ${moved.message}`);
      }
      this.acct.retiredDeviceIds = undefined;
      await this.saveAccount();
    } catch (e) {
      console.warn("cloud enable: moving connections to the new Cloud failed", explain(e));
    }
  }

  async destroy(caller: CloudCaller): Promise<CloudResult<CloudStatusView>> {
    if (this.acct.orgId !== undefined && !this.matches(caller)) return fail(403, "forbidden", "Not your Cloud.");
    const a = this.acct;
    if (a.state === "off") return this.okAccount();
    if (a.state === "deleting" && Date.now() - (a.deletingSince ?? 0) < DELETE_STUCK_MS) return this.okAccount();
    a.state = "deleting";
    a.deletingSince = Date.now();
    a.generation++;
    await this.saveAccount();
    if (a.deviceId && this.env.VAULT) {
      try {
        const res = await this.env.VAULT.revokeDevice({ userId: caller.userId, orgId: caller.orgId, kind: "user" }, a.deviceId);
        if (!res.ok && res.error !== "not_found" && res.error !== "device_unknown") {
          console.warn("cloud delete: vault revoke failed", a.deviceId, res.error, res.message);
        }
      } catch (e) {
        console.warn("cloud delete: vault revoke threw", a.deviceId, String(e));
      }
    }
    for (const s of [...this.sessions.values()]) await this.beginDelete(caller, s);
    await this.maybeFinishAccountDelete();
    return this.okAccount();
  }

  private async maybeFinishAccountDelete(): Promise<void> {
    if (this.acct.state !== "deleting" || this.sessions.size > 0) return;
    const { generation, orgId, userId, deviceId, retiredDeviceIds = [], machine, maxAwake, maxSessions } = this.acct;
    this.acct = freshAccount(generation, orgId && userId ? { orgId, userId } : undefined);
    if (machine) this.acct.machine = machine;
    if (maxAwake !== undefined) this.acct.maxAwake = maxAwake;
    if (maxSessions !== undefined) this.acct.maxSessions = maxSessions;
    if (deviceId) this.acct.retiredDeviceIds = [...retiredDeviceIds, deviceId].slice(-RETIRED_DEVICES_KEPT);
    const sql = this.sql();
    const now = Date.now();
    this.acct.nextReconcileAt = this.nextReconcile(sql, now);
    this.register();
    await this.saveAccount();
  }

  listSessions(caller: CloudCaller): CloudResult<{ sessions: CloudSessionView[] }> {
    if (this.acct.orgId !== undefined && !this.matches(caller)) return fail(403, "forbidden", "Not your Cloud.");
    const sessions = [...this.sessions.values()]
      .sort((a, b) => b.createdAt - a.createdAt)
      .map((s) => this.sessionView(s));
    return { ok: true, value: { sessions } };
  }

  async createSession(
    caller: CloudCaller,
    threadId: string,
    spaceId: string,
    repo: RepoInput | undefined,
    edgeUrl: string,
    baseBranch?: string,
    parentThreadId?: string,
    reach: RunnerReach = this.acct.reach ?? "devices",
    options?: {
      readonly lineage?: Pick<SessionRecord, "ofSpace" | "rootChatId" | "depth" | "treePath" | "maxDepth" | "labels" | "stackedOn">;
      readonly handoffEpoch?: number;
      readonly machine?: SandboxMachine;
      readonly forkFromSandboxId?: string;
    }
  ): Promise<CloudResult<CloudSessionView>> {
    const off = this.accountOf(caller);
    if (off) return off;
    if (caller.deviceId !== undefined && parentThreadId === undefined) {
      return fail(403, "forbidden", "A Cloud machine starts only sessions for the thread it hosts.");
    }
    if (!ID_RE.test(threadId)) return fail(400, "bad_request", "Malformed chatId.");
    if (repo ? !ID_RE.test(spaceId) : spaceId !== "" || baseBranch !== undefined) return fail(400, "bad_request", "Malformed spaceId.");
    if (baseBranch !== undefined && !isBranch(baseBranch)) return fail(400, "bad_request", "Malformed branch.");
    const existing = this.sessions.get(threadId);
    if (existing) return this.okSession(existing);
    if (this.isOut()) return this.outOfCredits();
    const live = [...this.sessions.values()].filter((x) => x.state !== "deleting").length;
    if (live >= this.maxSessions()) {
      return fail(429, "too_many_sessions", `You have ${live} Cloud threads. Delete some to start another.`);
    }
    const name = typeof repo?.fullName === "string" ? repo.fullName.split("/")[1] : undefined;
    const root = (this.env.CLOUD_PROJECTS_ROOT ?? CLOUD_PROJECTS_ROOT).replace(/\/+$/, "");
    const path = name ? `${root}/${name}` : CLOUD_PROJECTS_ROOT;
    if (repo && (
      !name ||
      !FULL_NAME_RE.test(repo.fullName) ||
      repo.fullName.split("/").some((part) => part === "." || part === "..") ||
      typeof repo.cloneUrl !== "string" ||
      !isRepoUrl(repo.cloneUrl) ||
      typeof repo.defaultBranch !== "string" ||
      !isBranch(repo.defaultBranch) ||
      !isCheckoutPath(path)
    )) {
      return fail(400, "bad_request", "Expected repo {fullName, cloneUrl (https), defaultBranch}.");
    }
    const providerName = activeProviderName(this.env);
    if (!this.workflowsBound() || !sandboxProvider(this.env, providerName)) {
      return fail(503, "unavailable", "Cloud is not available on this server.");
    }
    if (!(await this.makeRoomFor(threadId))) return this.tooManyAwake();
    if (this.sessions.has(threadId)) return this.okSession(this.sessions.get(threadId)!);
    // Another request may have reserved the last slot while an eviction was in flight.
    if ([...this.sessions.values()].filter((x) => x.state !== "deleting").length >= this.maxSessions()) {
      return fail(429, "too_many_sessions", "Delete a Cloud machine before starting another.");
    }
    if (this.awakeCount() >= this.maxAwake()) return this.tooManyAwake();
    const now = Date.now();
    const s: SessionRecord = {
      chatId: threadId,
      spaceId,
      repo: repo ? { fullName: repo.fullName, cloneUrl: repo.cloneUrl, defaultBranch: repo.defaultBranch, path }
        : { fullName: "", cloneUrl: "", defaultBranch: "", path },
      ...options?.lineage,
      ...(baseBranch !== undefined ? { baseBranch } : {}),
      deviceId: newCloudDeviceId(),
      createdAt: now,
      state: "provisioning",
      generation: now,
      provider: providerName,
      activeRuns: 0,
      clients: 0,
      lastTtlExtendAt: now,
      ...(parentThreadId !== undefined ? { parentChatId: parentThreadId } : {}),
      ...(options?.machine ? { machine: options.machine } : {}),
      ...(options?.handoffEpoch !== undefined ? { handoffEpoch: options.handoffEpoch } : {}),
      reach
    };
    this.sessions.set(threadId, s);
    this.byDevice.set(s.deviceId, threadId);
    if (reach === "isolated" && (await this.pushReach(s.deviceId, reach)) !== "applied") {
      if (this.sessions.get(threadId) === s) this.sessions.delete(threadId);
      this.byDevice.delete(s.deviceId);
      return fail(503, "unavailable", "Couldn't start an isolated Cloud thread; try again.");
    }
    await this.claimDeviceRoom(s.deviceId, caller.userId);
    if (this.isOut()) {
      if (this.sessions.get(threadId) === s) this.sessions.delete(threadId);
      this.byDevice.delete(s.deviceId);
      return this.outOfCredits();
    }
    return this.beginProvision(caller, s, edgeUrl, {
      ...(options?.handoffEpoch !== undefined ? { handoffEpoch: options.handoffEpoch } : {}),
      ...(options?.forkFromSandboxId ? { forkFromSandboxId: options.forkFromSandboxId } : {})
    });
  }

  private noteDeleteFailure(s: SessionRecord): void {
    s.pendingDelete = true;
    const attempts = (s.deleteAttempts ?? 0) + 1;
    s.deleteAttempts = attempts;
    s.deleteRetryAt = Date.now() + DELETE_RETRY_MS[Math.min(attempts, DELETE_RETRY_MS.length) - 1]!;
  }

  private systemCaller(): CloudCaller | undefined {
    const { orgId, userId } = this.acct;
    return orgId && userId ? { orgId, userId } : undefined;
  }

  private async retryDeletes(now: number): Promise<void> {
    const caller = this.systemCaller();
    if (!caller) return;
    for (const s of [...this.sessions.values()]) {
      const due = s.pendingDelete && s.deleteRetryAt !== undefined && now >= s.deleteRetryAt;
      const stuck = s.state === "deleting" && now - (s.deletingSince ?? 0) >= DELETE_STUCK_MS;
      if (due || stuck) {
        this.ledger("delete", s, { detail: stuck ? "resuming a stuck delete" : `retry ${s.deleteAttempts ?? 1}` });
        await this.beginDelete(caller, s);
      }
    }
  }

  private async sweepOrphans(now: number): Promise<void> {
    const caller = this.systemCaller();
    const { orgId, userId } = this.acct;
    if (!caller || !orgId || !userId) return;
    const room = this.env.REGISTRY_ROOMS.get(this.env.REGISTRY_ROOMS.idFromName(`reg1/${orgId}/${userId}`));
    for (const s of [...this.sessions.values()]) {
      if (s.state === "deleting" || s.pendingDelete || now - s.createdAt < ORPHAN_GRACE_MS) continue;
      let host: unknown;
      try {
        const reply = await room.fetch(
          new Request(`https://registry/chat-host?chat=${encodeURIComponent(s.chatId)}`, {
            headers: { [AUTH_USER_HEADER]: userId }
          })
        );
        if (!reply.ok) throw new Error(`HTTP ${reply.status}`);
        host = ((await reply.json()) as { deviceId?: unknown }).deviceId;
      } catch (e) {
        console.warn("cloud: orphan sweep skipped; registry unavailable", String(e));
        return;
      }
      if (host === null || host === undefined) {
        this.ledger("delete", s, { detail: "its thread is gone" });
        await this.beginDelete(caller, s);
      }
    }
  }

  async createChildSession(
    caller: CloudCaller,
    threadId: string,
    parentThreadId: string,
    edgeUrl: string,
    branch?: string,
    config?: Record<string, unknown>,
    childKind?: "side" | "subagent",
    _placement: "shared" | "fresh" = "fresh",
    forkFromParent?: boolean,
    options: { coordinator?: boolean; maxDepth?: number; treePath?: string; labels?: string[]; stackedOn?: string } = {}
  ): Promise<CloudResult<CloudSessionView>> {
    const off = this.accountOf(caller);
    if (off) return off;
    const parent = this.sessions.get(parentThreadId);
    const host = parent && this.resolveHostSession(parent);
    if (caller.deviceId !== undefined && (!host || this.byDevice.get(caller.deviceId) !== host.chatId)) {
      return fail(403, "forbidden", "A Cloud machine starts sessions only for the thread it hosts.");
    }
    if (!parent || !host) return fail(404, "unknown_session", "No Cloud session for the parent thread.");
    if (parent.pendingDelete || parent.state === "deleting" || parent.detached || host.pendingDelete || host.state === "deleting") {
      return fail(409, "unavailable", "The parent Cloud thread is no longer attached.");
    }
    if (!ID_RE.test(threadId)) return fail(400, "bad_request", "Malformed chatId.");
    if (branch !== undefined && !isBranch(branch)) return fail(400, "bad_request", "Malformed branch.");
    const existing = this.sessions.get(threadId);
    if (existing && (existing.parentChatId !== parentThreadId || Boolean(existing.ofSpace) !== Boolean(options.coordinator))) {
      return fail(409, "conflict", "That thread already has a Cloud session.");
    }
    if (!existing) {
      const taken = await this.threadIdTaken(threadId);
      if (taken === undefined) return fail(503, "unavailable", "Couldn't check the thread id; try again.");
      if (taken) return fail(409, "conflict", "That thread id is already in use.");
    }
    let started: CloudResult<CloudSessionView>;
    if (existing) {
      started = this.okSession(existing);
    } else {
      // Legacy "shared" requests still work but always get an independent Boat machine.
      const orgId = caller.orgId;
      const room = this.env.REGISTRY_ROOMS.get(this.env.REGISTRY_ROOMS.idFromName(`reg1/${orgId}/${caller.userId}`));
      const reply = await room.fetch(new Request(`https://registry/chat-host?chat=${encodeURIComponent(parentThreadId)}`, {
        headers: { [AUTH_USER_HEADER]: caller.userId }
      }));
      if (!reply.ok) return fail(503, "unavailable", "Couldn't verify the parent thread.");
      const row = await reply.json() as { role?: string; depth?: number; rootChatId?: string; known?: boolean; deviceId?: string };
      if ((row.known && row.deviceId !== parent.deviceId) || (options.coordinator && row.role !== "coordinator")) {
        return fail(403, "forbidden", "The machine must host the specified parent or Space.");
      }
      const depth = options.coordinator ? 0 : Math.max(parent.depth ?? (parent.parentChatId && !parent.ofSpace ? 1 : 0), row.depth ?? 0) + 1;
      // DelegationPolicy::validated clamps maxDepth to 1..8. A Space member starts its own tree.
      const maxDepth = Math.min(options.maxDepth ?? parent.maxDepth ?? 3, parent.maxDepth ?? 8);
      if (depth > maxDepth) {
        return fail(409, "depth_limit", "The delegation depth limit has been reached.");
      }
      const canFork =
        forkFromParent !== false &&
        Boolean(host.sandboxId) &&
        (host.state === "ready" || host.state === "sleeping") &&
        typeof this.providerOf(host)?.fork === "function";
      const forkFromSandboxId = canFork ? host.sandboxId : undefined;
      started = await this.createSession(
        caller,
        threadId,
        parent.spaceId,
        parent.spaceId ? parent.repo : undefined,
        edgeUrl,
        branch ?? parent.baseBranch,
        parentThreadId,
        host.reach ?? "devices",
        {
          ...(forkFromSandboxId ? { forkFromSandboxId } : {}),
          lineage: {
            labels: options.labels,
            stackedOn: options.stackedOn,
            ...(options.coordinator ? { ofSpace: true } : {
              depth, maxDepth, rootChatId: parent.rootChatId ?? row.rootChatId ?? (parent.ofSpace ? undefined : parent.parentChatId) ?? parentThreadId, treePath: options.treePath
            })
          }
        }
      );
    }
    if (!started.ok) return started;
    const s = this.sessions.get(threadId);
    if (!s || s.parentChatId !== parentThreadId || Boolean(s.ofSpace) !== Boolean(options.coordinator)) {
      return fail(409, "conflict", "That thread already has a Cloud session.");
    }
    if (!(await this.writeChildThreadRow(s, config, branch ?? parent.baseBranch, childKind ?? "subagent"))) {
      return fail(503, "unavailable", "Cloud couldn't publish the thread. Retry with the same thread id.");
    }
    return started;
  }

  private async threadIdTaken(threadId: string): Promise<boolean | undefined> {
    const { orgId, userId } = this.acct;
    if (!orgId || !userId) return undefined;
    const room = this.env.REGISTRY_ROOMS.get(this.env.REGISTRY_ROOMS.idFromName(`reg1/${orgId}/${userId}`));
    try {
      const res = await room.fetch(
        new Request(`https://registry/chat-host?chat=${encodeURIComponent(threadId)}`, { headers: { [AUTH_USER_HEADER]: userId } })
      );
      if (!res.ok) return undefined;
      return ((await res.json()) as { known?: unknown }).known === true;
    } catch {
      return undefined;
    }
  }

  private async writeChildThreadRow(
    s: SessionRecord,
    config: Record<string, unknown> | undefined,
    branch: string | undefined,
    childKind: "side" | "subagent"
  ): Promise<boolean> {
    const { orgId, userId } = this.acct;
    if (!orgId || !userId || !s.parentChatId) return false;
    const room = this.env.REGISTRY_ROOMS.get(this.env.REGISTRY_ROOMS.idFromName(`reg1/${orgId}/${userId}`));
    const headers = { [AUTH_USER_HEADER]: userId };
    const host = await room.fetch(new Request(`https://registry/chat-host?chat=${encodeURIComponent(s.chatId)}`, { headers }));
    if (!host.ok) {
      console.warn("cloud: reading a delegate's thread row failed", s.chatId, host.status);
      return false;
    }
    const row = (await host.json()) as { deviceId?: unknown; known?: unknown };
    if (row.deviceId === s.deviceId) return true;
    if (row.known === true) {
      console.warn("cloud: not writing a delegate's row over an existing thread", s.chatId);
      return false;
    }
    const set: Record<string, unknown> = {
      id: s.chatId,
      deviceId: s.deviceId,
      archived: false,
      cwd: s.repo.path,
      createdAt: Date.now(),
      ...(s.spaceId ? { spaceId: s.spaceId } : {}),
      ...(s.sharedSandbox ? {} : { isolation: "cloud" }),
      ...(s.stackedOn ? { stackedOn: s.stackedOn } : {}),
      ...(s.labels ? { labels: s.labels } : {}),
      ...(s.ofSpace ? { coordinatorId: s.parentChatId } : {
        parentChatId: s.parentChatId, childKind, depth: s.depth, rootChatId: s.rootChatId, treePath: s.treePath
      }),
      roomGen: 2,
      ...(config ? { config } : {}),
      ...(branch ? { branch } : {})
    };
    const push = await room.fetch(
      new Request(`https://registry/push?device=${REGISTRY_WRITER}`, {
        method: "POST",
        headers: { ...headers, "content-type": "application/json" },
        body: JSON.stringify({
          batch: `cloud-child-${s.chatId}-${crypto.randomUUID()}`,
          ops: [{ kind: "chats", id: s.chatId, op: "upsert", set, hlc: encodeHlc(Date.now(), 0, REGISTRY_WRITER) }]
        })
      })
    );
    if (!push.ok) return false;
    const result = await push.json() as { applied?: number };
    return result.applied === 1;
  }

  private async sweepStaleDevices(): Promise<void> {
    const { orgId, userId } = this.acct;
    if (!orgId || !userId) return;
    const room = this.env.REGISTRY_ROOMS.get(this.env.REGISTRY_ROOMS.idFromName(`reg1/${orgId}/${userId}`));
    const headers = { [AUTH_USER_HEADER]: userId };
    try {
      const res = await room.fetch(new Request("https://registry/rows?cursor=0", { headers }));
      if (!res.ok) throw new Error(`reading the registry: HTTP ${res.status}`);
      const { rows } = (await res.json()) as { rows: { kind: string; id: string; deleted: boolean; fields: Record<string, unknown> }[] };
      const stale = rows
        .filter((r) => r.kind === "devices" && !r.deleted && !this.byDevice.has(r.id))
        .filter((r) => Array.isArray(r.fields.capabilities) && r.fields.capabilities.includes(CLOUD_SESSION_CAPABILITY))
        .map((r) => r.id)
        .slice(0, 500);
      if (stale.length > 0) {
        const hlc = encodeHlc(Date.now(), 0, REGISTRY_WRITER);
        const push = await room.fetch(
          new Request(`https://registry/push?device=${REGISTRY_WRITER}`, {
            method: "POST",
            headers: { ...headers, "content-type": "application/json" },
            body: JSON.stringify({
              batch: `cloud-sweep-${crypto.randomUUID()}`,
              ops: stale.map((id) => ({ kind: "devices", id, op: "delete", hlc }))
            })
          })
        );
        if (!push.ok) throw new Error(`removing ${stale.length} device rows: HTTP ${push.status}`);
      }
      this.acct.sweepDevicesAt = undefined;
    } catch (e) {
      console.warn("cloud: sweeping deleted sessions' devices failed; retrying", String(e));
      this.acct.sweepDevicesAt = Date.now() + SWEEP_RETRY_MS;
    }
  }

  private async claimDeviceRoom(deviceId: string, userId: string): Promise<void> {
    const ns = this.env.DEVICE_ROOMS;
    try {
      const res = await ns.get(ns.idFromName(`d2/${deviceId}`)).fetch(
        new Request("https://device/claim", { method: "POST", headers: { [AUTH_USER_HEADER]: userId } })
      );
      if (!res.ok) console.warn("cloud: device room claim failed", deviceId, res.status);
    } catch (e) {
      console.warn("cloud: device room claim threw", deviceId, String(e));
    }
  }

  private async beginProvision(
    caller: CloudCaller,
    s: SessionRecord,
    edgeUrl: string,
    opts?: { readonly handoffEpoch?: number; readonly forkFromSandboxId?: string }
  ): Promise<CloudResult<CloudSessionView>> {
    if (this.isOut()) return this.outOfCredits();
    const project = s.repo;
    const accountDeviceId = this.acct.deviceId;
    if (!project || !accountDeviceId) {
      return this.failNow(s, "enable", 409, "unknown_project", "This session has no repository to clone.");
    }
    const code = randomCode();
    const hash = await sha256B64url(code);
    const cur = this.sessions.get(s.chatId);
    if (cur !== s || (s.state !== "provisioning" && s.state !== "error")) return this.okSession(cur ?? s);
    s.state = "provisioning";
    s.awakeSince = Date.now();
    s.enrollHash = hash;
    s.runnerKey = undefined;
    s.lastTokenTs = undefined;
    s.awaitingOnline = false;
    s.error = undefined;
    s.lastTtlExtendAt = Date.now();
    if (opts?.handoffEpoch !== undefined) s.handoffEpoch = opts.handoffEpoch;
    this.register();
    const { deviceId, sandboxId } = s;
    const provider = s.provider ?? activeProviderName(this.env);
    const machine = s.pendingMachine ?? s.machine ?? this.acct.machine;
    const branch = s.baseBranch ?? project.defaultBranch;
    let snapshotName: string | undefined;
    let snapshotSha: string | undefined;
    if (!sandboxId && project.fullName) {
      const bakery = projectBakeryStub(this.env, caller.orgId, caller.userId);
      if (bakery) {
        try {
          const latest = await bakery.claimForProvision(project.fullName, branch);
          if (latest && (latest.status === "ready" || latest.status === "building") && latest.bakedSha) {
            snapshotName = latest.snapshotName;
            snapshotSha = latest.bakedSha;
            s.snapshotName = snapshotName;
            s.snapshotSha = snapshotSha;
          }
        } catch (e) {
          console.warn("project bakery lookup failed", String(e));
        }
      }
    }
    return this.startWorkflow<ProvisionParams>(s, "provision", (generation) => ({
      orgId: caller.orgId,
      userId: caller.userId,
      chatId: s.chatId,
      deviceId,
      accountDeviceId,
      generation,
      provider,
      enrollCode: code,
      edgeUrl,
      project: { cloneUrl: project.cloneUrl, path: project.path, defaultBranch: branch },
      ...(sandboxId ? { sandboxId } : {}),
      ...(machine ? { machine } : {}),
      ...(snapshotName ? { snapshotName } : {}),
      ...(snapshotSha ? { snapshotSha } : {}),
      ...(s.handoffEpoch !== undefined ? { handoffEpoch: s.handoffEpoch } : {}),
      ...(opts?.forkFromSandboxId ? { forkFromSandboxId: opts.forkFromSandboxId } : {})
    }));
  }

  private lifecycleParams(s: SessionRecord): Omit<LifecycleParams, "generation"> | undefined {
    const { orgId, userId } = this.acct;
    const { chatId: threadId, deviceId, provider, sandboxId } = s;
    return orgId && userId && provider && sandboxId ? { orgId, userId, chatId: threadId, deviceId, provider, sandboxId } : undefined;
  }

  private async beginWake(s: SessionRecord): Promise<CloudResult<CloudSessionView>> {
    const params = this.lifecycleParams(s);
    if (!params) {
      return this.failNow(s, "wake", 409, "no_sandbox", "This session has no machine to wake. Delete its machine and send again.");
    }
    if (this.isOut()) return this.outOfCredits();
    if (!(await this.makeRoomFor(s.chatId))) return this.tooManyAwake();
    const now = Date.now();
    const machine = s.pendingMachine && s.pendingMachine !== this.currentMachine(s) ? s.pendingMachine : undefined;
    const wakeKind: WakeKind = !machine && s.warmUntil !== undefined && now < s.warmUntil ? "warm" : "cold";
    const warmUntil = s.warmUntil;
    s.state = "starting";
    s.awakeSince = now;
    s.awaitingOnline = true;
    s.wakeTrace = s.refreshing
      ? undefined
      : { requested: now, wakeKind, ...(s.stoppedAt === undefined ? {} : { asleepMs: now - s.stoppedAt }) };
    s.pendingWake = false;
    s.error = undefined;
    s.wakeBlocked = undefined;
    s.diskHydrating = true;
    s.lastTtlExtendAt = now;
    this.ledger("wake", s);
    this.scheduleReconcile();
    s.pendingMachine = machine;
    return this.startWorkflow<LifecycleParams>(s, "wake", (generation) => ({
      ...params,
      generation,
      wakeKind,
      ...(warmUntil !== undefined ? { warmUntil } : {}),
      ...(machine ? { machine } : {})
    }));
  }

  private async beginSleep(s: SessionRecord, reason: string, force = false): Promise<CloudResult<CloudSessionView>> {
    const params = this.lifecycleParams(s);
    if (!params) return this.okSession(s);
    s.state = "stopping";
    s.pendingWake = false;
    s.idleCheckAt = undefined;
    this.ledger("sleep", s, { detail: reason });
    return this.startWorkflow<LifecycleParams>(s, "sleep", (generation) => ({ ...params, generation, ...(force ? { force } : {}) }));
  }

  private session(caller: CloudCaller, threadId: string): SessionRecord | CloudResult<never> {
    if (this.acct.orgId !== undefined && !this.matches(caller)) return fail(403, "forbidden", "Not your Cloud.");
    const s = this.sessions.get(threadId);
    if (!s) return fail(404, "unknown_session", "No Cloud session for that thread.");
    if (caller.deviceId !== undefined) {
      const parent = this.byDevice.get(caller.deviceId);
      if (parent === undefined || this.parentHost(s)?.chatId !== parent) {
        return fail(403, "forbidden", "A Cloud machine manages only the sessions it started.");
      }
    }
    return s;
  }

  async wakeSession(
    caller: CloudCaller,
    threadId: string,
    options: { readonly machine?: SandboxMachine; readonly wake?: boolean } = {}
  ): Promise<CloudResult<CloudSessionView>> {
    const s = this.session(caller, threadId);
    if ("ok" in s) return s;
    const host = this.resolveHostSession(s);
    if (!host) return fail(404, "unknown_session", "The parent Cloud session no longer exists.");
    if (host !== s) {
      const res = await this.wakeHostRecord(caller, host, options);
      return res.ok ? this.okSession(s) : res;
    }
    return this.wakeHostRecord(caller, s, options);
  }

  private async wakeHostRecord(
    caller: CloudCaller,
    s: SessionRecord,
    options: { readonly machine?: SandboxMachine; readonly wake?: boolean } = {}
  ): Promise<CloudResult<CloudSessionView>> {
    const { machine } = options;
    if (machine && caller.deviceId !== undefined) {
      return fail(403, "forbidden", "A Cloud machine can't choose a machine size.");
    }
    if (s.pendingDelete || s.state === "deleting") return this.okSession(s);
    if (s.state === "data_expired") return fail(409, "data_expired", DATA_EXPIRED_MESSAGE);
    const target = machine ?? this.shownMachine(s);
    if (this.blockedOnDisk(s, target)) {
      const capacityGiB = machineSpec(target)?.diskGiB ?? 0;
      const neededGiB = s.wakeBlocked!.neededGiB;
      return fail(409, "machine_too_small", `This machine needs ${neededGiB} GiB of disk; a ${target} machine holds ${capacityGiB} GiB.`, {
        machine: target,
        neededGiB,
        capacityGiB
      });
    }
    if (machine && machine !== this.currentMachine(s) && AWAKE_STATES.has(s.state)) {
      return fail(409, "machine_awake", "A machine changes size while it sleeps. Put it to sleep first.");
    }
    if (machine) {
      s.pendingMachine = machine === this.currentMachine(s) ? undefined : machine;
      if (options.wake === false && s.wakeBlocked) {
        s.wakeBlocked = undefined;
        if (s.state === "error") {
          s.state = "sleeping";
          s.error = undefined;
          s.failedAction = undefined;
        }
      }
      await this.saveSession(s);
    }
    if (options.wake === false) return this.okSession(s);
    s.refreshing = false;
    if (s.state === "sleeping" || (s.state === "error" && s.runnerKey)) return this.beginWake(s);
    if (s.state === "error" && !s.runnerKey && this.acct.state === "ready") {
      return this.beginProvision(caller, s, this.env.CLOUD_EDGE_URL ?? "");
    }
    if (s.state === "stopping" && !s.pendingWake) {
      s.pendingWake = true;
      await this.saveSession(s);
    }
    return this.okSession(s);
  }

  async retrySession(caller: CloudCaller, threadId: string, edgeUrl: string, machine?: SandboxMachine): Promise<CloudResult<CloudSessionView>> {
    const s = this.session(caller, threadId);
    if ("ok" in s) return s;
    const host = this.resolveHostSession(s);
    if (!host) return fail(404, "unknown_session", "The parent Cloud session no longer exists.");
    if (host.state === "data_expired") {
      if (caller.deviceId !== undefined) return fail(403, "forbidden", "A Cloud machine can't start a fresh machine.");
      const res = await this.beginFresh(caller, host, edgeUrl, machine);
      return res.ok ? this.okSession(s) : res;
    }
    if (host.state === "error" && !host.runnerKey && !host.pendingDelete) {
      const res = await this.beginProvision(caller, host, edgeUrl);
      return res.ok ? this.okSession(s) : res;
    }
    return this.wakeSession(caller, threadId, machine ? { machine } : {});
  }

  private async beginFresh(
    caller: CloudCaller,
    s: SessionRecord,
    edgeUrl: string,
    machine?: SandboxMachine
  ): Promise<CloudResult<CloudSessionView>> {
    if (this.isOut()) return this.outOfCredits();
    if (!(await this.makeRoomFor(s.chatId))) return this.tooManyAwake();
    if (s.state !== "data_expired") return this.okSession(s);
    const provider = this.providerOf(s);
    const { sandboxId } = s;
    if (sandboxId && s.provider) {
      markSandboxDeleted(this.sql(), { provider: s.provider, sandboxId }, Date.now());
      this.ledger("delete", s, { detail: "its data had expired; starting a fresh machine" });
      if (provider) {
        this.ctx.waitUntil(
          provider.delete(sandboxId).catch((e: unknown) => console.warn("cloud: dropping an expired sandbox failed", sandboxId, explain(e)))
        );
      }
    }
    s.pendingMachine = machine ?? this.currentMachine(s);
    s.sandboxId = undefined;
    s.provider = activeProviderName(this.env);
    s.machine = undefined;
    s.disk = undefined;
    s.diskHydrating = false;
    s.stoppedAt = undefined;
    s.expiryCheckAt = undefined;
    s.state = "provisioning";
    s.error = undefined;
    return this.beginProvision(caller, s, edgeUrl);
  }

  async sleepSession(caller: CloudCaller, threadId: string): Promise<CloudResult<CloudSessionView>> {
    const s = this.session(caller, threadId);
    if ("ok" in s) return s;
    const host = this.resolveHostSession(s);
    if (!host) return fail(404, "unknown_session", "The parent Cloud session no longer exists.");
    if (host.pendingDelete) return this.okSession(s);
    if (host.state === "ready" || (host.state === "error" && host.runnerKey)) {
      const res = await this.beginSleep(host, "user");
      return res.ok ? this.okSession(s) : res;
    }
    if (host.pendingWake) {
      host.pendingWake = false;
      await this.saveSession(host);
    }
    return this.okSession(s);
  }

  async detachToLocal(
    caller: CloudCaller,
    threadId: string,
    options: { readonly force?: boolean } = {}
  ): Promise<CloudResult<{ session: CloudSessionView; deferredSleep: boolean }>> {
    if (caller.deviceId !== undefined) {
      return fail(403, "forbidden", "Only you can detach a Cloud session.");
    }
    const s = this.session(caller, threadId);
    if ("ok" in s) return s;
    if (s.pendingDelete || s.state === "deleting") {
      return fail(409, "deleting", "That Cloud thread is being deleted.");
    }
    s.detached = true;
    s.wakeStage = undefined;
    const hasActiveOnDevice = [...this.sessions.values()].some(
      (other) =>
        !other.pendingDelete &&
        other.state !== "deleting" &&
        other.deviceId === s.deviceId &&
        (other.activeRuns > 0 || (other.backgroundRuns ?? 0) > 0)
    );
    if (!options.force && hasActiveOnDevice) {
      await this.saveSession(s);
      return { ok: true, value: { session: this.sessionView(s), deferredSleep: true } };
    }
    if (!s.sharedSandbox && (s.state === "ready" || (s.state === "error" && s.runnerKey))) {
      await this.beginSleep(s, "detached to local", Boolean(options.force));
    } else {
      await this.saveSession(s);
    }
    return { ok: true, value: { session: this.sessionView(s), deferredSleep: false } };
  }

  async attachLocalChat(
    caller: CloudCaller,
    threadId: string,
    edgeUrl: string,
    options: {
      readonly repo?: RepoInput;
      readonly branch?: string;
      readonly machine?: SandboxMachine;
      readonly reach?: RunnerReach;
      readonly handoffEpoch?: number;
      readonly spaceId?: string;
    } = {}
  ): Promise<CloudResult<{ session: CloudSessionView; reused: boolean }>> {
    if (caller.deviceId !== undefined) {
      return fail(403, "forbidden", "Only you can attach a Cloud session.");
    }
    const off = this.accountOf(caller);
    if (off) return off;
    if (!ID_RE.test(threadId)) return fail(400, "bad_request", "Malformed chatId.");
    if (options.branch !== undefined && !isBranch(options.branch)) return fail(400, "bad_request", "Malformed branch.");
    if (options.spaceId !== undefined && !ID_RE.test(options.spaceId)) return fail(400, "bad_request", "Malformed spaceId.");
    if (
      options.handoffEpoch !== undefined &&
      (typeof options.handoffEpoch !== "number" || !Number.isSafeInteger(options.handoffEpoch) || options.handoffEpoch < 0)
    ) {
      return fail(400, "bad_request", "Bad handoffEpoch.");
    }

    const existing = this.sessions.get(threadId);
    if (existing) {
      const host = this.resolveHostSession(existing);
      if (!host) return fail(404, "unknown_session", "The parent Cloud session no longer exists.");
      if (host.pendingDelete || host.state === "deleting") {
        return fail(409, "deleting", "That Cloud thread is being deleted.");
      }
      if (host.state === "data_expired") {
        return fail(409, "data_expired", DATA_EXPIRED_MESSAGE);
      }
      existing.detached = false;
      if (options.handoffEpoch !== undefined) existing.handoffEpoch = options.handoffEpoch;
      if (options.branch !== undefined) existing.baseBranch = options.branch;
      if (options.spaceId !== undefined) existing.spaceId = options.spaceId;
      await this.saveSession(existing);

      if (host.state === "sleeping" || (host.state === "error" && host.runnerKey) || host.state === "stopping") {
        const woken = await this.wakeSession(caller, threadId, options.machine ? { machine: options.machine } : {});
        if (!woken.ok) return woken;
        return { ok: true, value: { session: woken.value, reused: true } };
      }
      if (host.state === "error" && !host.runnerKey && this.acct.state === "ready") {
        const prov = await this.beginProvision(
          caller,
          host,
          edgeUrl,
          host === existing && options.handoffEpoch !== undefined ? { handoffEpoch: options.handoffEpoch } : {}
        );
        if (!prov.ok) return prov;
        return { ok: true, value: { session: this.sessionView(existing), reused: true } };
      }
      return { ok: true, value: { session: this.sessionView(existing), reused: true } };
    }

    if (!options.repo || !options.spaceId) {
      return fail(400, "bad_request", "Expected repo and spaceId when attaching a thread with no existing Cloud VM.");
    }
    const created = await this.createSession(
      caller,
      threadId,
      options.spaceId,
      options.repo,
      edgeUrl,
      options.branch,
      undefined,
      options.reach,
      {
        ...(options.handoffEpoch !== undefined ? { handoffEpoch: options.handoffEpoch } : {}),
        ...(options.machine ? { machine: options.machine } : {})
      }
    );
    if (!created.ok) return created;
    return { ok: true, value: { session: created.value, reused: false } };
  }

  async keepAwake(caller: CloudCaller, threadId: string, hours = MAX_KEEP_AWAKE_HOURS): Promise<CloudResult<CloudSessionView>> {
    const raw = this.session(caller, threadId);
    if ("ok" in raw) return raw;
    const s = this.resolveHostSession(raw);
    if (!s) return fail(404, "unknown_session", "The parent Cloud session no longer exists.");
    if (s.pendingDelete || s.state === "deleting") return fail(409, "deleting", "That Cloud thread is being deleted.");
    if (typeof hours !== "number" || !Number.isFinite(hours)) {
      return fail(400, "bad_request", `Expected hours: a number between 0 and ${MAX_KEEP_AWAKE_HOURS}.`);
    }
    const now = Date.now();
    if (hours <= 0) {
      s.keepAwakeUntil = undefined;
      if (s.state === "ready") s.idleCheckAt = Math.max(s.lastActiveAt ?? now, now) + this.idleMs();
      await this.saveSession(s);
      return this.okSession(raw);
    }
    if (this.isOut(now)) return this.outOfCredits();
    const clampedHours = Math.min(hours, MAX_KEEP_AWAKE_HOURS);
    const until = now + Math.round(clampedHours * 3_600_000);
    s.keepAwakeUntil = until;
    s.idleCheckAt = Math.max(s.idleCheckAt ?? 0, until);
    this.ledger("keep_awake", s, { detail: `${clampedHours}h` });
    const provider = this.providerOf(s);
    if (provider && s.sandboxId) {
      const configuredTtl = parseTtlSeconds(this.env.CLOUD_TTL_SECONDS) ?? 0;
      const ttlSeconds = effectiveTtl(provider.capabilities, Math.max(configuredTtl, Math.ceil(clampedHours * 3600)));
      if (ttlSeconds !== null) {
        s.lastTtlExtendAt = now;
        const sandboxId = s.sandboxId;
        this.ctx.waitUntil(
          provider.extendTtl(sandboxId, ttlSeconds).catch((e: unknown) => console.warn("cloud keep-awake ttl extend failed", explain(e)))
        );
      }
    }
    await this.saveSession(s);
    return this.okSession(raw);
  }

  async hostPort(caller: CloudCaller, threadId: string, port: number, title?: string): Promise<CloudResult<HostedPortInfo>> {
    if (this.acct.orgId !== undefined && !this.matches(caller)) return fail(403, "forbidden", "Not your Cloud.");
    const s = this.sessions.get(threadId);
    if (!s) return fail(404, "unknown_session", "No Cloud session for that thread.");
    const host = this.resolveHostSession(s);
    if (!host) return fail(404, "unknown_session", "The parent Cloud session no longer exists.");
    // Allowed for the user or strictly that session's own runner.
    if (caller.deviceId !== undefined && caller.deviceId !== host.deviceId) {
      return fail(403, "forbidden", "A Cloud machine may only publish preview ports for its own session.");
    }
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      return fail(400, "bad_request", "Expected port: an integer between 1 and 65535.");
    }
    if (isBoatReservedPort(port)) {
      return fail(400, "reserved_port", `Port ${port} is reserved by Boat and cannot be published.`);
    }
    if (caller.deviceId !== undefined && port < 1024) {
      return fail(403, "forbidden", "Runners cannot publish privileged ports below 1024.");
    }
    if (!host.sandboxId) return fail(409, "no_sandbox", "This session has no active sandbox.");
    const provider = this.providerOf(host);
    if (!provider) {
      return fail(503, "unavailable", "Cloud is not configured on this server.");
    }
    try {
      const hosted = await provider.hostPort(host.sandboxId, port, { localhost: true, ...(title ? { title } : {}) });
      if (!isHttpsUrl(hosted.url)) {
        return fail(502, "host_port_failed", "Provider returned a non-HTTPS hosted port URL.");
      }
      return { ok: true, value: hosted };
    } catch (e) {
      return fail(502, "host_port_failed", explain(e));
    }
  }

  async onSandboxWebhook(event: SandboxWebhookEvent): Promise<{ readonly handled: boolean }> {
    const s =
      (event.chatId ? this.sessions.get(event.chatId) : undefined) ??
      [...this.sessions.values()].find((candidate) => candidate.sandboxId === event.sandboxId);
    if (!s || s.sandboxId !== event.sandboxId) return { handled: false };
    const now = Date.now();
    const isLifecycleEvent =
      event.type === "sandbox.ready" || event.type === "sandbox.hydrated" || event.type === "sandbox.archived";
    if (event.createdAt !== undefined) {
      if (isLifecycleEvent && event.createdAt < (s.awakeSince ?? 0)) {
        return { handled: false };
      }
      if (event.createdAt < (s.lastWebhookAt ?? 0)) {
        return { handled: false };
      }
    }
    switch (event.type) {
      case "sandbox.ready":
        s.healthCode = undefined;
        s.warmUntil = undefined;
        if (s.workflow?.kind === "wake") this.sendEvent(s, "wake", "sandbox-ready");
        if (s.workflow?.kind === "provision") this.sendEvent(s, "provision", "sandbox-ready");
        break;
      case "sandbox.archived": {
        if (s.state === "ready" && event.createdAt === undefined) {
          const provider = this.providerOf(s);
          if (!provider) return { handled: false };
          try {
            const info = await provider.get(s.sandboxId);
            if (info.state !== "stopped") return { handled: false };
          } catch {
            return { handled: false };
          }
          const cur = this.sessions.get(s.chatId);
          if (cur !== s || cur.sandboxId !== event.sandboxId || cur.pendingDelete || cur.state === "deleting") {
            return { handled: false };
          }
        }
        if (s.workflow?.kind === "sleep") this.sendEvent(s, "sleep", "sandbox-archived");
        else if (s.workflow?.kind === "delete") this.sendEvent(s, "delete", "sandbox-archived");
        else if (s.workflow?.kind === "wake") this.sendEvent(s, "wake", "sandbox-archived");
        if (s.state === "ready") {
          const stopAt = event.createdAt ?? now;
          s.state = "sleeping";
          s.awakeSince = undefined;
          s.idleCheckAt = undefined;
          s.activeRuns = 0;
          s.clients = 0;
          s.backgroundRuns = 0;
          s.waitingRuns = 0;
          s.beatEveryMs = undefined;
          s.awaitingOnline = false;
          s.wakeTrace = undefined;
          s.wakeStage = undefined;
          this.noteStopped(s, stopAt);
          const warmWindow = this.providerOf(s)?.capabilities.warmResumeWindowMs;
          const warmUntil = warmWindow !== undefined ? stopAt + warmWindow : undefined;
          s.warmUntil = warmUntil !== undefined && warmUntil > now ? warmUntil : undefined;
          this.ledger("stop", s, { detail: "stopped by webhook (sandbox.archived)" });
          this.scheduleReconcile();
        }
        break;
      }
      case "sandbox.hydrated":
        s.diskHydrating = false;
        break;
      case "sandbox.degraded":
        s.healthCode = event.healthCode ?? event.reason ?? "degraded";
        break;
      case "sandbox.recovered":
        s.healthCode = undefined;
        break;
      case "sandbox.error":
        if (event.reason) s.healthCode = event.healthCode ?? event.reason;
        if (s.workflow) this.sendEvent(s, s.workflow.kind, "sandbox-error");
        break;
    }
    if (event.createdAt !== undefined) {
      s.lastWebhookAt = Math.max(s.lastWebhookAt ?? 0, event.createdAt);
    }
    await this.saveSession(s);
    await this.saveAccount();
    return { handled: true };
  }

  async deleteSession(caller: CloudCaller, threadId: string): Promise<CloudResult<CloudSessionView>> {
    const s = this.session(caller, threadId);
    if ("ok" in s) return s;
    return this.beginDelete(caller, s);
  }

  private async beginDelete(caller: CloudCaller, s: SessionRecord): Promise<CloudResult<CloudSessionView>> {
    if (s.state === "deleting" && Date.now() - (s.deletingSince ?? 0) < DELETE_STUCK_MS) return this.okSession(s);
    const { workflow } = s;
    const params = this.lifecycleParams(s);
    s.state = "deleting";
    s.deletingSince = Date.now();
    s.deleteRetryAt = undefined;
    s.generation++;
    s.runnerKey = undefined;
    s.enrollHash = undefined;
    s.awaitingOnline = false;
    s.pendingWake = false;
    s.pendingDelete = false;
    s.idleCheckAt = undefined;
    s.error = undefined;
    s.failedAction = undefined;
    await this.saveSession(s);

    const creating = workflow?.kind === "provision" && !params;
    if (workflow && !creating) {
      try {
        const instance = await this.workflowBinding(workflow.kind)?.get(workflow.id);
        const { status } = (await instance?.status()) ?? { status: "complete" };
        if (!["complete", "errored", "terminated"].includes(status)) await instance?.terminate();
      } catch (e) {
        console.warn("cloud delete: terminate failed", workflow.id, String(e));
      }
    }
    if (!s.sharedSandbox && this.env.VAULT) {
      try {
        const res = await this.env.VAULT.revokeDevice({ userId: caller.userId, orgId: caller.orgId, kind: "user" }, s.deviceId);
        if (!res.ok && res.error !== "not_found" && res.error !== "device_unknown") {
          console.warn("cloud delete: vault revoke failed", s.deviceId, res.error, res.message);
        }
      } catch (e) {
        console.warn("cloud delete: vault revoke threw", s.deviceId, String(e));
      }
    }
    if (!params) {
      if (!s.sharedSandbox) {
        const sharedChildren = [...this.sessions.values()].filter(
          (child) => child.sharedSandbox && child.parentChatId === s.chatId
        );
        for (const child of sharedChildren) await this.finishSessionDelete(child);
      }
      await this.finishSessionDelete(s);
      return { ok: true, value: { ...this.sessionView(s), state: "off" } };
    }
    if (!s.sharedSandbox) {
      const sharedChildren = [...this.sessions.values()].filter(
        (child) => child.sharedSandbox && child.parentChatId === s.chatId
      );
      for (const child of sharedChildren) await this.finishSessionDelete(child);
    }
    return this.startWorkflow<LifecycleParams>(s, "delete", (generation) => ({ ...params, generation }));
  }

  private async finishSessionDelete(s: SessionRecord): Promise<void> {
    await this.dropSession(s);
    if (!s.sharedSandbox) {
      await this.forgetReach(s.deviceId);
      await this.sweepStaleDevices();
    }
    const sql = this.sql();
    const now = Date.now();
    this.acct.nextReconcileAt = meteringOpen(listSandboxes(sql), listUsage(sql), now)
      ? Math.min(this.acct.nextReconcileAt ?? Infinity, now + RECONCILE_EVERY_MS)
      : this.acct.nextReconcileAt;
    this.register();
    await this.saveAccount();
    await this.maybeFinishAccountDelete();
  }

  async autoWake(caller: CloudCaller, deviceId: string, edgeUrl?: string): Promise<boolean> {
    const threadId = this.byDevice.get(deviceId);
    const s = threadId ? this.sessions.get(threadId) : undefined;
    if (!s || !this.matches(caller) || s.pendingDelete || s.state === "deleting") return false;
    const hasLiveSharedChild = [...this.sessions.values()].some(
      (child) =>
        child.sharedSandbox &&
        child.parentChatId === s.chatId &&
        !child.detached &&
        !child.pendingDelete &&
        child.state !== "deleting"
    );
    if (s.detached && !hasLiveSharedChild) return false;
    if (caller.deviceId !== undefined) {
      const from = this.sessionByDevice(caller.deviceId);
      if (!from || ((from.reach ?? "devices") === "isolated" && this.parentHost(s)?.chatId !== from.chatId)) return false;
    }
    if (s.state === "ready") {
      const now = Date.now();
      s.lastNudgeAt = now;
      s.idleCheckAt = Math.min(s.idleCheckAt ?? Infinity, now + HEARTBEAT_STALE_MS);
      await this.saveSession(s);
    }
    return this.wake(s, edgeUrl, hasLiveSharedChild);
  }

  private async wake(s: SessionRecord, edgeUrl = this.env.CLOUD_EDGE_URL, allowDetached = false): Promise<boolean> {
    if (s.detached && !allowDetached) return false;
    s.refreshing = false;
    if (this.blockedOnDisk(s)) return false;
    if (s.state === "sleeping") return (await this.beginWake(s)).ok;
    if (s.state === "error") {
      if (s.runnerKey) return (await this.beginWake(s)).ok;
      const caller = this.systemCaller();
      return caller && edgeUrl ? (await this.beginProvision(caller, s, edgeUrl)).ok : false;
    }
    if (s.state === "stopping") {
      if (!s.pendingWake) {
        s.pendingWake = true;
        await this.saveSession(s);
      }
      return true;
    }
    const now = Date.now();
    const silentSince = s.lastHeartbeatAt ?? s.lastActiveAt ?? now;
    if (s.state !== "ready" || !s.sandboxId || now - silentSince < HEARTBEAT_STALE_MS) return false;
    if (now - (s.lastProbeAt ?? 0) < 60_000) return false;
    s.lastProbeAt = now;
    await this.saveSession(s);
    const provider = this.providerOf(s);
    if (!provider) return false;
    try {
      const sandbox = await provider.get(s.sandboxId);
      if (sandbox.state !== "stopped" || s.state !== "ready") return false;
      s.state = "sleeping";
      s.awakeSince = undefined;
      this.noteStopped(s, sandbox.stoppedAt ?? now);
      this.ledger("stop", s, { detail: "stopped by the provider (auto-stop)" });
      this.scheduleReconcile();
      return (await this.beginWake(s)).ok;
    } catch (e) {
      console.warn("cloud auto-wake probe failed", explain(e));
      return false;
    }
  }

  private sessionByDevice(deviceId: string): SessionRecord | undefined {
    const threadId = this.byDevice.get(deviceId);
    return threadId ? this.sessions.get(threadId) : undefined;
  }

  async enroll(req: EnrollRequest): Promise<CloudResult<{ ok: true }>> {
    const s = this.sessionByDevice(req.deviceId);
    const live = s && s.state !== "off" && s.state !== "deleting" && !s.pendingDelete;
    if (!s || !live || !this.matches(req) || !this.acct.deviceId) {
      return fail(404, "unknown_device", "Unknown Cloud device.");
    }
    if (!parseEd25519PublicKey(req.publicKey)) {
      return fail(400, "bad_request", "publicKey must be a raw 32-byte Ed25519 key, base64url.");
    }
    const okReply = { ok: true as const, value: { ok: true as const } };
    if (!s.enrollHash) {
      return s.runnerKey === req.publicKey ? okReply : fail(409, "code_used", "Enrollment code already used.");
    }
    const hash = await sha256B64url(req.code);
    if (!s.enrollHash || !constantTimeEqual(hash, s.enrollHash)) {
      return s.runnerKey === req.publicKey ? okReply : fail(403, "bad_code", "Invalid enrollment code.");
    }
    if (this.env.VAULT) {
      try {
        const res = await this.env.VAULT.enrollDevice(
          { userId: req.userId, orgId: req.orgId, kind: "user" },
          { deviceId: req.deviceId, kind: "cloud", publicKey: req.publicKey, parentId: this.acct.deviceId }
        );
        if (!res.ok) {
          return fail(res.status >= 500 ? 503 : 502, `vault_${res.error}`, `Vault enrollment failed: ${res.message}`);
        }
      } catch (e) {
        console.warn("cloud enroll: vault unreachable", String(e));
        return fail(503, "vault_unavailable", "The credential vault is unavailable; retry.");
      }
    }
    const cur = this.sessionByDevice(req.deviceId);
    if (cur !== s || s.enrollHash !== hash) {
      return s.runnerKey === req.publicKey ? okReply : fail(409, "code_used", "Enrollment code already used.");
    }
    const now = Date.now();
    s.runnerKey = req.publicKey;
    s.enrollHash = undefined;
    s.enrolledAt = now;
    s.lastTokenTs = undefined;
    if (s.state === "error") this.markReady(s, now);
    else this.sendEvent(s, "provision", "enrolled");
    await this.saveSession(s);
    await this.saveAccount();
    return okReply;
  }

  async token(req: TokenRequest): Promise<CloudResult<RunnerToken>> {
    const s = this.sessionByDevice(req.deviceId);
    const key = s?.runnerKey;
    if (!s || !key || !this.matches(req) || s.state === "deleting" || !this.acct.deviceId) {
      return fail(403, "revoked", "This Cloud device is not enrolled.");
    }
    const now = Date.now();
    const pre = tokenTimestampCheck(req.ts, s.lastTokenTs, now);
    if (pre !== "ok") return fail(401, pre, pre === "stale" ? "Timestamp outside ±120 s." : "Timestamp replayed.");
    const message = runnerTokenMessage(req.orgId, req.userId, req.deviceId, req.ts);
    if (!(await verifyEd25519(key, message, req.sig))) {
      return fail(401, "bad_signature", "Bad signature.");
    }
    if (this.sessionByDevice(req.deviceId) !== s || s.runnerKey !== key) {
      return fail(403, "revoked", "This Cloud device is not enrolled.");
    }
    if (tokenTimestampCheck(req.ts, s.lastTokenTs, now) !== "ok") return fail(401, "replay", "Timestamp replayed.");
    s.lastTokenTs = req.ts;
    this.markAlive(s, now);
    await this.saveSession(s);
    await this.saveAccount();
    const token = await mintRunnerToken(
      this.env,
      { userId: req.userId, orgId: req.orgId, deviceId: req.deviceId, accountDeviceId: this.acct.deviceId },
      now
    );
    return token ? { ok: true, value: token } : fail(503, "unavailable", "Runner tokens are not configured.");
  }

  async repoOfDevice(caller: CloudCaller, deviceId: string): Promise<string | undefined> {
    if (!this.matches(caller)) return undefined;
    return this.sessionByDevice(deviceId)?.repo.fullName || undefined;
  }

  // A runner token can outlive the session that minted it. Recheck the
  // current enrollment before serving private files or scheduling work.
  workspaceRunner(caller: CloudCaller & { deviceId: string; accountDeviceId: string }): boolean {
    if (!this.matches(caller) || this.acct.deviceId !== caller.accountDeviceId) return false;
    const s = this.sessionByDevice(caller.deviceId);
    return Boolean(s?.runnerKey && !s.pendingDelete && !s.detached && s.state !== "off" && s.state !== "deleting");
  }

  sessionForRunnerDevice(
    caller: CloudCaller & { deviceId: string }
  ): { readonly repoFullName: string; readonly cloneUrl: string; readonly baseBranch: string } | undefined {
    if (!this.matches(caller)) return undefined;
    const s = this.sessionByDevice(caller.deviceId);
    if (!s || !s.repo.fullName || s.pendingDelete || s.state === "deleting") return undefined;
    return {
      repoFullName: s.repo.fullName,
      cloneUrl: s.repo.cloneUrl,
      baseBranch: s.baseBranch ?? s.repo.defaultBranch
    };
  }

  hasHandoffTarget(caller: CloudCaller & { deviceId: string }, chatId: string, epoch: number): boolean {
    if (!this.matches(caller)) return false;
    const s = this.sessions.get(chatId);
    if (!s || s.pendingDelete || s.state === "deleting") return false;
    return s.deviceId === caller.deviceId && s.handoffEpoch === epoch;
  }

  async wakeTimingReport(runner: CloudCaller & { deviceId: string }, engine: EngineTiming): Promise<CloudResult<{ ok: true }>> {
    const s = this.sessionByDevice(runner.deviceId);
    if (!s || !s.runnerKey || !this.matches(runner)) {
      return fail(403, "revoked", "This Cloud device is not enrolled.");
    }
    s.wakeStage = undefined;
    const trace = s.wakeTrace;
    if (trace && !trace.engine) {
      if (trace.stages) {
        s.wakeTrace = undefined;
        this.recordWakeTiming(s, trace, engine);
      } else {
        trace.engine = engine;
      }
      await this.saveSession(s);
    }
    return { ok: true, value: { ok: true } };
  }

  async wakeStage(runner: CloudCaller & { deviceId: string }, stage: WakeStage | null): Promise<CloudResult<{ ok: true }>> {
    const s = this.sessionByDevice(runner.deviceId);
    if (!s || !s.runnerKey || !this.matches(runner)) {
      return fail(403, "revoked", "This Cloud device is not enrolled.");
    }
    s.wakeStage = stage ? { stage, at: Date.now() } : undefined;
    await this.saveSession(s);
    return { ok: true, value: { ok: true } };
  }

  private recordWakeTiming(s: SessionRecord, trace: WakeTrace, engine?: EngineTiming): void {
    const timing = wakeTiming(trace, engine);
    this.ledger("wake_timing", s, { detail: JSON.stringify(timing) });
    console.info(JSON.stringify({ event: "cloud.wake_timing", chatId: s.chatId, complete: engine !== undefined, ...timing }));
  }

  async parentDeviceOf(caller: CloudCaller, deviceId: string): Promise<string | undefined> {
    if (!this.matches(caller)) return undefined;
    const parent = this.sessionByDevice(deviceId)?.parentChatId;
    return parent === undefined ? undefined : this.sessions.get(parent)?.deviceId;
  }

  async publishModels(
    runner: CloudCaller & { deviceId: string },
    agent: CloudAgent,
    models: readonly PublishedModel[],
    credential: string,
    accounts?: string
  ): Promise<CloudResult<{ ok: true }>> {
    const s = this.sessionByDevice(runner.deviceId);
    if (!s || !s.runnerKey || !this.matches(runner)) {
      return fail(403, "revoked", "This Cloud device is not enrolled.");
    }
    const catalog: PublishedCatalog = { models, credential, at: Date.now(), ...(accounts ? { accounts } : {}) };
    await this.ctx.storage.put(`${MODELS_PREFIX}${agent}`, catalog);
    if (accounts) await this.keepAccountCatalog(agent, catalog, accounts);
    return { ok: true, value: { ok: true } };
  }

  async publishAccountModels(
    caller: CloudCaller,
    agent: CloudAgent,
    models: readonly PublishedModel[],
    accounts: string
  ): Promise<CloudResult<{ ok: true }>> {
    if (!this.matches(caller)) return fail(403, "forbidden", "Not this account's.");
    const catalog: PublishedCatalog = { models, credential: "sign-in", at: Date.now(), accounts };
    await this.keepAccountCatalog(agent, catalog, accounts);
    if (!(await this.ctx.storage.get(`${MODELS_PREFIX}${agent}`))) {
      await this.ctx.storage.put(`${MODELS_PREFIX}${agent}`, catalog);
    }
    return { ok: true, value: { ok: true } };
  }

  async reportUsage(
    runner: CloudCaller & { deviceId: string },
    account: string,
    windows: readonly UsageWindow[],
    planLabel?: string
  ): Promise<CloudResult<{ ok: true }>> {
    const s = this.sessionByDevice(runner.deviceId);
    if (!s || !s.runnerKey || !this.matches(runner)) {
      return fail(403, "revoked", "This Cloud device is not enrolled.");
    }
    const report: ReportedUsage = { windows, at: Date.now(), ...(planLabel ? { planLabel } : {}) };
    await this.ctx.storage.put(`${USAGE_PREFIX}${account}`, report);
    const kept = [...(await this.ctx.storage.list<ReportedUsage>({ prefix: USAGE_PREFIX }))].sort(([, a], [, b]) => b.at - a.at);
    const stale = kept.slice(MAX_USAGE_REPORTS).map(([key]) => key);
    if (stale.length > 0) await this.ctx.storage.delete(stale);
    return { ok: true, value: { ok: true } };
  }

  /**
   * Account deletion, after `destroy` has torn every session down: drop the
   * agent account usage reports and model catalogs (keyed by agent account
   * identity). Metering, credits and billing state stay, since billing records
   * are kept as long as tax and accounting law requires.
   */
  async forgetPersonalData(caller: CloudCaller): Promise<{ readonly sessionsLeft: number; readonly forgotten: number }> {
    if (this.acct.orgId !== undefined && !this.matches(caller)) return { sessionsLeft: 0, forgotten: 0 };
    const keys: string[] = [];
    for (const prefix of [USAGE_PREFIX, MODELS_PREFIX, ACCOUNT_CATALOG_PREFIX]) {
      keys.push(...(await this.ctx.storage.list({ prefix })).keys());
    }
    for (let i = 0; i < keys.length; i += 128) await this.ctx.storage.delete(keys.slice(i, i + 128));
    return { sessionsLeft: this.sessions.size, forgotten: keys.length };
  }

  async reportedUsage(caller: CloudCaller): Promise<Record<string, ReportedUsage>> {
    const out: Record<string, ReportedUsage> = {};
    if (!this.matches(caller)) return out;
    for (const [key, report] of await this.ctx.storage.list<ReportedUsage>({ prefix: USAGE_PREFIX })) {
      out[key.slice(USAGE_PREFIX.length)] = report;
    }
    return out;
  }

  private async keepAccountCatalog(agent: CloudAgent, catalog: PublishedCatalog, accounts: string): Promise<void> {
    const prefix = `${ACCOUNT_CATALOG_PREFIX}${agent}|`;
    await this.ctx.storage.put(`${prefix}${accounts}`, catalog);
    const kept = [...(await this.ctx.storage.list<PublishedCatalog>({ prefix }))].sort(([, a], [, b]) => b.at - a.at);
    const stale = kept.slice(MAX_ACCOUNT_CATALOGS).map(([key]) => key);
    if (stale.length > 0) await this.ctx.storage.delete(stale);
  }

  async publishedModels(caller: CloudCaller): Promise<PublishedCatalogs> {
    const latest: Partial<Record<CloudAgent, PublishedCatalog>> = {};
    const byAccount: Partial<Record<CloudAgent, PublishedCatalog[]>> = {};
    if (!this.matches(caller)) return { latest, byAccount };
    for (const [key, catalog] of await this.ctx.storage.list<PublishedCatalog>({ prefix: MODELS_PREFIX })) {
      const agent = key.slice(MODELS_PREFIX.length);
      if (isCloudAgent(agent)) latest[agent] = catalog;
    }
    for (const [key, catalog] of await this.ctx.storage.list<PublishedCatalog>({ prefix: ACCOUNT_CATALOG_PREFIX })) {
      const agent = key.slice(ACCOUNT_CATALOG_PREFIX.length).split("|")[0];
      if (isCloudAgent(agent)) (byAccount[agent] ??= []).push(catalog);
    }
    return { latest, byAccount };
  }

  async heartbeat(
    runner: CloudCaller & { deviceId: string },
    beat: Heartbeat
  ): Promise<CloudResult<{ ok: true; diskCapacityGiB?: number }>> {
    const s = this.sessionByDevice(runner.deviceId);
    if (!s || !s.runnerKey || !this.matches(runner)) {
      return fail(403, "revoked", "This Cloud device is not enrolled.");
    }
    const now = Date.now();
    const backgroundRuns = beat.backgroundRuns ?? 0;
    const waitingRuns = beat.waitingRuns ?? 0;
    const wasWorking = s.activeRuns - (s.waitingRuns ?? 0) > 0 || (s.backgroundRuns ?? 0) > 0;
    const working = beat.activeRuns - waitingRuns > 0 || backgroundRuns > 0;
    const changed =
      s.activeRuns !== beat.activeRuns ||
      s.clients !== beat.clients ||
      (s.backgroundRuns ?? 0) !== backgroundRuns ||
      (s.waitingRuns ?? 0) !== waitingRuns;
    const busy = beat.activeRuns > 0 || beat.clients > 0 || backgroundRuns > 0;
    s.activeRuns = beat.activeRuns;
    s.clients = beat.clients;
    s.backgroundRuns = backgroundRuns;
    s.waitingRuns = waitingRuns;
    s.beatEveryMs = beat.everySecs === undefined ? undefined : beat.everySecs * 1000;
    if (beat.storeRecoveredAt !== undefined && beat.storeRecoveredAt !== s.storeRecoveredAt) {
      s.storeRecoveredAt = beat.storeRecoveredAt;
      this.ledger("store_recovered", s, { detail: new Date(beat.storeRecoveredAt).toISOString() });
    }
    s.lastHeartbeatAt = now;
    if (busy || changed) s.lastActiveAt = now;
    this.markAlive(s, now);
    const provider = this.providerOf(s);
    const diskOverheadGiB = provider?.capabilities.diskOverheadGiB ?? 0;
    if (beat.diskUsedBytes !== undefined) this.noteDisk(s, Math.max(0, beat.diskUsedBytes / GIB - diskOverheadGiB), now);
    if (s.state === "ready") {
      s.idleCheckAt = Math.max((s.lastActiveAt ?? now) + this.idleMs(), s.keepAwakeUntil ?? 0);
      if (working) s.idleCheckAt = Math.min(s.idleCheckAt, now + heartbeatStaleMs(s.beatEveryMs));
    }
    const ttlSeconds = provider ? effectiveTtl(provider.capabilities, parseTtlSeconds(this.env.CLOUD_TTL_SECONDS)) : null;
    if (provider && s.sandboxId && !this.isOut() && shouldExtendTtl({ ttlSeconds, busy, lastExtendedAt: s.lastTtlExtendAt, now })) {
      s.lastTtlExtendAt = now;
      this.ledger("ttl_extend", s, { detail: String(ttlSeconds) });
      const sandboxId = s.sandboxId;
      this.ctx.waitUntil(
        provider.extendTtl(sandboxId, ttlSeconds).catch((e: unknown) => console.warn("cloud ttl extend failed", explain(e)))
      );
    }
    await this.saveSession(s);
    await this.saveAccount();
    if (wasWorking && !working && s.parentChatId !== undefined) {
      const parent = this.parentHost(s);
      if (parent && !parent.pendingDelete && parent.state !== "deleting") {
        await this.wake(parent).catch((e: unknown) => console.warn("cloud parent wake failed", explain(e)));
      }
    }
    const holds = machineSpec(this.currentMachine(s))?.diskGiB;
    const diskCapacityGiB = holds === undefined ? undefined : holds + diskOverheadGiB;
    return { ok: true, value: { ok: true, ...(diskCapacityGiB === undefined ? {} : { diskCapacityGiB }) } };
  }

  private noteDisk(s: SessionRecord, usedGiB: number, now: number): void {
    if (!s.disk || usedGiB >= s.disk.usedGiB || !s.diskHydrating) {
      s.disk = { usedGiB, at: now };
      return;
    }
    if (now - (s.lastHydrationProbeAt ?? 0) < HYDRATION_PROBE_MS) return;
    s.lastHydrationProbeAt = now;
    const provider = this.providerOf(s);
    const sandboxId = s.sandboxId;
    if (!provider || !sandboxId) return;
    this.ctx.waitUntil(
      provider
        .get(sandboxId)
        .then(async (info) => {
          if (info.hydrated === false || this.sessions.get(s.chatId) !== s || s.sandboxId !== sandboxId) return;
          s.diskHydrating = false;
          await this.saveSession(s);
        })
        .catch((e: unknown) => console.warn("cloud: reading a machine's hydration failed", explain(e)))
    );
  }

  private noteStopped(s: SessionRecord, at: number): void {
    s.stoppedAt = at;
    const retention = this.retentionMs(s);
    s.expiryCheckAt = retention === undefined ? undefined : refreshDueAt(at, retention);
  }

  private markDataExpired(s: SessionRecord): void {
    s.state = "data_expired";
    s.error = DATA_EXPIRED_MESSAGE;
    s.failedAction = undefined;
    s.refreshing = false;
    s.pendingWake = false;
    s.awaitingOnline = false;
    s.awakeSince = undefined;
    s.wakeBlocked = undefined;
    s.expiryCheckAt = undefined;
    s.warmUntil = undefined;
    s.keepAwakeUntil = undefined;
    this.ledger("error", s, { detail: "its data expired" });
  }

  private async checkExpiry(s: SessionRecord, now: number): Promise<boolean> {
    if (s.detached) return false;
    const provider = this.providerOf(s);
    const retention = this.retentionMs(s);
    if (!provider || retention === undefined || !s.sandboxId) {
      s.expiryCheckAt = undefined;
      return false;
    }
    let info;
    try {
      info = await provider.get(s.sandboxId);
    } catch (e) {
      console.warn("cloud: reading a sleeping machine failed", explain(e));
      s.expiryCheckAt = now + EXPIRY_RETRY_MS;
      return false;
    }
    if (!this.awaitingExpiry(s)) return false;
    if (info.failure?.kind === "data_expired") {
      this.markDataExpired(s);
      return false;
    }
    if (info.state !== "stopped") {
      s.expiryCheckAt = now + EXPIRY_RETRY_MS;
      return false;
    }
    s.stoppedAt = info.stoppedAt ?? s.stoppedAt ?? s.lastActiveAt ?? now;
    const due = refreshDueAt(s.stoppedAt, retention);
    if (now < due) {
      s.expiryCheckAt = due;
      return false;
    }
    if (!s.runnerKey || this.blockedOnDisk(s) || this.isOut(now)) {
      s.expiryCheckAt = now + EXPIRY_RETRY_MS;
      return false;
    }
    if (this.awakeCount() >= this.maxAwake()) {
      s.expiryCheckAt = now + EXPIRY_NO_ROOM_MS;
      return false;
    }
    s.refreshing = true;
    s.expiryCheckAt = now + EXPIRY_RETRY_MS;
    this.ledger("refresh", s, { detail: `stopped ${new Date(s.stoppedAt).toISOString()}` });
    const started = await this.beginWake(s);
    if (!started.ok) s.refreshing = false;
    return started.ok;
  }

  private async settleFailedRefresh(s: SessionRecord, message: string): Promise<void> {
    const now = Date.now();
    s.refreshing = false;
    s.awaitingOnline = false;
    s.expiryCheckAt = now + EXPIRY_RETRY_MS;
    this.ledger("error", s, { detail: `refresh failed: ${message}` });
    const provider = this.providerOf(s);
    if (provider && s.sandboxId) {
      try {
        if ((await provider.get(s.sandboxId)).state === "stopped") {
          s.state = "sleeping";
          s.awakeSince = undefined;
          s.error = undefined;
          s.failedAction = undefined;
          return;
        }
      } catch (e) {
        console.warn("cloud: reading a machine after a failed refresh failed", explain(e));
      }
    }
    await this.beginSleep(s, "a refresh failed", true);
  }

  async alarm(): Promise<void> {
    const now = Date.now();
    await this.retryDeletes(now);
    if (this.acct.nextOrphanSweepAt !== undefined && now >= this.acct.nextOrphanSweepAt) {
      this.acct.nextOrphanSweepAt = now + ORPHAN_SWEEP_MS;
      await this.sweepOrphans(now);
    }
    for (const s of [...this.sessions.values()]) {
      if (s.state !== "ready" || s.idleCheckAt === undefined || now < s.idleCheckAt) continue;
      if (s.keepAwakeUntil !== undefined && now < s.keepAwakeUntil) {
        s.idleCheckAt = s.keepAwakeUntil;
        await this.saveSession(s);
        continue;
      }
      const dark = s.lastHeartbeatAt !== undefined && now - s.lastHeartbeatAt >= heartbeatStaleMs(s.beatEveryMs);
      const working =
        s.activeRuns - (s.waitingRuns ?? 0) > 0 ||
        (s.backgroundRuns ?? 0) > 0 ||
        (s.lastNudgeAt ?? 0) > (s.lastHeartbeatAt ?? 0);
      const decision =
        dark && working
          ? { sleep: true as const }
          : idleDecision({
              now,
              idleMs: this.idleMs(),
              lastActiveAt: s.lastActiveAt,
              lastHeartbeatAt: s.lastHeartbeatAt,
              activeRuns: s.activeRuns + (s.backgroundRuns ?? 0),
              clients: s.clients
            });
      if (decision.sleep) {
        const sleeping = await this.beginSleep(s, dark && working ? "went dark during a turn; recovering it" : "idle");
        if (dark && working && sleeping.ok) {
          s.pendingWake = true;
          await this.saveSession(s);
        }
      } else {
        s.idleCheckAt = decision.checkAt;
        await this.saveSession(s);
      }
    }
    let refreshes = 0;
    for (const s of [...this.sessions.values()]) {
      if (!this.awaitingExpiry(s) || now < (s.expiryCheckAt ?? 0)) continue;
      if (refreshes >= REFRESHES_PER_PASS) {
        s.expiryCheckAt = now + EXPIRY_NO_ROOM_MS;
        await this.saveSession(s);
        continue;
      }
      if (await this.checkExpiry(s, now)) refreshes++;
      await this.saveSession(s);
    }
    if (this.acct.sweepDevicesAt !== undefined && now >= this.acct.sweepDevicesAt) {
      await this.sweepStaleDevices();
    }
    if (this.acct.nextReconcileAt !== undefined && now >= this.acct.nextReconcileAt) {
      try {
        await this.reconcile(now);
      } catch (e) {
        console.error("cloud reconcile failed", String(e));
        this.acct.nextReconcileAt = now + RECONCILE_EVERY_MS;
      }
    }
    await this.saveAccount();
  }

  private async readUsage(task: ReconcileTask): Promise<SandboxUsage> {
    const provider = sandboxProvider(this.env, task.provider);
    if (!provider) {
      throw new SandboxError("config", `provider ${task.provider} is not configured`, "unconfigured", task.provider);
    }
    return provider.usage(task.sandboxId, { since: task.since, until: task.until });
  }

  async reconcile(
    now = Date.now(),
    full = now - (this.acct.lastFullReconcileAt ?? 0) >= RECONCILE_EVERY_MS
  ): Promise<boolean> {
    if (!this.acct.orgId) return true;
    const sql = this.sql();
    const awake = new Set(
      [...this.sessions.values()]
        .filter((s) => AWAKE_STATES.has(s.state) || s.state === "stopping")
        .flatMap((s) => (s.sandboxId ? [`${s.provider}/${s.sandboxId}`] : []))
    );
    let allOk = true;
    for (const task of planReconcile(listSandboxes(sql), listUsage(sql), now)) {
      if (!full && !awake.has(`${task.provider}/${task.sandboxId}`)) continue;
      if (!task.fetch) {
        closeUsageRow(sql, task.day, task);
        continue;
      }
      try {
        const usage = await this.readUsage(task);
        upsertUsage(sql, {
          day: task.day,
          provider: task.provider,
          sandboxId: task.sandboxId,
          sandboxType: usage.machine,
          seconds: usage.seconds,
          dollars: usage.dollars,
          running: usage.running,
          reconciledAt: now,
          closed: task.close
        });
      } catch (e) {
        allOk = false;
        const gone = e instanceof SandboxError && e.kind === "notFound";
        recordUsageFailure(sql, task, explain(e), gone && task.close);
      }
    }
    if (allOk) {
      this.acct.lastReconcileAt = now;
      if (full) this.acct.lastFullReconcileAt = now;
    }
    if (this.isOut(now)) {
      for (const s of [...this.sessions.values()]) {
        if (s.state === "ready" && !s.pendingDelete) await this.beginSleep(s, "out of credits", true);
      }
    }
    this.acct.nextReconcileAt = this.nextReconcile(sql, now);
    this.register();
    await this.saveAccount();
    return allOk;
  }

  usage(caller: CloudCaller, from: string, to: string, now = Date.now()): CloudResult<CloudUsage> {
    if (this.acct.orgId !== undefined && !this.matches(caller)) return fail(403, "forbidden", "Not your Cloud.");
    const rows = this.acct.orgId ? listUsage(this.sql(), { from, to }) : [];
    const days = creditsPerDay(from, to, rows, this.rate());
    return {
      ok: true,
      value: {
        from,
        to,
        days,
        credits: Math.round(days.reduce((sum, d) => sum + d.credits, 0) * 100) / 100,
        balance: this.shownCredits(now),
        available: true
      }
    };
  }

  async setMachine(machine: SandboxMachine | undefined): Promise<{ readonly machine: SandboxMachine | null }> {
    if (machine) this.acct.machine = machine;
    else delete this.acct.machine;
    await this.saveAccount();
    return { machine: this.acct.machine ?? null };
  }

  async setLimits(limits: {
    readonly maxAwake?: number | null;
    readonly maxSessions?: number | null;
  }): Promise<{ readonly maxAwake: number; readonly maxSessions: number }> {
    if (limits.maxAwake === null) delete this.acct.maxAwake;
    else if (limits.maxAwake !== undefined) this.acct.maxAwake = limits.maxAwake;
    if (limits.maxSessions === null) delete this.acct.maxSessions;
    else if (limits.maxSessions !== undefined) this.acct.maxSessions = limits.maxSessions;
    await this.saveAccount();
    return { maxAwake: this.maxAwake(), maxSessions: this.maxSessions() };
  }

  async grantCredits(credits: number, reason: string): Promise<{ readonly balance: number }> {
    addCredits(this.sql(), { at: Date.now(), credits, reason });
    return { balance: Math.floor(this.balance() * 100) / 100 };
  }

  billingUsage(month: string, now = Date.now()): CloudBillingRow {
    return this.billing(month, now);
  }

  private billing(month: string, now: number): CloudBillingRow {
    const summary = this.acct.orgId
      ? summarizeMonth(month, listSandboxes(this.sql()), listUsage(this.sql()), now)
      : summarizeMonth(month, [], [], now);
    return {
      ...summary,
      ...(this.acct.orgId ? { orgId: this.acct.orgId } : {}),
      ...(this.acct.userId ? { userId: this.acct.userId } : {}),
      ...(this.acct.deviceId ? { deviceId: this.acct.deviceId } : {})
    };
  }

  ledgerEntries(limit = 500): LedgerEntry[] {
    return this.acct.orgId ? listLedger(this.sql(), limit) : [];
  }

  wakeTimings(limit = 200): LedgerEntry[] {
    return this.ledgerEntries(limit * 10)
      .filter((entry) => entry.event === "wake_timing")
      .slice(-limit);
  }

  private subscription(): SubscriptionState | undefined {
    return this.acct.orgId ? readBillingState<SubscriptionState>(this.sql(), "subscription") : undefined;
  }

  private customer(): string | undefined {
    return this.acct.orgId ? readBillingState<string>(this.sql(), "customer") : undefined;
  }

  billingStatus(caller: CloudCaller, available: boolean, now = Date.now()): CloudResult<BillingView> {
    if (this.acct.orgId !== undefined && !this.matches(caller)) return fail(403, "forbidden", "Not your Cloud.");
    const subscription = this.subscription();
    const plan = subscription && SUBSCRIBED.has(subscription.status) ? planById(subscription.plan) : undefined;
    const credits = this.acct.orgId ? this.breakdown(now) : { monthly: 0, monthlyTotal: 0, extra: 0 };
    const total = this.shownCredits(now);
    return {
      ok: true,
      value: {
        available,
        ...(plan && subscription
          ? {
              plan: {
                ...plan,
                status: subscription.status,
                periodEnd: subscription.periodEnd,
                cancelAtPeriodEnd: subscription.cancelAtPeriodEnd
              }
            }
          : {}),
        credits: { ...credits, total },
        plans: PLANS,
        pack: CREDIT_PACK,
        hasCustomer: this.customer() !== undefined,
        ...(this.unlimited(caller.userId) ? { unlimited: true } : {})
      }
    };
  }

  async checkout(caller: CloudCaller, request: CheckoutRequest, returnUrl: string): Promise<CloudResult<{ url: string }>> {
    if (!this.bind(caller)) return fail(403, "forbidden", "Not your Cloud.");
    await this.saveAccount();
    const subscription = this.subscription();
    if (request.kind === "subscription" && subscription && SUBSCRIBED.has(subscription.status)) {
      return fail(409, "already_subscribed", "You already have a plan. Change it from Manage subscription.");
    }
    try {
      return { ok: true, value: { url: await createCheckout(this.env as StripeEnv, caller, request, returnUrl, this.customer()) } };
    } catch (e) {
      return stripeFailure(e);
    }
  }

  async portal(caller: CloudCaller, returnUrl: string): Promise<CloudResult<{ url: string }>> {
    if (this.acct.orgId !== undefined && !this.matches(caller)) return fail(403, "forbidden", "Not your Cloud.");
    const customer = this.customer();
    if (!customer) return fail(409, "no_customer", "Subscribe or buy credits first.");
    try {
      return { ok: true, value: { url: await createPortal(this.env as StripeEnv, customer, returnUrl) } };
    } catch (e) {
      return stripeFailure(e);
    }
  }

  async applyBillingEvent(event: BillingEvent, now = Date.now()): Promise<{ applied: boolean }> {
    if (!this.bind(event.account)) {
      console.warn("billing: event for another account", event.eventId);
      return { applied: false };
    }
    const sql = this.sql();
    if (!firstSeen(sql, event.eventId, now)) return { applied: false };
    if (event.customer) writeBillingState(sql, "customer", event.customer);
    switch (event.type) {
      case "credits_purchased": {
        const reason = `purchase ${event.reference}`;
        if (!hasGrant(sql, reason)) addCredits(sql, { at: now, credits: event.credits, reason });
        break;
      }
      case "subscription": {
        const stored = readBillingState<SubscriptionState & { eventAt?: number }>(sql, "subscription");
        const incoming = event.subscription;
        const canceled = readBillingState<string[]>(sql, "canceledSubscriptions") ?? [];
        if (incoming.status === "canceled" && !canceled.includes(incoming.id)) {
          writeBillingState(sql, "canceledSubscriptions", [...canceled, incoming.id].slice(-50));
        }
        const same = stored?.id === incoming.id;
        const older = stored?.eventAt !== undefined && event.createdAt !== undefined && event.createdAt < stored.eventAt;
        const revived = incoming.status !== "canceled" && canceled.includes(incoming.id);
        const displaced = stored !== undefined && !same && stored.status !== "canceled" && incoming.status === "canceled";
        const regressed =
          same &&
          stored?.eventAt === event.createdAt &&
          incoming.status === "incomplete" &&
          (stored?.status === "active" || stored?.status === "trialing");
        if (!older && !revived && !displaced && !regressed) {
          writeBillingState(sql, "subscription", { ...event.subscription, ...(event.createdAt !== undefined ? { eventAt: event.createdAt } : {}) });
        }
        break;
      }
      case "period_paid": {
        const plan = planById(event.plan);
        if (plan) {
          upsertPeriod(sql, { invoice: event.invoice, plan: plan.id, start: event.start, end: event.end, credits: plan.monthlyCredits });
        }
        break;
      }
      case "customer":
        break;
    }
    await this.saveAccount();
    return { applied: true };
  }

  private current(threadId: string, generation: number): SessionRecord | undefined {
    const s = this.sessions.get(threadId);
    return s && s.generation === generation ? s : undefined;
  }

  private maxSessions(): number {
    if (this.unlimited()) return NO_LIMIT;
    if (this.acct.maxSessions !== undefined) return this.acct.maxSessions;
    const n = Number(this.env.CLOUD_MAX_SESSIONS);
    return Number.isInteger(n) && n > 0 ? n : 50;
  }

  async wfSandboxAdopted(sandboxId: string): Promise<boolean> {
    return [...this.sessions.values()].some((s) => s.sandboxId === sandboxId);
  }

  async wfSandboxCreated(
    threadId: string,
    generation: number,
    provider: string,
    sandboxId: string,
    type: string,
    createdAt: number
  ): Promise<boolean> {
    const s = this.current(threadId, generation);
    if (!s) return false;
    s.provider = provider;
    s.sandboxId = sandboxId;
    s.machine = machineName(type);
    s.pendingMachine = undefined;
    recordSandbox(this.sql(), { provider, sandboxId, type, createdAt, chatId: threadId });
    this.ledger("create", s, { type });
    this.scheduleReconcile();
    this.register();
    await this.saveSession(s);
    await this.saveAccount();
    return true;
  }

  wfEnrolled(threadId: string, generation: number): boolean {
    return Boolean(this.current(threadId, generation)?.runnerKey);
  }

  wfOnline(threadId: string, generation: number): boolean {
    const s = this.current(threadId, generation);
    return Boolean(s) && !s!.awaitingOnline;
  }

  async wfSlowWake(threadId: string, generation: number, reason: string): Promise<number> {
    const now = Date.now();
    const s = this.current(threadId, generation);
    if (!s) return now;
    s.wakeStage = { stage: "slow", at: now };
    this.ledger("wake_slow", s, { detail: reason });
    console.info(JSON.stringify({ event: "cloud.wake_slow", chatId: threadId, reason }));
    await this.saveSession(s);
    return now;
  }

  async wfReady(threadId: string, generation: number, stages?: WakeStages): Promise<boolean> {
    const s = this.current(threadId, generation);
    if (!s) return false;
    if (stages && s.wakeTrace) {
      s.wakeTrace.stages = stages;
      this.recordWakeTiming(s, s.wakeTrace, s.wakeTrace.engine);
      if (s.wakeTrace.engine) s.wakeTrace = undefined;
      await this.saveSession(s);
    }
    if (s.state === "provisioning" || s.state === "starting") {
      const before = s.lastActiveAt;
      this.markReady(s, Date.now());
      if (s.refreshing) {
        s.refreshing = false;
        if (before !== undefined) s.lastActiveAt = before;
        await this.beginSleep(s, "refreshed its stored data");
      }
      await this.saveSession(s);
      await this.saveAccount();
    }
    return true;
  }

  async wfResumedOn(threadId: string, generation: number, machine: SandboxMachine): Promise<boolean> {
    const s = this.current(threadId, generation);
    if (!s) return false;
    s.machine = machine;
    if (s.pendingMachine === machine) s.pendingMachine = undefined;
    if (s.provider && s.sandboxId) setSandboxType(this.sql(), { provider: s.provider, sandboxId: s.sandboxId }, machine);
    this.ledger("resize", s, { type: machine });
    this.scheduleReconcile();
    await this.saveSession(s);
    await this.saveAccount();
    return true;
  }

  async wfWakeRefused(threadId: string, generation: number, failure: SandboxFailure): Promise<boolean> {
    const s = this.current(threadId, generation);
    if (!s) return false;
    if (failure.kind === "data_expired") {
      this.markDataExpired(s);
    } else {
      const asked = s.pendingMachine ?? this.currentMachine(s);
      const askedHolds = machineSpec(asked)?.diskGiB ?? 0;
      const neededGiB = roundGiB(Math.max(failure.neededGiB ?? s.disk?.usedGiB ?? 0, askedHolds + 0.1));
      s.wakeBlocked = { reason: "disk_too_small", neededGiB };
      s.pendingMachine = undefined;
      s.refreshing = false;
      s.awaitingOnline = false;
      s.awakeSince = undefined;
      s.disk = { usedGiB: Math.max(s.disk?.usedGiB ?? 0, neededGiB), at: Date.now() };
      this.ledger("error", s, { detail: `refused: its disk needs ${neededGiB} GiB; ${asked} holds ${askedHolds}` });
      if (this.blockedOnDisk(s)) {
        s.state = "error";
        s.failedAction = "wake";
        s.error = `This machine needs ${neededGiB} GiB of disk, more than a ${asked} machine holds. Pick a bigger size to wake it.`;
      } else {
        s.state = "sleeping";
        s.error = undefined;
        s.failedAction = undefined;
      }
      s.expiryCheckAt = Date.now() + EXPIRY_RETRY_MS;
    }
    this.scheduleReconcile();
    await this.saveSession(s);
    await this.saveAccount();
    return true;
  }

  async wfSleepDeclined(threadId: string, generation: number, why: string): Promise<boolean> {
    const s = this.current(threadId, generation);
    if (!s || s.state !== "stopping") return false;
    const now = Date.now();
    s.state = "ready";
    s.pendingWake = false;
    s.lastActiveAt = now;
    s.idleCheckAt = now + this.idleMs();
    console.info("cloud sleep declined by the engine", threadId, why);
    this.scheduleReconcile();
    await this.saveSession(s);
    await this.saveAccount();
    return true;
  }

  async wfStopped(threadId: string, generation: number): Promise<boolean> {
    const s = this.current(threadId, generation);
    if (!s || s.state !== "stopping") return false;
    s.state = "sleeping";
    s.awakeSince = undefined;
    s.wakeTrace = undefined;
    s.wakeStage = undefined;
    s.activeRuns = 0;
    s.clients = 0;
    s.backgroundRuns = 0;
    s.waitingRuns = 0;
    s.awaitingOnline = false;
    s.beatEveryMs = undefined;
    s.idleCheckAt = undefined;
    const now = Date.now();
    if (s.stoppedAt === undefined) this.noteStopped(s, now);
    else s.expiryCheckAt = now;
    const warmWindow = this.providerOf(s)?.capabilities.warmResumeWindowMs;
    const stoppedAt = s.stoppedAt ?? now;
    const warmUntil = warmWindow !== undefined ? stoppedAt + warmWindow : undefined;
    s.warmUntil = warmUntil !== undefined && warmUntil > now ? warmUntil : undefined;
    this.ledger("stop", s);
    this.scheduleReconcile();
    const wake = s.pendingWake;
    s.pendingWake = false;
    await this.saveSession(s);
    if (wake) {
      await this.beginWake(s);
      return true;
    }
    await this.saveAccount();
    return true;
  }

  async wfCaptureFinalUsage(
    threadId: string,
    generation: number,
    ref: SandboxRef,
    lastAttempt: boolean
  ): Promise<"final" | "running" | "failed" | "stale"> {
    if (!this.current(threadId, generation)) return "stale";
    const sql = this.sql();
    const now = Date.now();
    const tasks = planReconcile(listSandboxes(sql), listUsage(sql), now).filter(
      (task) => task.provider === ref.provider && task.sandboxId === ref.sandboxId && task.fetch
    );
    const reads: { task: ReconcileTask; usage: SandboxUsage }[] = [];
    let failed = false;
    for (const task of tasks) {
      try {
        reads.push({ task, usage: await this.readUsage(task) });
      } catch (e) {
        failed = true;
        if (lastAttempt) recordUsageFailure(sql, task, `final read failed: ${explain(e)}`, false);
      }
    }
    const running = reads.some((read) => read.usage.running);
    if (!lastAttempt && (failed || running)) return failed ? "failed" : "running";
    for (const { task, usage } of reads) {
      upsertUsage(sql, {
        day: task.day,
        provider: task.provider,
        sandboxId: task.sandboxId,
        sandboxType: usage.machine,
        seconds: usage.seconds,
        dollars: usage.dollars,
        running: usage.running,
        reconciledAt: now,
        closed: !usage.running
      });
      if (usage.running) recordUsageFailure(sql, task, "meter still running at delete", false);
    }
    if (!failed && !running) markSandboxFinal(sql, ref, now);
    await this.saveAccount();
    return failed ? "failed" : running ? "running" : "final";
  }

  async wfDeleted(threadId: string, generation: number, ref: SandboxRef, operationId?: string): Promise<boolean> {
    const s = this.current(threadId, generation);
    if (!s) return false;
    markSandboxDeleted(this.sql(), ref, Date.now());
    this.ledger("delete", s, { ...ref, ...(operationId ? { detail: `operation ${operationId}` } : {}) });
    await this.finishSessionDelete(s);
    return true;
  }

  async wfDeleteFailed(threadId: string, generation: number, message: string): Promise<boolean> {
    const s = this.current(threadId, generation);
    if (!s) return false;
    s.state = "error";
    this.noteDeleteFailure(s);
    s.error = message;
    s.failedAction = "delete";
    this.ledger("error", s, { detail: message });
    await this.saveSession(s);
    return true;
  }

  async wfFailed(threadId: string, generation: number, message: string): Promise<boolean> {
    const s = this.current(threadId, generation);
    if (!s) return false;
    const kind = s.workflow?.kind;
    if (s.refreshing && kind === "wake") {
      await this.settleFailedRefresh(s, message);
      await this.saveSession(s);
      await this.saveAccount();
      return true;
    }
    if (kind === "delete") this.noteDeleteFailure(s);
    s.state = "error";
    s.error = message;
    s.failedAction = kind ? ACTION_OF[kind] : undefined;
    s.awaitingOnline = false;
    this.ledger("error", s, { detail: message });
    this.scheduleReconcile();
    await this.saveSession(s);
    await this.saveAccount();
    return true;
  }
}
