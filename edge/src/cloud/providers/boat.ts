import {
  SandboxError,
  type CreateSandbox,
  type ExecResult,
  type HostedPortInfo,
  type ListedSandbox,
  type SandboxAction,
  type SandboxErrorKind,
  type SandboxFailure,
  type SandboxInfo,
  type SandboxMachine,
  type SandboxProvider,
  type SandboxState,
  type SandboxUsage,
  type SavedSnapshotInfo
} from "../sandbox-provider";

export type BoatFetch = (input: string, init?: RequestInit) => Promise<Response>;

export interface BoatConfig {
  readonly apiKey: string;
  readonly base?: string;
  readonly fetch?: BoatFetch;
}

const PROVIDER = "boat";
const DEFAULT_BASE = "https://boat.dev/api/v1";

export const boatState = (state: string): SandboxState => {
  switch (state) {
    case "ready":
    case "idle":
    case "running":
      return "ready";
    case "archiving":
      return "stopping";
    case "archived":
      return "stopped";
    case "error":
    case "cancelled":
      return "error";
    default:
      return "provisioning";
  }
};

const ACTIONS: Record<string, SandboxAction> = {
  "sandbox.create": "create",
  "sandbox.read": "read",
  "sandbox.update": "update",
  "sandbox.stop": "stop",
  "sandbox.resume": "resume",
  "sandbox.delete": "delete",
  "sandbox.fork": "fork",
  "sandbox.host": "host",
  "snapshot.read": "snapshot",
  "snapshot.write": "snapshot",
  exec: "exec"
};

const CAPACITY = new Set(["limit_reached", "member_limit_reached", "daily_limit_reached"]);
const CONFIG = new Set([
  "unauthorized",
  "forbidden",
  "api_key_action_forbidden",
  "trial_auto_stop_required",
  "trial_machine_class_not_allowed",
  "billing_required",
  "org_suspended"
]);

export const boatErrorKind = (status: number, code: string): SandboxErrorKind => {
  if (status === 501) return "fatal";
  if (status === 0 || status === 408 || status === 425 || status >= 500) return "retryable";
  if (status === 409 && (code === "idempotency_in_progress" || code === "boat_starting")) return "retryable";
  if (status === 409 && code === "sandbox_starting") return "retryable";
  if (status === 400 && code === "machine_not_running") return "retryable";
  if (status === 429 && code === "rate_limited") return "retryable";
  if (status === 404) return "notFound";
  if (status === 401 || status === 402 || status === 403 || CONFIG.has(code)) return "config";
  if (status === 409) return "conflict";
  return "fatal";
};

const DISK_NEEDED_RE = /needs\s+(\d+(?:\.\d+)?)\s*GiB\s+of\s+disk/i;
const DISK_USES_RE = /uses\s+(\d+(?:\.\d+)?)\s*GB\s+of\s+disk/i;
const DATA_DELETED_RE = /data was deleted/i;

export const boatFailure = (code: string | undefined, message: string | null | undefined): SandboxFailure | undefined => {
  if (code === "snapshot_data_expired" || (message && DATA_DELETED_RE.test(message))) return { kind: "data_expired" };
  const needed = message ? DISK_NEEDED_RE.exec(message) : null;
  if (needed) {
    const neededGiB = Number(needed[1]);
    return Number.isFinite(neededGiB) ? { kind: "disk_too_small", neededGiB } : { kind: "disk_too_small" };
  }
  const uses = message ? DISK_USES_RE.exec(message) : null;
  if (uses) {
    const neededGiB = Math.round(((Number(uses[1]) * 1e9) / 2 ** 30 - BOAT_IMAGE_GIB) * 10) / 10;
    return Number.isFinite(neededGiB) && neededGiB > 0 ? { kind: "disk_too_small", neededGiB } : { kind: "disk_too_small" };
  }
  return code === "type_too_small" ? { kind: "disk_too_small" } : undefined;
};

