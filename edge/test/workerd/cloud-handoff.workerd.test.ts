import { env, runInDurableObject, SELF } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import {
  HANDOFF_EXPIRES_HEADER,
  HANDOFF_SHA256_HEADER,
  HANDOFF_TTL_MS,
  MAX_HANDOFF_BYTES,
  cleanupExpiredHandoffs,
  handoffKey
} from "../../src/cloud/handoff";
import { cloudAccountName } from "../../src/cloud/policy";
import { encodeHlc, type Op } from "../../src/registry-core";
import {
  REPO,
  boatControl,
  boatState,
  call,
  enableCloud,
  newUser,
  readySession,
  runnerToken,
  session,
  sessions,
  status,
  userBearer,
  waitForSession,
  type SessionView,
  type TestUser
} from "./cloud-helpers";

const rand = () => crypto.randomUUID().slice(0, 8);
let clock = 0;

const upsert = (kind: string, id: string, set: Op["set"], device: string): Op => ({
  kind,
  id,
  op: "upsert",
  set,
  hlc: encodeHlc(Date.now(), clock++, device)
});

type WireRow = { kind: string; id: string; deleted: boolean; fields: Record<string, unknown> };

const push = async (bearer: string, ops: Op[], device = "laptop") => {
  const reply = await call("POST", `/registry/org1/push?device=${device}`, bearer, { batch: `b-${rand()}`, ops });
  expect(reply.status, await reply.clone().text()).toBe(200);
  return (await reply.json()) as { applied: number; rejected?: { kind: string; id: string; error: string }[] };
};

const rows = async (bearer: string) =>
  ((await (await call("GET", "/registry/org1/rows", bearer)).json()) as { rows: WireRow[] }).rows;

const find = (list: WireRow[], kind: string, id: string) => list.find((r) => r.kind === kind && r.id === id && !r.deleted);

const sha256Hex = async (bytes: Uint8Array): Promise<string> => {
  const buf = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(buf).set(bytes);
  const digest = await crypto.subtle.digest("SHA-256", buf);
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
};

const rawCall = (
  method: string,
  path: string,
  bearer?: string,
  body?: BodyInit | null,
  headers: Record<string, string> = {}
) =>
  SELF.fetch(`https://edge.test${path}`, {
    method,
    headers: {
      ...(bearer ? { authorization: bearer } : {}),
      ...headers
    },
    body
  });

const account = (u: TestUser) => env.CLOUD_ACCOUNTS!.get(env.CLOUD_ACCOUNTS!.idFromName(cloudAccountName(u.orgId, u.userId)));

const sweepOrphansAt = (u: TestUser, aheadMs: number) =>
  runInDurableObject(account(u), async (instance) => {
    await (instance as unknown as { sweepOrphans(now: number): Promise<void> }).sweepOrphans(Date.now() + aheadMs);
  });

const openWs = async (path: string, bearer: string) => {
  const reply = await call("GET", path, bearer, undefined, { upgrade: "websocket" });
  expect(reply.status, `${path} -> ${reply.status}`).toBe(101);
  const socket = reply.webSocket!;
  const closed: number[] = [];
  const frames: Record<string, unknown>[] = [];
  socket.addEventListener("close", (e) => closed.push(e.code));
  socket.addEventListener("message", (e) => {
    if (typeof e.data === "string") {
      try {
        frames.push(JSON.parse(e.data) as Record<string, unknown>);
      } catch {
      }
    }
  });
  socket.accept();
  return { socket, closed, frames };
};

