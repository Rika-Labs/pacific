import type { Env } from "../env";
import { json, jsonError } from "../http";
import { readCapped } from "../read-capped";
import { cloudIndexStub } from "./cloud-index";
import { cloudAccountName } from "./policy";
import { verifyBoatWebhookSignature } from "./providers/boat";

export type BoatWebhookEventType =
  | "sandbox.ready"
  | "sandbox.hydrated"
  | "sandbox.error"
  | "sandbox.archived"
  | "sandbox.degraded"
  | "sandbox.recovered";

export interface SandboxWebhookEvent {
  readonly deliveryId: string;
  readonly provider: "boat";
  readonly type: BoatWebhookEventType;
  readonly sandboxId: string;
  readonly chatId?: string;
  readonly state?: string;
  readonly previousState?: string;
  readonly reason?: string;
  readonly healthCode?: string;
  readonly createdAt?: number;
}

const KNOWN_EVENTS = new Set<string>([
  "sandbox.ready",
  "sandbox.hydrated",
  "sandbox.error",
  "sandbox.archived",
  "sandbox.degraded",
  "sandbox.recovered"
]);

const MAX_WEBHOOK_BYTES = 256 * 1024;

type WebhookEnv = Pick<Env, "BOAT_WEBHOOK_SECRET" | "BOAT_WEBHOOK_SECRET_PREVIOUS" | "CLOUD_ACCOUNTS" | "CLOUD_INDEX">;

const isObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

const str = (value: unknown): string | undefined => (typeof value === "string" && value.length > 0 ? value : undefined);

export const handleBoatWebhookRoute = async (
  request: Request,
  env: WebhookEnv,
  url: URL
): Promise<Response | undefined> => {
  if (url.pathname !== "/webhooks/boat") return undefined;
  if (request.method !== "POST") return jsonError(405, "method_not_allowed", "POST only.");
  if (!env.BOAT_WEBHOOK_SECRET || !env.CLOUD_ACCOUNTS) {
    return jsonError(503, "unavailable", "Boat webhooks are not configured on this server.");
  }

  const contentLength = Number(request.headers.get("content-length") ?? "0");
  if (Number.isFinite(contentLength) && contentLength > MAX_WEBHOOK_BYTES) {
    return jsonError(413, "too_large", "Body too large.");
  }
  const rawBytes = await readCapped(request, MAX_WEBHOOK_BYTES);
  if (rawBytes === undefined) {
    return jsonError(413, "too_large", "Body too large.");
  }

  const deliveryId = request.headers.get("x-ascii-delivery") ?? "";
  const timestamp = request.headers.get("x-ascii-timestamp") ?? "";
  const signature = request.headers.get("x-ascii-signature");
  let ok = await verifyBoatWebhookSignature(env.BOAT_WEBHOOK_SECRET, deliveryId, timestamp, rawBytes, signature);
  if (!ok && env.BOAT_WEBHOOK_SECRET_PREVIOUS) {
    ok = await verifyBoatWebhookSignature(env.BOAT_WEBHOOK_SECRET_PREVIOUS, deliveryId, timestamp, rawBytes, signature);
  }
  if (!ok) {
    return jsonError(401, "invalid_signature", "Invalid or stale webhook signature.");
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(new TextDecoder().decode(rawBytes));
  } catch {
    return jsonError(400, "bad_request", "Body must be JSON.");
  }
  if (!isObject(parsed)) return jsonError(400, "bad_request", "Body must be a JSON object.");

  const bodyEvent = str(parsed.type);
  if (!bodyEvent) {
    return jsonError(400, "bad_request", "Missing payload event type.");
  }
  const headerEvent = str(request.headers.get("x-ascii-event"));
  if (headerEvent && headerEvent !== bodyEvent) {
    return jsonError(400, "bad_request", "Event type header does not match payload type.");
  }
  if (!KNOWN_EVENTS.has(bodyEvent)) {
    return json({ received: true, ignored: true });
  }
  const eventType = bodyEvent;

  const data = isObject(parsed.data) ? parsed.data : {};
  const sandbox = isObject(data.sandbox) ? data.sandbox : {};
  const sandboxId = str(sandbox.id);
  if (!sandboxId) {
    return jsonError(400, "bad_request", "Missing data.sandbox.id.");
  }

  const index = cloudIndexStub(env);
  if (!index) {
    return jsonError(503, "unavailable", "Cloud index is not configured.");
  }

  const owner = await index.lookupSandbox("boat", sandboxId);
  if (!owner) {
    return json({ received: true, unknown: true });
  }

  const { claimed } = await index.claimWebhookDelivery(deliveryId, Date.now());
  if (!claimed) {
    return json({ received: true, duplicate: true });
  }

  const createdAtRaw = str(parsed.createdAt);
  const createdAtParsed = createdAtRaw ? Date.parse(createdAtRaw) : NaN;
  const event: SandboxWebhookEvent = {
    deliveryId,
    provider: "boat",
    type: eventType as BoatWebhookEventType,
    sandboxId,
    ...(owner.chatId ? { chatId: owner.chatId } : {}),
    ...(str(data.state) ? { state: str(data.state) } : {}),
    ...(str(data.previousState) ? { previousState: str(data.previousState) } : {}),
    ...(str(data.reason) ? { reason: str(data.reason) } : {}),
    ...(str(data.healthCode) ? { healthCode: str(data.healthCode) } : {}),
    ...(Number.isFinite(createdAtParsed) ? { createdAt: createdAtParsed } : {})
  };

  const account = env.CLOUD_ACCOUNTS.get(env.CLOUD_ACCOUNTS.idFromName(cloudAccountName(owner.orgId, owner.userId)));
  try {
    const result = await account.onSandboxWebhook(event);
    return json({ received: true, handled: result.handled });
  } catch (e) {
    await index.releaseWebhookDelivery(deliveryId).catch(() => undefined);
    throw e;
  }
};