const boatErrorMessage = (code: string, message: string, action?: string): string => {
  if (code === "api_key_action_forbidden") return `the Boat API key lacks ${action ?? "a required action"}`;
  if (code === "unauthorized") return "the Boat API key was rejected";
  if (code === "trial_auto_stop_required") return "this Boat account requires auto-stop; set CLOUD_TTL_SECONDS (max 7200 on trial)";
  if (code === "billing_required" || code === "org_suspended") return `Boat billing: ${message}`;
  if (CAPACITY.has(code)) return `Boat is at capacity (${code}); try again later`;
  return message;
};

interface Envelope {
  code?: unknown;
  message?: unknown;
  retryable?: unknown;
  error?: { code?: unknown; message?: unknown; retryable?: unknown; details?: { action?: unknown } };
}

interface BoatSandbox {
  id: string;
  state: string;
  type?: string;
  error?: string | null;
  createdAt?: string | null;
  dataExpiredAt?: string | null;
  stoppedAt?: string | null;
  healthReason?: string | null;
  healthCode?: string | null;
  hydrated?: boolean | null;
}

interface BoatSavedSnapshot {
  name?: string;
  sizeBytes?: number | null;
  size?: number | null;
  createdAt?: string | null;
  state?: string | null;
  status?: string | null;
}

const STOPPED_RETENTION_MS = 14 * 24 * 60 * 60_000;
export const BOAT_WARM_RESUME_WINDOW_MS = 10 * 60_000;
const WEBHOOK_TOLERANCE_SECONDS = 300;
const HEX64_RE = /^[a-f0-9]{64}$/i;

export const BOAT_IMAGE_GIB = 20.5;

const str = (v: unknown): string | undefined => (typeof v === "string" ? v : undefined);

const num = (v: unknown): number | undefined => (typeof v === "number" && Number.isFinite(v) ? v : undefined);

const parseTime = (value: string | null | undefined): number | undefined => {
  const t = Date.parse(value ?? "");
  return Number.isFinite(t) ? t : undefined;
};