describe("R2 workspace handoff store", () => {
  it("supports PUT/GET/DELETE with SHA-256 integrity headers and idempotent delete", async () => {
    const u = newUser("hf");
    const user = userBearer(u);
    const chatId = `chat-${rand()}`;
    const payload = new TextEncoder().encode("fake-tar-zst-handoff-bundle");
    const sha = await sha256Hex(payload);

    const put = await rawCall("PUT", `/handoff/${u.orgId}/${chatId}/1`, user, payload, {
      "content-type": "application/octet-stream",
      [HANDOFF_SHA256_HEADER]: sha
    });
    expect(put.status, await put.clone().text()).toBe(200);
    const putBody = (await put.json()) as { ok: boolean; sha256: string; sizeBytes: number; expiresAt: number };
    expect(putBody.ok).toBe(true);
    expect(putBody.sha256).toBe(sha);
    expect(putBody.sizeBytes).toBe(payload.byteLength);
    expect(putBody.expiresAt).toBeGreaterThan(Date.now());

    const got = await rawCall("GET", `/handoff/${u.orgId}/${chatId}/1`, user);
    expect(got.status).toBe(200);
    expect(got.headers.get("content-type")).toBe("application/octet-stream");
    expect(got.headers.get(HANDOFF_SHA256_HEADER)).toBe(sha);
    expect(got.headers.get(HANDOFF_EXPIRES_HEADER)).toBe(String(putBody.expiresAt));
    expect(new Uint8Array(await got.arrayBuffer())).toEqual(payload);

    const del1 = await rawCall("DELETE", `/handoff/${u.orgId}/${chatId}/1`, user);
    expect(del1.status).toBe(200);
    expect(await del1.json()).toEqual({ ok: true });
    const del2 = await rawCall("DELETE", `/handoff/${u.orgId}/${chatId}/1`, user);
    expect(del2.status).toBe(200);
    expect((await rawCall("GET", `/handoff/${u.orgId}/${chatId}/1`, user)).status).toBe(404);
  });

  it("rejects SHA-256 mismatch (400), >64 MiB (413), bad epoch (400), and cross-org access (403)", async () => {
    const u = newUser("hfv");
    const user = userBearer(u);
    const chatId = `chat-${rand()}`;
    const payload = new TextEncoder().encode("bundle-bytes");

    const badSha = await rawCall("PUT", `/handoff/${u.orgId}/${chatId}/1`, user, payload, {
      [HANDOFF_SHA256_HEADER]: "0".repeat(64)
    });
    expect(badSha.status).toBe(400);
    expect(await badSha.json()).toMatchObject({ error: "sha_mismatch" });

    const tooLarge = await rawCall("PUT", `/handoff/${u.orgId}/${chatId}/1`, user, new Uint8Array(0), {
      "content-length": String(MAX_HANDOFF_BYTES + 1)
    });
    expect(tooLarge.status).toBe(413);
    expect(await tooLarge.json()).toMatchObject({ error: "too_large" });

    for (const badEpoch of ["0", "-1", "abc", "1000000001"]) {
      expect((await rawCall("GET", `/handoff/${u.orgId}/${chatId}/${badEpoch}`, user)).status, badEpoch).toBe(400);
    }

    const otherOrg = `Bearer ${u.userId}@org2`;
    expect((await rawCall("PUT", `/handoff/${u.orgId}/${chatId}/1`, otherOrg, payload)).status).toBe(403);
    expect((await rawCall("GET", `/handoff/${u.orgId}/${chatId}/1`, otherOrg)).status).toBe(403);
    expect((await rawCall("DELETE", `/handoff/${u.orgId}/${chatId}/1`, otherOrg)).status).toBe(403);
  });

  it("expires bundles after 24h on GET and cleans them up in cron", async () => {
    const u = newUser("hfx");
    const user = userBearer(u);
    const chatId = `chat-${rand()}`;
    const expiredKey = handoffKey(u.orgId, u.userId, chatId, 1);
    const freshKey = handoffKey(u.orgId, u.userId, chatId, 2);
    const now = Date.now();

    await env.BLOBS.put(expiredKey, new TextEncoder().encode("old"), {
      customMetadata: { sha256: "a".repeat(64), uploadedAt: String(now - HANDOFF_TTL_MS - 1000), expiresAt: String(now - 1000), sizeBytes: "3", uploadedBy: u.userId }
    });
    await env.BLOBS.put(freshKey, new TextEncoder().encode("new"), {
      customMetadata: { sha256: "b".repeat(64), uploadedAt: String(now), expiresAt: String(now + HANDOFF_TTL_MS), sizeBytes: "3", uploadedBy: u.userId }
    });

    const getExpired = await rawCall("GET", `/handoff/${u.orgId}/${chatId}/1`, user);
    expect(getExpired.status).toBe(404);
    expect(await env.BLOBS.head(expiredKey)).toBeNull();

    // Put another expired bundle to verify cleanupExpiredHandoffs directly.
    const expiredKey2 = handoffKey(u.orgId, u.userId, chatId, 3);
    await env.BLOBS.put(expiredKey2, new TextEncoder().encode("old2"), {
      customMetadata: { sha256: "c".repeat(64), uploadedAt: String(now - HANDOFF_TTL_MS - 1000), expiresAt: String(now - 1000), sizeBytes: "4", uploadedBy: u.userId }
    });
    const deletedCount = await cleanupExpiredHandoffs(env, now);
    expect(deletedCount).toBeGreaterThanOrEqual(1);
    expect(await env.BLOBS.head(expiredKey2)).toBeNull();
    expect(await env.BLOBS.head(freshKey)).not.toBeNull();
    await rawCall("DELETE", `/handoff/${u.orgId}/${chatId}/2`, user);
  });

  it("gates runner PUT/GET by runnerChatGate and denies runner DELETE", async () => {
    const u = newUser("hfr");
    const user = userBearer(u);
    const main = await readySession(u);
    const otherChat = `lc-${rand()}`;
    await push(user, [
      upsert("chats", main.chatId, { deviceId: main.deviceId, spaceId: main.spaceId, title: "cloud" }, "laptop"),
      upsert("chats", otherChat, { deviceId: "laptop-1", spaceId: main.spaceId, title: "mac" }, "laptop")
    ]);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/reach`, user, { reach: "isolated" })).status).toBe(200);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    const payload = new TextEncoder().encode("runner-bundle");

    // Own chat: PUT and GET allowed, DELETE forbidden (403).
    expect((await rawCall("PUT", `/handoff/${u.orgId}/${main.chatId}/1`, runner, payload)).status).toBe(200);
    expect((await rawCall("GET", `/handoff/${u.orgId}/${main.chatId}/1`, runner)).status).toBe(200);
    expect((await rawCall("DELETE", `/handoff/${u.orgId}/${main.chatId}/1`, runner)).status).toBe(403);

    // Other chat while isolated: PUT and GET denied (403).
    expect((await rawCall("PUT", `/handoff/${u.orgId}/${otherChat}/1`, runner, payload)).status).toBe(403);
    expect((await rawCall("GET", `/handoff/${u.orgId}/${otherChat}/1`, runner)).status).toBe(403);

    await rawCall("DELETE", `/handoff/${u.orgId}/${main.chatId}/1`, user);
  });
});

describe("atomic move-host CAS and immediate runner revocation", () => {
  it("increments hostEpoch on valid move, rejects stale/wrong CAS with 409, broadcasts update, and revokes old Cloud runner immediately", async () => {
    const u = newUser("mh");
    const user = userBearer(u);
    const main = await readySession(u);
    const laptop = `laptop-${rand()}`;
    await push(user, [
      upsert("devices", laptop, { name: "MacBook" }, laptop),
      upsert("chats", main.chatId, { deviceId: main.deviceId, spaceId: main.spaceId, cwd: "/home/user/app", branch: "main", title: "work" }, laptop)
    ]);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;

    // Warm the 5-minute isolate cache in runner-access.ts!
    expect((await call("GET", `/chat2/${main.chatId}/stats`, runner)).status).toBe(200);

    // Open both ChatRoom WS and RegistryRoom WS as the Cloud runner.
    const chatWs = await openWs(`/chat2/${main.chatId}/ws?device=${main.deviceId}`, runner);
    const regWs = await openWs("/registry/org1/ws", runner);
    regWs.socket.send(JSON.stringify({ t: "hello", cursor: null, device: main.deviceId }));
    await expect.poll(() => regWs.frames.some((f) => f.t === "state")).toBe(true);

    // Also open a user RegistryRoom WS to observe broadcast.
    const userRegWs = await openWs("/registry/org1/ws", user);
    userRegWs.socket.send(JSON.stringify({ t: "hello", cursor: null, device: laptop }));
    await expect.poll(() => userRegWs.frames.some((f) => f.t === "state")).toBe(true);

    // Runner cannot call move-host (403).
    expect(
      (
        await call("POST", `/registry/${u.orgId}/move-host`, runner, {
          chatId: main.chatId,
          fromDeviceId: main.deviceId,
          toDeviceId: laptop,
          expectedEpoch: 0
        })
      ).status
    ).toBe(403);

    // Runner cannot overwrite hostEpoch or dormantCloudDeviceId via /push.
    const tampered = await push(
      runner,
      [upsert("chats", main.chatId, { hostEpoch: 50, dormantCloudDeviceId: "cloud-evil" }, main.deviceId)],
      main.deviceId
    );
    expect(tampered.applied).toBe(0);
    expect(tampered.rejected?.length).toBe(1);

    // Wrong fromDeviceId -> 409.
    const wrongFrom = await call("POST", `/registry/${u.orgId}/move-host`, user, {
      chatId: main.chatId,
      fromDeviceId: "cloud-wrong",
      toDeviceId: laptop,
      expectedEpoch: 0
    });
    expect(wrongFrom.status).toBe(409);
    expect(await wrongFrom.json()).toMatchObject({ error: "host_epoch_conflict", currentDeviceId: main.deviceId, currentEpoch: 0 });

    // Stale expectedEpoch -> 409.
    const staleEpoch = await call("POST", `/registry/${u.orgId}/move-host`, user, {
      chatId: main.chatId,
      fromDeviceId: main.deviceId,
      toDeviceId: laptop,
      expectedEpoch: 5
    });
    expect(staleEpoch.status).toBe(409);
    expect(await staleEpoch.json()).toMatchObject({ error: "host_epoch_conflict", currentDeviceId: main.deviceId, currentEpoch: 0 });

    // Missing chat -> 404.
    expect(
      (
        await call("POST", `/registry/${u.orgId}/move-host`, user, {
          chatId: `missing-${rand()}`,
          fromDeviceId: main.deviceId,
          toDeviceId: laptop,
          expectedEpoch: 0
        })
      ).status
    ).toBe(404);

    // Valid move Cloud -> Mac!
    const moved = await call("POST", `/registry/${u.orgId}/move-host`, user, {
      chatId: main.chatId,
      fromDeviceId: main.deviceId,
      toDeviceId: laptop,
      expectedEpoch: 0,
      cwd: "/Users/dev/app",
      branch: "feat/handoff",
      dormantCloudDeviceId: main.deviceId
    });
    expect(moved.status, await moved.clone().text()).toBe(200);
    expect(await moved.json()).toMatchObject({
      ok: true,
      chatId: main.chatId,
      fromDeviceId: main.deviceId,
      toDeviceId: laptop,
      hostEpoch: 1
    });

    // Broadcast received on user WS.
    await expect
      .poll(() =>
        userRegWs.frames.some(
          (f) =>
            f.t === "rows" &&
            Array.isArray(f.rows) &&
            (f.rows as WireRow[]).some((r) => r.id === main.chatId && r.fields.deviceId === laptop && r.fields.hostEpoch === 1)
        )
      )
      .toBe(true);

    // Old Cloud runner's open WS connections are closed immediately.
    await expect.poll(() => chatWs.closed).toEqual([4403]);
    await expect.poll(() => regWs.closed).toEqual([1012]);

    // Old Cloud runner is IMMEDIATELY revoked from chat2/{chatId} (even within 5-min cache TTL!).
    expect((await call("GET", `/chat2/${main.chatId}/stats`, runner)).status).toBe(403);
    expect((await call("POST", `/chat2/${main.chatId}/rows?device=${main.deviceId}&batchId=b1`, runner, {})).status).toBe(403);

    // Replaying the stale move gets 409.
    const replay = await call("POST", `/registry/${u.orgId}/move-host`, user, {
      chatId: main.chatId,
      fromDeviceId: main.deviceId,
      toDeviceId: laptop,
      expectedEpoch: 0
    });
    expect(replay.status).toBe(409);
    expect(await replay.json()).toMatchObject({ error: "host_epoch_conflict", currentDeviceId: laptop, currentEpoch: 1 });

    // Moving back to dormant Cloud VM clears dormantCloudDeviceId and re-admits the Cloud runner!
    const movedBack = await call("POST", `/registry/${u.orgId}/move-host`, user, {
      chatId: main.chatId,
      fromDeviceId: laptop,
      toDeviceId: main.deviceId,
      expectedEpoch: 1,
      cwd: "/home/user/app",
      dormantCloudDeviceId: null
    });
    expect(movedBack.status, await movedBack.clone().text()).toBe(200);
    expect(await movedBack.json()).toMatchObject({ ok: true, hostEpoch: 2 });
    const rowAfter = find(await rows(user), "chats", main.chatId)!;
    expect(rowAfter.fields.deviceId).toBe(main.deviceId);
    expect(rowAfter.fields.hostEpoch).toBe(2);
    expect("dormantCloudDeviceId" in rowAfter.fields).toBe(false);
    expect((await call("GET", `/chat2/${main.chatId}/stats`, runner)).status).toBe(200);

    userRegWs.socket.close();
  });
});

describe("Cloud detach/attach dormant VM preservation and sweepOrphans", () => {
  it("detaches to sleep without deleting, ignores autoWake, survives sweepOrphans while chat lives on Mac, reuses exact VM on attach, and deletes when chat is deleted", async () => {
    const u = newUser("da");
    const user = userBearer(u);
    const main = await readySession(u);
    const laptop = `laptop-${rand()}`;
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    await push(user, [upsert("chats", main.chatId, { deviceId: laptop, spaceId: main.spaceId, hostEpoch: 1 }, laptop)], laptop);

    // Runner cannot detach or attach (403).
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/detach`, runner, {})).status).toBe(403);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/attach`, runner, {})).status).toBe(403);

    // Active run defers sleep unless forced.
    expect((await call("POST", "/runner/heartbeat", runner, { activeRuns: 1, clients: 0 })).status).toBe(200);
    const deferred = await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/detach`, user, {});
    expect(deferred.status).toBe(200);
    expect(await deferred.json()).toMatchObject({ deferredSleep: true, session: { detached: true, state: "ready" } });

    // Force detach puts the Boat VM to sleep (NEVER deleting it!).
    const detached = await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/detach`, user, { force: true });
    expect(detached.status).toBe(200);
    expect(await detached.json()).toMatchObject({ deferredSleep: false, session: { detached: true } });
    await waitForSession(u, main.chatId, "sleeping");
    expect((await boatState()).calls.some((c) => c.sandboxId === main.sandboxId && c.method === "DELETE")).toBe(false);

    // autoWake ignores the detached dormant session.
    expect((await call("POST", `/device/${main.deviceId}/nudge`, user, { chatId: main.chatId })).status).toBe(200);
    await new Promise((r) => setTimeout(r, 200));
    expect((await session(u, main.chatId))?.state).toBe("sleeping");

    // sweepOrphans does NOT delete detached VM while chat row exists on Mac.
    await sweepOrphansAt(u, 20 * 60_000);
    const afterKeep = (await session(u, main.chatId))!;
    expect(afterKeep.state).toBe("sleeping");
    expect(afterKeep.sandbox?.id).toBe(main.sandboxId);

    // attach reuses the EXACT dormant Boat VM!
    const attached = await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/attach`, user, { handoffEpoch: 2 });
    expect(attached.status, await attached.clone().text()).toBe(200);
    const attachBody = (await attached.json()) as { reused: boolean; session: SessionView & { detached?: boolean; handoffEpoch?: number } };
    expect(attachBody.reused).toBe(true);
    expect(attachBody.session.detached).toBeUndefined();
    expect(attachBody.session.handoffEpoch).toBe(2);
    expect(attachBody.session.sandbox?.id).toBe(main.sandboxId);
    // Simulate the runner coming back online after wake.
    await runnerToken(u, main.deviceId, main.key);
    await waitForSession(u, main.chatId, "ready");

    // Deleting the chat row causes sweepOrphans to delete the dormant VM.
    await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/detach`, user, { force: true });
    await waitForSession(u, main.chatId, "sleeping");
    await push(user, [{ kind: "chats", id: main.chatId, op: "delete", hlc: encodeHlc(Date.now(), clock++, laptop) }], laptop);
    await sweepOrphansAt(u, 20 * 60_000);
    await expect.poll(async () => (await sessions(u)).some((s) => s.chatId === main.chatId), { timeout: 15_000, interval: 50 }).toBe(false);
    expect((await boatState()).calls.some((c) => c.sandboxId === main.sandboxId && c.method === "DELETE")).toBe(true);
  });

  it("provisions a new VM with PACIFIC_CLOUD_HANDOFF_EPOCH when attaching a local chat with no prior Cloud session", async () => {
    const u = newUser("an");
    const user = userBearer(u);
    const { spaceId } = await enableCloud(u);
    const chatId = `local-${rand()}`;

    const attached = await call("POST", `/cloud/${u.orgId}/sessions/${chatId}/attach`, user, {
      repo: REPO,
      spaceId,
      branch: "feat/new-move",
      handoffEpoch: 3
    });
    expect(attached.status, await attached.clone().text()).toBe(200);
    const body = (await attached.json()) as { reused: boolean; session: SessionView & { handoffEpoch?: number } };
    expect(body.reused).toBe(false);
    expect(body.session.handoffEpoch).toBe(3);

    await expect
      .poll(
        async () => {
          const found = (await boatState()).sandboxes.find((s) => s.env.PACIFIC_CLOUD_CHAT === chatId);
          return found?.env.PACIFIC_CLOUD_HANDOFF_EPOCH;
        },
        { timeout: 10_000, interval: 50 }
      )
      .toBe("3");
  });
});

describe("smart subagent placement (shared vs fresh)", () => {
  it("placement: 'shared' reuses parent Boat VM with zero extra sandbox creates and safe delete", async () => {
    const u = newUser("ps");
    const user = userBearer(u);
    const main = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    const childId = `shared-${rand()}`;
    const created = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: childId,
      parentChatId: main.chatId,
      placement: "shared",
      config: { harness: "claude-code" }
    });
    expect(created.status, await created.clone().text()).toBe(200);
    const child = (await created.json()) as SessionView & { sharedSandbox?: boolean };
    expect(child.deviceId).toBe(main.deviceId);
    expect(child.sharedSandbox).toBe(true);
    expect(child.sandbox?.id).toBe(main.sandboxId);

    // Zero extra VM creates or forks for this child or parent!
    const childCalls = (await boatState()).calls.filter(
      (c) =>
        (c.method === "POST" &&
          c.path === "/sandboxes" &&
          (c.body as { env?: Record<string, string> } | undefined)?.env?.PACIFIC_CLOUD_CHAT === childId) ||
        (c.method === "POST" && c.path === `/sandboxes/${main.sandboxId}/fork`)
    );
    expect(childCalls).toHaveLength(0);

    // Single VM is not double-counted in awakeSessions.
    expect((await status(u)).awakeSessions).toBe(1);

    // Child chat row points to parent's deviceId.
    const row = find(await rows(user), "chats", childId)!;
    expect(row.fields).toMatchObject({ deviceId: main.deviceId, parentChatId: main.chatId });

    // Deleting the shared child leaves parent VM alive and intact.
    expect((await call("DELETE", `/cloud/${u.orgId}/sessions/${childId}`, runner)).status).toBe(200);
    expect((await session(u, main.chatId))?.state).toBe("ready");
    expect((await boatState()).calls.some((c) => c.sandboxId === main.sandboxId && c.method === "DELETE")).toBe(false);
    expect((await call("POST", "/runner/heartbeat", runner, { activeRuns: 0, clients: 0 })).status).toBe(200);
  });

  it("placement: 'fresh' forks parent's Boat VM, and falls back to create if fork fails", async () => {
    const u = newUser("pf");
    const main = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;

    const forkedChild = `fresh-${rand()}`;
    const res1 = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: forkedChild,
      parentChatId: main.chatId,
      placement: "fresh",
      config: { harness: "codex" }
    });
    expect(res1.status, await res1.clone().text()).toBe(200);
    const child1 = (await res1.json()) as SessionView;
    expect(child1.deviceId).not.toBe(main.deviceId);
    await expect
      .poll(async () => (await boatState()).calls.some((c) => c.method === "POST" && c.path === `/sandboxes/${main.sandboxId}/fork`), {
        timeout: 10_000,
        interval: 50
      })
      .toBe(true);

    // Free the awake slot before spawning the fallback child (test config maxAwake = 2).
    expect((await call("DELETE", `/cloud/${u.orgId}/sessions/${forkedChild}`, runner)).status).toBe(200);
    await expect.poll(async () => (await sessions(u)).some((s) => s.chatId === forkedChild), { timeout: 15_000, interval: 50 }).toBe(false);

    // Inject definitive non-creation fork error (501 unsupported) and verify clean fallback to POST /sandboxes.
    await boatControl("__fail", { sandboxId: main.sandboxId, op: "fork", status: 501, code: "fork_unsupported" });
    const fallbackChild = `fallback-${rand()}`;
    const res2 = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: fallbackChild,
      parentChatId: main.chatId,
      placement: "fresh",
      config: { harness: "codex" }
    });
    expect(res2.status, await res2.clone().text()).toBe(200);
    await expect
      .poll(
        async () =>
          (await boatState()).calls.some(
            (c) =>
              c.method === "POST" &&
              c.path === "/sandboxes" &&
              (c.body as { env?: Record<string, string> } | undefined)?.env?.PACIFIC_CLOUD_CHAT === fallbackChild
          ),
        { timeout: 10_000, interval: 50 }
      )
      .toBe(true);
  });
});
