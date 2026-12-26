import { workspaceRunner } from "./runner-access";
import type { Verified } from "./auth";
import { DriveDirectory, DriveError, drivePath, entry, initDrive, invalid } from "./drive-directory";
import { AUTH_ORG_HEADER, AUTH_USER_HEADER, type Env } from "./env";
import { fetchDurableObject } from "./forward";
import { json, jsonError } from "./http";
import { readCapped } from "./read-capped";
import { isPurged, PURGE_PATH, purgedResponse, wipeRoom } from "./room-purge";

const ID = /^[A-Za-z0-9_-]{1,128}$/;
const ROUTE = /^\/drive\/([A-Za-z0-9_-]{1,128})\/(list|search|read|write|mkdir|move|delete)$/;
const MAX_JSON = 8 * 1024 * 1024;
export const driveName = (userId: string) => `drive1/${userId}`;
export const drivePrefix = (userId: string) => `drive/${userId}/`;

export async function driveRoute(request: Request, env: Env, auth: Verified, url: URL) {
  const route = ROUTE.exec(url.pathname);
  if (!route) return json({ error: "not_found" }, 404);
  if (request.method !== "POST") return json({ error: "method_not_allowed" }, 405);
  if (!request.headers.get("authorization")?.toLowerCase().startsWith("bearer ")) return json({ error: "unauthenticated" }, 401);
  if (!ID.test(auth.userId) || auth.orgId !== route[1] ||
      (auth.kind === "runner" && !await workspaceRunner(env, auth))) return json({ error: "forbidden" }, 403);
  // Build a fresh request. Neither caller headers nor JSON can select an
  // owner, and the account workflow's internal /purge is never forwarded.
  return fetchDurableObject(env.DRIVE_ROOMS, driveName(auth.userId), request, () =>
    new Request(`https://drive/${route[2]}`, {
      method: "POST",
      headers: { [AUTH_USER_HEADER]: auth.userId, [AUTH_ORG_HEADER]: route[1] },
      body: request.body
    })
  );
}

type Body = Record<string, unknown>;
const encoder = new TextEncoder();

function field(value: unknown, name: string, max = 256): string | undefined {
  if (value == null) return;
  if (typeof value !== "string" || !value || value.length > max || /[\x00-\x1f\x7f\ud800-\udfff]/u.test(value)) {
    invalid(`Invalid ${name}.`);
  }
  return value;
}

function revision(value: unknown): number | undefined {
  if (value == null) return;
  if (typeof value === "string" && /^\d+$/.test(value)) value = Number(value);
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) invalid("Invalid revision.");
  return value;
}

function decodeBase64(value: string): Uint8Array {
  let raw: string;
  try {
    raw = atob(value);
  } catch {
    invalid("Invalid base64.");
  }
  const bytes = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
  return bytes;
}

function encodeBase64(bytes: Uint8Array): string {
  const parts = [];
  for (let i = 0; i < bytes.length; i += 16384) parts.push(String.fromCharCode(...bytes.subarray(i, i + 16384)));
  return btoa(parts.join(""));
}

async function prepareWrite(body: Body) {
  const path = drivePath(body.path);
  const rev = revision(body.rev);
  const requestId = field(body.requestId, "requestId");
  const mime = field(body.mime, "mime");
  const threadId = field(body.threadId, "threadId");
  const artifactId = field(body.artifactId, "artifactId");
  const title = field(body.title, "title", 1024);
  const binary = body.base64 != null;
  const data = binary ? body.base64 : body.text;
  if (typeof data !== "string" || (binary && body.text != null)) invalid("Supply either text or base64.");
  if (!binary && /[\ud800-\udfff]/u.test(data)) invalid("Invalid Unicode text.");
  const bytes = binary ? decodeBase64(data) : encoder.encode(data);
  let digest: string | undefined;
  if (requestId) {
    // Normalize field order and omitted optionals. No content in receipts.
    const payload = JSON.stringify([path, rev, mime, threadId, artifactId, title, binary, data]);
    digest = encodeBase64(new Uint8Array(await crypto.subtle.digest("SHA-256", encoder.encode(payload))));
  }
  return { path, rev, requestId, digest, mime, threadId, artifactId, title, binary, bytes, size: bytes.length };
}

export class DriveRoom {
  private readonly sql: SqlStorage;

  constructor(private ctx: DurableObjectState, private env: Env) {
    this.sql = ctx.storage.sql;
    if (!isPurged(this.sql)) initDrive(this.sql);
  }

