import type { Verified } from "../auth";
import type { Env } from "../env";
import { json } from "../http";
import { readCapped } from "../read-capped";
import { runnerThreadGate } from "../runner-access";

export const MAX_HANDOFF_BYTES = 64 * 1024 * 1024;
export const HANDOFF_TTL_MS = 24 * 3600_000;
export const MAX_HANDOFF_EPOCH = 1_000_000_000;

export const HANDOFF_SHA256_HEADER = "x-pacific-sha256";
export const HANDOFF_EXPIRES_HEADER = "x-pacific-handoff-expires-at";

const ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
const EPOCH_RE = /^[1-9][0-9]{0,9}$/;
const SHA256_RE = /^[0-9a-f]{64}$/;
const HANDOFF_PREFIX = "handoff/";

export const handoffKey = (orgId: string, userId: string, chatId: string, epoch: number): string =>
  `${HANDOFF_PREFIX}${orgId}/${userId}/${chatId}/${epoch}`;

export const parseHandoffEpoch = (raw: string): number | undefined => {
  if (!EPOCH_RE.test(raw)) return undefined;
  const epoch = Number(raw);
  if (!Number.isSafeInteger(epoch) || epoch < 1 || epoch > MAX_HANDOFF_EPOCH) return undefined;
  return epoch;
};

const sha256Hex = async (bytes: Uint8Array): Promise<string> => {
  const buf = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(buf).set(bytes);
  const digest = await crypto.subtle.digest("SHA-256", buf);
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
};

export const handleHandoffRoute = async (
  request: Request,
  env: Pick<Env, "BLOBS" | "REGISTRY_ROOMS">,
  auth: Verified,
  url: URL,
  nowMs = Date.now()
): Promise<Response | undefined> => {
  const parts = url.pathname.split("/").filter(Boolean);
  if (parts[0] !== "handoff") return undefined;
  if (parts.length !== 4) return json({ error: "not_found" }, 404);

  const orgId = parts[1]!;
  const chatId = parts[2]!;
  const epoch = parseHandoffEpoch(parts[3]!);
  if (!ID_RE.test(orgId) || !ID_RE.test(chatId) || epoch === undefined) {
    return json({ error: "bad_request", message: "Invalid handoff path parameters." }, 400);
  }
  if (!auth.orgId || auth.orgId !== orgId) {
    return json({ error: "forbidden", message: "Wrong organization." }, 403);
  }

  const method = request.method;
  if (method !== "PUT" && method !== "GET" && method !== "DELETE") {
    return json({ error: "method_not_allowed" }, 405);
  }

  if (auth.kind === "runner") {
    if (method === "DELETE") {
      return json({ error: "forbidden", message: "Runner tokens cannot delete handoff bundles." }, 403);
    }
    const admission = await runnerThreadGate(env, auth, chatId, nowMs);
    if (admission.refused) return admission.refused;
  } else if (auth.kind !== "user") {
    return json({ error: "forbidden" }, 403);
  }

  const key = handoffKey(auth.orgId, auth.userId, chatId, epoch);

  if (method === "PUT") {
    const declared = request.headers.get("content-length");
    if (declared !== null) {
      const len = Number(declared);
      if (!Number.isSafeInteger(len) || len < 0) {
        return json({ error: "bad_length", message: "Invalid content-length header." }, 400);
      }
      if (len > MAX_HANDOFF_BYTES) {
        return json({ error: "too_large", message: "Handoff bundle exceeds 64 MiB limit." }, 413);
      }
    }

    const bytes = await readCapped(request, MAX_HANDOFF_BYTES);
    if (bytes === undefined) {
      return json({ error: "too_large", message: "Handoff bundle exceeds 64 MiB limit." }, 413);
    }

    const computedSha = await sha256Hex(bytes);
    const providedShaRaw = request.headers.get(HANDOFF_SHA256_HEADER);
    if (providedShaRaw !== null) {
      const providedSha = providedShaRaw.trim().toLowerCase();
      if (!SHA256_RE.test(providedSha) || providedSha !== computedSha) {
        return json(
          { error: "sha_mismatch", message: "Provided x-pacific-sha256 does not match bundle contents." },
          400
        );
      }
    }

    const expiresAt = nowMs + HANDOFF_TTL_MS;
    await env.BLOBS.put(key, bytes, {
      httpMetadata: { contentType: "application/octet-stream" },
      customMetadata: {
        sha256: computedSha,
        uploadedAt: String(nowMs),
        expiresAt: String(expiresAt),
        sizeBytes: String(bytes.byteLength),
        uploadedBy: auth.deviceId ?? auth.userId
      }
    });

    return json({ ok: true, sha256: computedSha, sizeBytes: bytes.byteLength, expiresAt });
  }

  if (method === "GET") {
    const object = await env.BLOBS.get(key);
    if (!object) return json({ error: "not_found" }, 404);
    const expiresAtRaw = object.customMetadata?.expiresAt;
    const expiresAt = expiresAtRaw !== undefined ? Number(expiresAtRaw) : NaN;
    if (Number.isFinite(expiresAt) && nowMs >= expiresAt) {
      await env.BLOBS.delete(key);
      return json({ error: "not_found" }, 404);
    }
    const headers = new Headers({
      "content-type": "application/octet-stream",
      "content-length": String(object.size),
      "cache-control": "private, no-store",
      "x-content-type-options": "nosniff"
    });
    if (object.customMetadata?.sha256) headers.set(HANDOFF_SHA256_HEADER, object.customMetadata.sha256);
    if (Number.isFinite(expiresAt)) headers.set(HANDOFF_EXPIRES_HEADER, String(expiresAt));
    return new Response(object.body, { headers });
  }

  // DELETE (user bearer only, enforced above)
  await env.BLOBS.delete(key);
  return json({ ok: true });
};

export const cleanupExpiredHandoffs = async (
  env: Pick<Env, "BLOBS">,
  nowMs = Date.now()
): Promise<number> => {
  let deleted = 0;
  let cursor: string | undefined;
  do {
    const page = await env.BLOBS.list({
      prefix: HANDOFF_PREFIX,
      include: ["customMetadata"],
      cursor,
      limit: 1000
    });
    const expired: string[] = [];
    for (const object of page.objects) {
      const raw = object.customMetadata?.expiresAt;
      const expiresAt = raw !== undefined ? Number(raw) : NaN;
      if (Number.isFinite(expiresAt) && nowMs >= expiresAt) {
        expired.push(object.key);
      }
    }
    if (expired.length > 0) {
      await env.BLOBS.delete(expired);
      deleted += expired.length;
    }
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);
  return deleted;
};