const hexToBytes = (hex: string): Uint8Array => {
  const bytes = new Uint8Array(hex.length / 2);
  for (let i = 0; i < bytes.length; i++) {
    bytes[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return bytes;
};

const timingSafeEqualBytes = (a: Uint8Array, b: Uint8Array): boolean => {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a[i]! ^ b[i]!;
  return diff === 0;
};

const parseSnapshot = (name: string, raw: { snapshot?: BoatSavedSnapshot; savedSnapshot?: BoatSavedSnapshot } & BoatSavedSnapshot): SavedSnapshotInfo => {
  const snap = raw.snapshot ?? raw.savedSnapshot ?? raw;
  const createdAt = parseTime(snap.createdAt);
  const sizeBytes = num(snap.sizeBytes) ?? num(snap.size);
  const state = str(snap.state) ?? str(snap.status);
  return {
    name: str(snap.name) ?? name,
    ...(sizeBytes === undefined ? {} : { sizeBytes }),
    ...(createdAt === undefined ? {} : { createdAt }),
    ...(state === undefined ? {} : { state })
  };
};

/**
 * Verifies Boat's HMAC-SHA256 webhook signature:
 * `X-Ascii-Signature: v1=<hex>` over `${deliveryId}.${timestamp}.${rawBody}`
 * with constant-time compare and ±300s timestamp tolerance.
 */
export const verifyBoatWebhookSignature = async (
  secret: string,
  deliveryId: string,
  timestamp: string,
  rawBody: string | Uint8Array,
  signatureHeader: string | null | undefined,
  nowMs = Date.now()
): Promise<boolean> => {
  if (!secret || !deliveryId || !timestamp || !signatureHeader) return false;
  if (!/^\d{1,12}$/.test(timestamp)) return false;
  const issuedAt = Number(timestamp);
  if (!Number.isSafeInteger(issuedAt) || Math.abs(nowMs / 1000 - issuedAt) > WEBHOOK_TOLERANCE_SECONDS) return false;
  if (!signatureHeader.startsWith("v1=")) return false;
  const suppliedHex = signatureHeader.slice(3);
  if (!HEX64_RE.test(suppliedHex)) return false;

  const encoder = new TextEncoder();
  const prefix = encoder.encode(`${deliveryId}.${timestamp}.`);
  const bodyBytes = typeof rawBody === "string" ? encoder.encode(rawBody) : rawBody;
  const payload = new Uint8Array(prefix.length + bodyBytes.length);
  payload.set(prefix, 0);
  payload.set(bodyBytes, prefix.length);

  const key = await crypto.subtle.importKey(
    "raw",
    encoder.encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"]
  );
  const expected = new Uint8Array(await crypto.subtle.sign("HMAC", key, payload));
  return timingSafeEqualBytes(expected, hexToBytes(suppliedHex));
};

export class BoatProvider implements SandboxProvider {
  readonly name = PROVIDER;
  readonly capabilities = {
    ttlRequired: false,
    maxTtlSeconds: 2_592_000,
    stoppedRetentionMs: STOPPED_RETENTION_MS,
    diskOverheadGiB: BOAT_IMAGE_GIB,
    warmResumeWindowMs: BOAT_WARM_RESUME_WINDOW_MS,
    savedSnapshots: true,
    webhooks: true,
    hostPorts: true
  };
  private readonly base: string;
  private readonly apiKey: string;
  private readonly doFetch: BoatFetch;

  constructor(config: BoatConfig) {
    this.apiKey = config.apiKey;
    this.base = (config.base ?? DEFAULT_BASE).replace(/\/+$/, "");
    this.doFetch = config.fetch ?? ((input, init) => fetch(input, init));
  }

  private async request<T>(
    method: string,
    path: string,
    body?: unknown,
    headers: Record<string, string> = {}
  ): Promise<T> {
    let response: Response;
    try {
      response = await this.doFetch(`${this.base}${path}`, {
        method,
        headers: {
          authorization: `Bearer ${this.apiKey}`,
          accept: "application/json",
          ...(body === undefined ? {} : { "content-type": "application/json" }),
          ...headers
        },
        body: body === undefined ? undefined : JSON.stringify(body)
      });
    } catch (e) {
      throw new SandboxError("retryable", `Boat unreachable: ${String(e)}`, "network", PROVIDER);
    }
    const text = await response.text();
    let parsed: unknown;
    try {
      parsed = text ? JSON.parse(text) : {};
    } catch {
      parsed = undefined;
    }
    if (!response.ok || (parsed as { ok?: unknown } | undefined)?.ok === false) {
      const envelope = (parsed ?? {}) as Envelope;
      const status = response.ok ? 502 : response.status;
      const code = str(envelope.code) ?? str(envelope.error?.code) ?? `http_${status}`;
      const message = str(envelope.message) ?? str(envelope.error?.message) ?? (text.slice(0, 200) || `HTTP ${status}`);
      const action = str(envelope.error?.details?.action);
      const hinted = envelope.retryable ?? envelope.error?.retryable;
      let kind = boatErrorKind(status, code);
      if (hinted === true) kind = "retryable";
      else if (hinted === false && kind === "retryable") kind = "conflict";
      const failure = boatFailure(code, message);
      if (failure) kind = "conflict";
      throw new SandboxError(kind, boatErrorMessage(code, message, action), code, PROVIDER, action ? ACTIONS[action] : undefined, failure);
    }
    if (parsed === undefined) {
      throw new SandboxError("retryable", "Boat returned a non-JSON reply", "invalid_json_response", PROVIDER);
    }
    return parsed as T;
  }

  private static sandboxOf(reply: { sandbox?: BoatSandbox }): BoatSandbox {
    if (!reply.sandbox || typeof reply.sandbox.id !== "string") {
      throw new SandboxError("retryable", "Boat reply had no sandbox", "invalid_json_response", PROVIDER);
    }
    return reply.sandbox;
  }

  private path(id: string, suffix = ""): string {
    return `/sandboxes/${encodeURIComponent(id)}${suffix}`;
  }

  async create(request: CreateSandbox): Promise<{ sandboxId: string; createdAt?: number }> {
    const noEnv = request.noEnv ?? true;
    const env = request.env ?? {};
    const hasEnv = Object.keys(env).length > 0;
    const sandbox = BoatProvider.sandboxOf(
      await this.request(
        "POST",
        "/sandboxes",
        {
          type: request.machine,
          ttlSeconds: request.ttlSeconds,
          noEnv,
          ...(noEnv && !hasEnv ? {} : { env }),
          ...(request.from ? { from: request.from } : {})
        },
        { "idempotency-key": request.idempotencyKey }
      )
    );
    const createdAt = parseTime(sandbox.createdAt);
    return createdAt === undefined ? { sandboxId: sandbox.id } : { sandboxId: sandbox.id, createdAt };
  }

  async get(sandboxId: string): Promise<SandboxInfo> {
    try {
      const sandbox = BoatProvider.sandboxOf(await this.request("GET", this.path(sandboxId, "?include=healthCode")));
      const state = boatState(sandbox.state);
      const failure: SandboxFailure | undefined = sandbox.dataExpiredAt
        ? { kind: "data_expired" }
        : (boatFailure(undefined, sandbox.error) ?? boatFailure(undefined, sandbox.healthReason));
      const stoppedAt = parseTime(sandbox.stoppedAt);
      const healthCode = str(sandbox.healthCode);
      return {
        state,
        ...(sandbox.error && state === "error" ? { error: sandbox.error } : {}),
        ...(failure ? { failure } : {}),
        ...(stoppedAt === undefined ? {} : { stoppedAt }),
        ...(typeof sandbox.hydrated === "boolean" ? { hydrated: sandbox.hydrated } : {}),
        ...(healthCode ? { healthCode } : {})
      };
    } catch (e) {
      if (e instanceof SandboxError && e.kind === "notFound") return { state: "deleted" as const };
      throw e;
    }
  }

  async stop(sandboxId: string): Promise<void> {
    await this.request("POST", this.path(sandboxId, "/stop"), {});
  }

  async resume(sandboxId: string, options: { ttlSeconds: number | null; machine?: SandboxMachine }): Promise<void> {
    try {
      await this.request("POST", this.path(sandboxId, "/resume"), {
        ...(options.machine ? { type: options.machine } : {}),
        ttlSeconds: options.ttlSeconds
      });
    } catch (e) {
      if (!(e instanceof SandboxError && e.providerCode === "sandbox_resuming")) throw e;
    }
  }

  async delete(sandboxId: string): Promise<{ operationId?: string }> {
    const reply = await this.request<{ operation?: { id?: unknown }; operationId?: unknown }>(
      "DELETE",
      this.path(sandboxId),
      undefined,
      { "x-ascii-confirm-delete": sandboxId }
    );
    const operationId = str(reply.operation?.id) ?? str(reply.operationId);
    return operationId ? { operationId } : {};
  }

  async extendTtl(sandboxId: string, ttlSeconds: number | null): Promise<void> {
    await this.request("PATCH", this.path(sandboxId), { ttlSeconds });
  }

  async exec(sandboxId: string, options: { command: string; timeoutSeconds: number }): Promise<ExecResult> {
    const reply = await this.request<{ exitCode?: unknown; stdout?: unknown; stderr?: unknown; timedOut?: unknown }>(
      "POST",
      this.path(sandboxId, "/commands"),
      { command: options.command, timeoutSeconds: options.timeoutSeconds }
    );
    return {
      exitCode: typeof reply.exitCode === "number" ? reply.exitCode : null,
      stdout: str(reply.stdout) ?? "",
      stderr: str(reply.stderr) ?? "",
      timedOut: reply.timedOut === true
    };
  }

  async usage(sandboxId: string, window: { since: number; until: number }): Promise<SandboxUsage> {
    const query = new URLSearchParams({
      since: new Date(window.since).toISOString(),
      until: new Date(window.until).toISOString()
    });
    const reply = await this.request<{ seconds?: unknown; dollars?: unknown; sandboxType?: unknown; running?: unknown }>(
      "GET",
      this.path(sandboxId, `/usage?${query}`)
    );
    if (typeof reply.seconds !== "number" || typeof reply.dollars !== "number") {
      throw new SandboxError("retryable", "Boat usage reply had no figures", "invalid_json_response", PROVIDER);
    }
    return {
      seconds: reply.seconds,
      dollars: reply.dollars,
      machine: str(reply.sandboxType) ?? "default",
      running: reply.running === true
    };
  }

  async saveSnapshot(sandboxId: string, name: string): Promise<SavedSnapshotInfo> {
    const reply = await this.request<{ snapshot?: BoatSavedSnapshot; savedSnapshot?: BoatSavedSnapshot } & BoatSavedSnapshot>(
      "POST",
      "/saved-snapshots",
      { sandboxId, name }
    );
    return parseSnapshot(name, reply);
  }

  async getSnapshot(name: string): Promise<SavedSnapshotInfo | undefined> {
    try {
      const reply = await this.request<{ snapshot?: BoatSavedSnapshot; savedSnapshot?: BoatSavedSnapshot } & BoatSavedSnapshot>(
        "GET",
        `/saved-snapshots/${encodeURIComponent(name)}`
      );
      return parseSnapshot(name, reply);
    } catch (e) {
      if (e instanceof SandboxError && e.kind === "notFound") return undefined;
      throw e;
    }
  }

  async deleteSnapshot(name: string): Promise<void> {
    try {
      await this.request("DELETE", `/saved-snapshots/${encodeURIComponent(name)}`);
    } catch (e) {
      if (!(e instanceof SandboxError && e.kind === "notFound")) throw e;
    }
  }

  async fork(
    sandboxId: string,
    options: {
      readonly idempotencyKey?: string;
      readonly env?: Record<string, string>;
      readonly machine?: SandboxMachine;
      readonly ttlSeconds?: number | null;
      readonly noEnv?: boolean;
    } = {}
  ): Promise<{ readonly sandboxId: string; readonly createdAt?: number }> {
    const hasEnv = options.env !== undefined && Object.keys(options.env).length > 0;
    const body: Record<string, unknown> = {
      ...(options.machine ? { type: options.machine } : {}),
      ...(options.ttlSeconds === undefined ? {} : { ttlSeconds: options.ttlSeconds }),
      ...(options.noEnv === undefined ? {} : { noEnv: options.noEnv }),
      ...(hasEnv ? { env: options.env } : {})
    };
    const headers: Record<string, string> = options.idempotencyKey ? { "idempotency-key": options.idempotencyKey } : {};
    const sandbox = BoatProvider.sandboxOf(await this.request("POST", this.path(sandboxId, "/fork"), body, headers));
    const createdAt = parseTime(sandbox.createdAt);
    return createdAt === undefined ? { sandboxId: sandbox.id } : { sandboxId: sandbox.id, createdAt };
  }

  async hostPort(
    sandboxId: string,
    port: number,
    options?: { readonly title?: string; readonly localhost?: boolean }
  ): Promise<HostedPortInfo> {
    const reply = await this.request<{ url?: unknown; port?: unknown; title?: unknown }>(
      "POST",
      this.path(sandboxId, "/host"),
      {
        port,
        localhost: options?.localhost ?? true,
        ...(options?.title ? { title: options.title } : {})
      }
    );
    const url = str(reply.url);
    if (!url) {
      throw new SandboxError("retryable", "Boat host reply had no URL", "invalid_json_response", PROVIDER, "host");
    }
    const title = str(reply.title) ?? options?.title;
    return {
      port: num(reply.port) ?? port,
      url,
      ...(title ? { title } : {})
    };
  }

  async *list(): AsyncIterable<ListedSandbox> {
    let cursor: string | undefined;
    for (let page = 0; page < 50; page++) {
      const query = new URLSearchParams({ limit: "200" });
      if (cursor) query.set("cursor", cursor);
      const reply = await this.request<{
        sandboxes?: BoatSandbox[];
        pageInfo?: { nextCursor?: string | null; hasMore?: boolean };
      }>("GET", `/sandboxes?${query}`);
      for (const sandbox of reply.sandboxes ?? []) {
        const createdAt = parseTime(sandbox.createdAt);
        yield { sandboxId: sandbox.id, state: boatState(sandbox.state), ...(createdAt === undefined ? {} : { createdAt }) };
      }
      const next = reply.pageInfo?.nextCursor;
      if (!next || reply.pageInfo?.hasMore === false) return;
      cursor = next;
    }
  }
}