  async fetch(request: Request): Promise<Response> {
    const user = request.headers.get(AUTH_USER_HEADER);
    if (!user || !ID.test(user) || !this.ctx.id.equals(this.env.DRIVE_ROOMS.idFromName(driveName(user)))) {
      return json({ error: "forbidden" }, 403);
    }
    if (request.method !== "POST") return json({ error: "method_not_allowed" }, 405);
    const action = new URL(request.url).pathname;
    if (action === PURGE_PATH) {
      return this.ctx.blockConcurrencyWhile(async () => {
        if (!isPurged(this.sql)) await wipeRoom(this.ctx);
        return json({ ok: true });
      });
    }

    const org = request.headers.get(AUTH_ORG_HEADER);
    if (!org || !ID.test(org)) return json({ error: "forbidden" }, 403);
    const raw = await readCapped(request, MAX_JSON);
    if (!raw) return jsonError(413, "too_large", "Drive requests are limited to 8 MiB.");
    let body: Body;
    try {
      body = JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(raw));
      if (!body || typeof body !== "object" || Array.isArray(body)) throw new Error();
    } catch {
      return jsonError(400, "invalid_request", "Expected a JSON object.");
    }

    // Serialize the guard, R2 operation and publication together, also
    // against purge and garbage collection. Never hold the gate on ingress.
    return this.ctx.blockConcurrencyWhile(async () => {
      if (isPurged(this.sql)) return purgedResponse();
      try {
        const dir = new DriveDirectory(this.sql, org);
        const result = await this.execute(action, body, dir, drivePrefix(user) + org + "/");
        const response = json(result);
        response.headers.set("cache-control", "private, no-store");
        return response;
      } catch (e) {
        if (e instanceof DriveError) return jsonError(e.status, e.code, e.message);
        throw e;
      }
    });
  }

  private async execute(action: string, body: Body, dir: DriveDirectory, prefix: string) {
    const storage = this.ctx.storage;
    switch (action) {
      case "/list":
        return dir.list(drivePath(body.path, true));
      case "/search":
        if (typeof body.query !== "string" || body.query.length > 1024) invalid("Invalid search query.");
        return dir.list(drivePath(body.path ?? "", true), body.query);
      case "/read": {
        const id = field(body.id, "id");
        if (id && body.path != null) invalid("Supply either path or id.");
        const row = dir.read(id ? undefined : drivePath(body.path), id);
        let bytes: Uint8Array;
        try {
          const object = await this.env.BLOBS.get(row.blob!);
          if (!object || object.size !== row.size) throw new Error();
          bytes = new Uint8Array(await object.arrayBuffer());
        } catch {
          throw new DriveError(503, "unavailable", "File content unavailable.");
        }
        const content = row.binary
          ? { base64: encodeBase64(bytes) }
          : { text: new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes) };
        return { ...entry(row), ...content };
      }
      case "/mkdir":
        return storage.transactionSync(() => dir.mkdir(drivePath(body.path)));
      case "/move":
        return storage.transactionSync(() => dir.move(drivePath(body.path), drivePath(body.to), revision(body.rev)));
      case "/delete": {
        const row = dir.check(drivePath(body.path), revision(body.rev));
        if (row.blob) await this.scheduleCleanup();
        const result = storage.transactionSync(() => dir.remove(row));
        if (row.blob) await this.collect(row.blob);
        return result;
      }
      case "/write": {
        const file = await prepareWrite(body);
        if (file.requestId) {
          const replay = dir.replay(file.requestId, file.digest!);
          if (replay) return replay;
        }
        const previous = dir.check(file.path, file.rev, true);
        // An interrupted upload can only strand a garbage row. The SQLite
        // commit exchanges the pending key for the superseded one atomically.
        const blob = prefix + crypto.randomUUID();
        await this.scheduleCleanup();
        this.sql.exec("INSERT INTO garbage VALUES (?)", blob);
        try {
          await this.env.BLOBS.put(blob, file.bytes);
        } catch {
          throw new DriveError(503, "unavailable", "File upload failed. Retry this write.");
        }
        const result = storage.transactionSync(() => dir.save(file.path, previous, blob, file));
        if (previous?.blob) await this.collect(previous.blob);
        return result;
      }
      default:
        throw new DriveError(404, "not_found", "Unknown Drive action.");
    }
  }

  private async scheduleCleanup() {
    if (await this.ctx.storage.getAlarm() === null) await this.ctx.storage.setAlarm(Date.now() + 60_000);
  }

  private async collect(blob: string) {
    // Wait for durable publication before removing the old content.
    await this.ctx.storage.sync();
    try {
      await this.env.BLOBS.delete(blob);
    } catch {
      return; // The already scheduled alarm retries after the committed response.
    }
    this.sql.exec("DELETE FROM garbage WHERE blob=?", blob);
  }

  async alarm() {
    await this.ctx.blockConcurrencyWhile(async () => {
      if (isPurged(this.sql)) return;
      const keys = this.sql.exec<{ blob: string }>("SELECT blob FROM garbage LIMIT 500").toArray();
      if (!keys.length) return;
      await this.ctx.storage.setAlarm(Date.now() + 60_000);
      await this.env.BLOBS.delete(keys.map(k => k.blob));
      for (const key of keys) this.sql.exec("DELETE FROM garbage WHERE blob=?", key.blob);
    });
  }
}
