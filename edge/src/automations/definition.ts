import { nextSchedule } from "./schedule";

type Trigger = { type: "manual" | "webhook" } | { type: "schedule"; cron: string; timezone: string };
export type Automation = {
  id: string;
  name: string;
  prompt: string;
  projectId?: string;
  spaceId?: string;
  deviceId: string;
  harness?: string;
  model?: string;
  threadMode: "new" | "standing" | "existing";
  threadId?: string;
  triggers: Trigger[];
  enabled: boolean;
  nextRunAt?: number;
  lastRunAt?: number;
  createdAt: number;
  updatedAt: number;
};

export class Invalid extends Error {
  constructor(message: string, readonly status = 400) {
    super(message);
  }
}

export const isObject = (v: unknown): v is Record<string, unknown> =>
  typeof v === "object" && v !== null && !Array.isArray(v);

export function required(v: unknown, field: string): string {
  if (typeof v !== "string" || !v.trim()) throw new Invalid("Expected " + field);
  return v;
}

export function identifier(v: unknown, field: string): string {
  const id = required(v, field);
  if (!/^[a-zA-Z0-9_-]{1,128}$/.test(id)) throw new Invalid("Invalid " + field);
  return id;
}

export const localDevice = (device: string) =>
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(device);

function trigger(value: unknown): Trigger {
  if (isObject(value)) {
    const { type, cron, timezone } = value;
    if (type === "manual" || type === "webhook") return { type };
    if (type === "schedule") return { type, cron: required(cron, "cron"), timezone: required(timezone, "timezone") };
  }
  throw new Invalid("Expected a manual, schedule, or webhook trigger");
}

export function preview(triggers: Trigger[], now: number): number | undefined {
  let next: number | undefined;
  for (const t of triggers) {
    if (t.type !== "schedule") continue;
    try {
      next = Math.min(next ?? Infinity, nextSchedule(t.cron, t.timezone, now));
    } catch {
      throw new Invalid("Invalid five-field cron schedule or timezone");
    }
  }
  return next;
}

export function definition(body: Record<string, unknown>, now: number, old?: Automation): Automation {
  const value = { ...old, ...body };
  const { enabled = true, threadMode = "new", triggers = [{ type: "manual" }] } = value;
  if (!Array.isArray(triggers) || !triggers.length) throw new Invalid("Expected triggers");
  const parsed = triggers.map(trigger);
  const next = preview(parsed, now);
  if (typeof enabled !== "boolean") throw new Invalid("Expected enabled boolean");
  const deviceId = identifier(value.deviceId ?? "cloud", "deviceId");
  if (deviceId !== "cloud" && !localDevice(deviceId)) throw new Invalid("Expected cloud or a local UUID");
  if (threadMode !== "new" && threadMode !== "standing" && threadMode !== "existing") {
    throw new Invalid("Invalid threadMode");
  }
  const sameStanding = old?.threadMode === "standing" && old.deviceId === deviceId &&
    old.projectId === (value.projectId ?? undefined) && old.spaceId === (value.spaceId ?? undefined);
  const threadId = threadMode === "existing" ? identifier(value.threadId, "threadId")
    : threadMode === "standing" && sameStanding ? old.threadId : undefined;
  return {
    id: old?.id ?? crypto.randomUUID(), createdAt: old?.createdAt ?? now, updatedAt: now,
    name: required(value.name, "name").trim(), prompt: required(value.prompt, "prompt"),
    projectId: value.projectId == null ? undefined : identifier(value.projectId, "projectId"),
    spaceId: value.spaceId == null ? undefined : identifier(value.spaceId, "spaceId"),
    harness: value.harness == null ? undefined : identifier(value.harness, "harness"),
    model: value.model == null ? undefined : required(value.model, "model"),
    deviceId, threadMode, threadId, enabled, triggers: parsed,
    nextRunAt: enabled ? next : undefined, lastRunAt: old?.lastRunAt
  };
}
