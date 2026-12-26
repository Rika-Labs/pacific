import { workspaceRunner } from "../runner-access";
import type { Verified } from "../auth";
import { sha256B64url } from "../cloud/crypto";
import type { Env } from "../env";
import { json, jsonError } from "../http";
import { readCapped } from "../read-capped";
import type { Owner } from "./cloud";
import { isObject } from "./definition";

export const automationRoom = (orgId: string, userId: string) => `automations1/${orgId}/${userId}`;
export type Command = {
  owner?: Owner;
  runner?: string;
  body: Record<string, unknown>;
  webhook?: { digest: string; delivery?: string; payloadHash: string };
};

const actions = new Set([
  "create", "list", "get", "update", "delete", "pause", "resume", "rotate_webhook",
  "run", "runs", "cancel", "claim", "report"
]);
const notFound = () => json({ error: "not_found" }, 404);
const unavailable = () => json({ error: "unavailable" }, 503);

async function read(request: Request): Promise<{ raw: string; data: unknown } | Response> {
  const bytes = await readCapped(request, 256 * 1024);
  if (!bytes) return json({ error: "body_too_large" }, 413);
  const raw = new TextDecoder().decode(bytes);
  try {
    return { raw, data: JSON.parse(raw) };
  } catch {
    return json({ error: "invalid_json" }, 400);
  }
}

const send = (stub: DurableObjectStub, action: string, command: Command) =>
  stub.fetch(`https://automations/${action}`, { method: "POST", body: JSON.stringify(command) });

export async function automationRoute(request: Request, env: Env, auth: Verified, url: URL): Promise<Response> {
  const [, orgId, action, extra] = url.pathname.split("/").filter(Boolean);
  if (extra || !actions.has(action) || !/^[A-Za-z0-9_-]{1,128}$/.test(orgId)) return notFound();
  if (request.method !== "POST") return json({ error: "method_not_allowed" }, 405);
  if (!/^Bearer /i.test(request.headers.get("authorization") ?? "")) return json({ error: "unauthenticated" }, 401);
  if (orgId !== auth.orgId || (auth.kind === "runner" && !await workspaceRunner(env, auth))) return json({ error: "forbidden" }, 403);
  const ns = env.AUTOMATIONS;
  if (!ns) return unavailable();
  const input = await read(request);
  if (input instanceof Response) return input;
  if (!isObject(input.data)) return jsonError(400, "bad_request", "Expected a JSON object.");
  const owner = { orgId, userId: auth.userId, origin: url.origin };
  return send(ns.get(ns.idFromName(automationRoom(orgId, auth.userId))), action, {
    owner, body: input.data, runner: auth.kind === "runner" ? auth.deviceId : undefined
  });
}

// The bearer capability lives only in the query (never the logged route
// path), and only its hash reaches durable storage. No external headers,
// query parameters, or body fields become owner or execution settings.
export async function automationWebhook(request: Request, env: Env, url: URL): Promise<Response> {
  const match = /^\/webhooks\/automations\/([a-f0-9]{64})\/([a-f0-9-]{36})$/.exec(url.pathname);
  const key = url.searchParams.get("key");
  if (!match || request.method !== "POST" || !key || !/^[\w-]{43}$/.test(key)) return notFound();
  const ns = env.AUTOMATIONS;
  if (!ns) return unavailable();
  let id: DurableObjectId;
  try {
    id = ns.idFromString(match[1]);
  } catch {
    return notFound();
  }
  const input = await read(request);
  if (input instanceof Response) return input;
  const delivery = request.headers.get("idempotency-key") || request.headers.get("x-github-delivery") ||
    request.headers.get("webhook-id") || request.headers.get("x-delivery-id");
  const webhook = {
    digest: await sha256B64url(key),
    delivery: delivery ? await sha256B64url(delivery) : undefined,
    payloadHash: await sha256B64url(input.raw)
  };
  return send(ns.get(id), "deliver", { body: { id: match[2], payload: input.data }, webhook });
}
