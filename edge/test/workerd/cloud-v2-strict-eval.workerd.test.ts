import { env, runDurableObjectAlarm, runInDurableObject, SELF } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { runCloudCron } from "../../src/cloud/billing";
import {
  HANDOFF_EXPIRES_HEADER,
  HANDOFF_SHA256_HEADER,
  HANDOFF_TTL_MS,
  cleanupExpiredHandoffs,
  handoffKey
} from "../../src/cloud/handoff";
import {
  QUIESCE_ABORT_PARK_COMMAND,
  QUIESCE_PARK_COMMAND,
  STOP_ENGINE_COMMAND,
  WAKE_OR_START_COMMAND
} from "../../src/cloud/install-script";
import { cloudAccountName } from "../../src/cloud/policy";
import {
  SECRET_SCRUB_AND_VERIFY_COMMAND,
  projectBakeryStub,
  projectSnapshotName,
  type ProjectSnapshotRecord
} from "../../src/cloud/project-bakery";
import { decodeDeviceFrame, encodeDeviceFrame } from "../../src/device-room";
import type { Env } from "../../src/env";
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

const typedEnv = () => env as unknown as Env;
const rand = () => crypto.randomUUID().slice(0, 8);
let clock = 0;

const accountStub = (u: TestUser) =>
  typedEnv().CLOUD_ACCOUNTS!.get(typedEnv().CLOUD_ACCOUNTS!.idFromName(cloudAccountName(u.orgId, u.userId)));

const adminHeaders = { authorization: "Bearer test-admin-token" };

const upsert = (kind: string, id: string, set: Op["set"], device: string): Op => ({
  kind,
  id,
  op: "upsert",
  set,
  hlc: encodeHlc(Date.now(), clock++, device)
});

type WireRow = { kind: string; id: string; deleted: boolean; fields: Record<string, unknown> };

const pushRegistry = async (orgId: string, bearer: string, ops: Op[], device = "mac-1") => {
  const reply = await call("POST", `/registry/${orgId}/push?device=${device}`, bearer, { batch: `b-${rand()}`, ops });
  expect(reply.status, await reply.clone().text()).toBe(200);
  return (await reply.json()) as { applied: number; rejected?: { kind: string; id: string; error: string }[] };
};

const registryRows = async (orgId: string, bearer: string) =>
  ((await (await call("GET", `/registry/${orgId}/rows`, bearer)).json()) as { rows: WireRow[] }).rows;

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

const sha256Hex = async (bytes: Uint8Array): Promise<string> => {
  const buf = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(buf).set(bytes);
  const digest = await crypto.subtle.digest("SHA-256", buf);
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
};

const signBoatWebhook = async (
  secret: string,
  deliveryId: string,
  timestamp: string,
  rawBody: string
): Promise<string> => {
  const key = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"]
  );
  const sig = new Uint8Array(
    await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(`${deliveryId}.${timestamp}.${rawBody}`))
  );
  return `v1=${[...sig].map((b) => b.toString(16).padStart(2, "0")).join("")}`;
};

const postBoatWebhookRaw = async (
  rawBody: string,
  headers: Record<string, string>
) =>
  SELF.fetch("https://edge.test/webhooks/boat", {
    method: "POST",
    headers: { "content-type": "application/json", ...headers },
    body: rawBody
  });

const postBoatWebhook = async (
  payload: Record<string, unknown>,
  options: { deliveryId?: string; timestamp?: string; signature?: string; headerTimestamp?: string } = {}
) => {
  const deliveryId = options.deliveryId ?? `evt_${crypto.randomUUID().slice(0, 12)}`;
  const signedTs = options.timestamp ?? String(Math.floor(Date.now() / 1000));
  const rawBody = JSON.stringify({ id: deliveryId, createdAt: new Date().toISOString(), ...payload });
  const signature = options.signature ?? (await signBoatWebhook("boat_whsec_test", deliveryId, signedTs, rawBody));
  return postBoatWebhookRaw(rawBody, {
    "x-ascii-event": String(payload.type ?? ""),
    "x-ascii-delivery": deliveryId,
    "x-ascii-timestamp": options.headerTimestamp ?? signedTs,
    "x-ascii-signature": signature
  });
};

const decodeWrappedScript = (cmd: string): string => {
  const m = /printf %s '([A-Za-z0-9+/=]+)' \| base64 -d/.exec(cmd);
  return m ? atob(m[1]!) : cmd;
};

const sweepOrphansAt = (u: TestUser, aheadMs: number) =>
  runInDurableObject(accountStub(u), async (instance) => {
    await (instance as unknown as { sweepOrphans(now: number): Promise<void> }).sweepOrphans(Date.now() + aheadMs);
  });

const openDeviceHostWs = async (deviceId: string, bearer: string) => {
  const reply = await SELF.fetch(`https://edge.test/device/${deviceId}/ws?role=host&nudgeAck=1`, {
    headers: { authorization: bearer, upgrade: "websocket" }
  });
  expect(reply.status).toBe(101);
  const socket = reply.webSocket!;
  socket.accept();
  socket.binaryType = "arraybuffer";
  const nudges: { chatId: string; payload: string }[] = [];
  socket.addEventListener("message", (event) => {
    const frame = decodeDeviceFrame(new Uint8Array(event.data as ArrayBuffer));
    if (frame.header.k === "nudge") {
      const text = new TextDecoder().decode(frame.payload);
      nudges.push({ chatId: frame.header.s, payload: text });
    }
  });
  return { socket, nudges };
};

const vaultCalls = async () => {
  const res = await typedEnv().VAULT!.calls();
  return res as { method: string; args: unknown[] }[];
};

describe("Strict Eval 1: Warm park vs cold wake & nudge safety", () => {
  it("parks via quiesce --park without systemctl stop, sets warmUntil ~10m ahead, and records wakeKind warm vs cold (resize & expired)", async () => {
    const u = newUser("s1-warm");
    const s = await readySession(u);

    const beforeSleep = Date.now();
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/sleep`, userBearer(u), {})).status).toBe(200);
    await waitForSession(u, s.chatId, "sleeping");

    const sleeping = (await session(u, s.chatId)) as SessionView & { warmUntil?: number };
    expect(sleeping.warmUntil).toBeGreaterThanOrEqual(beforeSleep + 9 * 60_000);
    expect(sleeping.warmUntil).toBeLessThanOrEqual(Date.now() + 11 * 60_000);

    const sleepCmds = (await boatState()).calls
      .filter((c) => c.sandboxId === s.sandboxId && c.path.endsWith("/commands"))
      .map((c) => String(c.body?.command ?? ""));
    expect(sleepCmds).toContain(QUIESCE_PARK_COMMAND);
    expect(sleepCmds).not.toContain(STOP_ENGINE_COMMAND);
    expect(sleepCmds.some((c) => c.includes("systemctl stop pacific-cloud"))).toBe(false);

    // 1a) Warm wake within 10-min window
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/wake`, userBearer(u), {})).status).toBe(200);
    await waitForSession(u, s.chatId, "starting");
    await expect
      .poll(async () =>
        (await boatState()).calls.some(
          (c) => c.sandboxId === s.sandboxId && c.body?.command === WAKE_OR_START_COMMAND
        )
      )
      .toBe(true);
    await runnerToken(u, s.deviceId, s.key);
    await waitForSession(u, s.chatId, "ready");

    const adminWakes1 = await SELF.fetch(
      `https://edge.test/admin/cloud/wakes?orgId=${u.orgId}&userId=${u.userId}`,
      { headers: adminHeaders }
    );
    expect(adminWakes1.status).toBe(200);
    const wakes1 = ((await adminWakes1.json()) as { wakes: { wakeKind?: string }[] }).wakes;
    expect(wakes1.at(-1)?.wakeKind).toBe("warm");

    // 1b) Cold wake when resizing (machine: "large") even inside warm window
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/sleep`, userBearer(u), {})).status).toBe(200);
    await waitForSession(u, s.chatId, "sleeping");
    expect((await session(u, s.chatId) as SessionView & { warmUntil?: number }).warmUntil).toBeGreaterThan(Date.now());

    expect((await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/wake`, userBearer(u), { machine: "large" })).status).toBe(200);
    await waitForSession(u, s.chatId, "starting");
    await runnerToken(u, s.deviceId, s.key);
    await waitForSession(u, s.chatId, "ready");
    expect((await session(u, s.chatId))?.machine).toBe("large");

    const wakes2 = ((await (
      await SELF.fetch(`https://edge.test/admin/cloud/wakes?orgId=${u.orgId}&userId=${u.userId}`, { headers: adminHeaders })
    ).json()) as { wakes: { wakeKind?: string }[] }).wakes;
    expect(wakes2.at(-1)?.wakeKind).toBe("cold");

    // 1c) Cold wake after warmUntil has expired
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/sleep`, userBearer(u), {})).status).toBe(200);
    await waitForSession(u, s.chatId, "sleeping");
    await runInDurableObject(accountStub(u), async (inst, state) => {
      const expiredAt = Date.now() - 1000;
      const rec = (await state.storage.get<Record<string, unknown>>(`session:${s.chatId}`))!;
      rec.warmUntil = expiredAt;
      await state.storage.put(`session:${s.chatId}`, rec);
      const cached = (inst as unknown as { sessions: Map<string, { warmUntil?: number }> }).sessions.get(s.chatId);
      if (cached) cached.warmUntil = expiredAt;
    });

    expect((await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/wake`, userBearer(u), {})).status).toBe(200);
    await waitForSession(u, s.chatId, "starting");
    await runnerToken(u, s.deviceId, s.key);
    await waitForSession(u, s.chatId, "ready");

    const wakes3 = ((await (
      await SELF.fetch(`https://edge.test/admin/cloud/wakes?orgId=${u.orgId}&userId=${u.userId}`, { headers: adminHeaders })
    ).json()) as { wakes: { wakeKind?: string }[] }).wakes;
    expect(wakes3.at(-1)?.wakeKind).toBe("cold");
  });

  it("declines sleep on quiesce exit 75, keeps session ready, and never calls Boat POST /stop", async () => {
    const u = newUser("s1-busy");
    const s = await readySession(u);
    await boatControl("__set", { sandboxId: s.sandboxId, quiesceExit: 75 });

    const beforeStops = (await boatState()).calls.filter(
      (c) => c.sandboxId === s.sandboxId && c.method === "POST" && c.path.endsWith("/stop")
    ).length;

    expect((await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/sleep`, userBearer(u), {})).status).toBe(200);
    await waitForSession(u, s.chatId, "ready");
    await expect
      .poll(async () =>
        (await boatState()).calls.some(
          (c) => c.sandboxId === s.sandboxId && c.body?.command === QUIESCE_PARK_COMMAND
        )
      )
      .toBe(true);

    // Wait briefly to confirm SleepWorkflow exited without stopping.
    await new Promise((r) => setTimeout(r, 150));
    expect((await session(u, s.chatId))?.state).toBe("ready");
    const afterStops = (await boatState()).calls.filter(
      (c) => c.sandboxId === s.sandboxId && c.method === "POST" && c.path.endsWith("/stop")
    ).length;
    expect(afterStops).toBe(beforeStops);
  });

  it("runs QUIESCE_ABORT_PARK_COMMAND if Boat POST /stop fails after quiesce --park succeeded", async () => {
    const u = newUser("s1-abort");
    const s = await readySession(u);
    await boatControl("__fail", {
      sandboxId: s.sandboxId,
      op: "stop",
      status: 403,
      code: "api_key_action_forbidden",
      action: "sandbox.stop",
      times: 1
    });

    expect((await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/sleep`, userBearer(u), {})).status).toBe(200);
    await expect
      .poll(async () =>
        (await boatState()).calls.some(
          (c) => c.sandboxId === s.sandboxId && c.body?.command === QUIESCE_ABORT_PARK_COMMAND
        ),
        { timeout: 15_000, interval: 50 }
      )
      .toBe(true);

    const cmds = (await boatState()).calls
      .filter((c) => c.sandboxId === s.sandboxId && c.path.endsWith("/commands"))
      .map((c) => String(c.body?.command ?? ""));
    const parkIdx = cmds.indexOf(QUIESCE_PARK_COMMAND);
    const abortIdx = cmds.indexOf(QUIESCE_ABORT_PARK_COMMAND);
    expect(parkIdx).toBeGreaterThanOrEqual(0);
    expect(abortIdx).toBeGreaterThan(parkIdx);
    expect(QUIESCE_ABORT_PARK_COMMAND).toContain('pacific" wake --abort-sleep');
  });

  it("wakes cleanly on nudges sent while stopping and while sleeping without dropping or double-consuming", async () => {
    const u = newUser("s1-nudge");
    const s = await readySession(u);
    const user = userBearer(u);

    // Trigger sleep -> state enters stopping
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/sleep`, user, {})).status).toBe(200);
    await waitForSession(u, s.chatId, "stopping");

    // Send nudge while stopping (sets pendingWake AND queues durably in DeviceRoom)
    const nudge1 = await call("POST", `/device/${s.deviceId}/nudge`, user, { chatId: s.chatId });
    expect(nudge1.status).toBe(200);
    expect(await nudge1.json()).toMatchObject({ queued: true });

    // Session must automatically transition back to starting -> ready after sleep completes
    await waitForSession(u, s.chatId, "starting");
    await runnerToken(u, s.deviceId, s.key);
    await waitForSession(u, s.chatId, "ready");

    // Host connects with nudgeAck=1 -> receives queued nudge exactly once
    const host1 = await openDeviceHostWs(s.deviceId, user);
    await expect.poll(() => host1.nudges.filter((n) => n.chatId === s.chatId).length, { timeout: 5_000 }).toBe(1);
    const receipt1 = JSON.parse(host1.nudges[0]!.payload) as { chatId: string; token: string };
    expect(receipt1.chatId).toBe(s.chatId);
    host1.socket.send(
      encodeDeviceFrame({ s: s.chatId, k: "nudgeAck" }, new TextEncoder().encode(JSON.stringify(receipt1)))
    );
    await new Promise((r) => setTimeout(r, 150));
    expect(host1.nudges.filter((n) => n.chatId === s.chatId).length).toBe(1);
    host1.socket.close();

    // Sleep to completion, then nudge while sleeping
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/sleep`, user, {})).status).toBe(200);
    await waitForSession(u, s.chatId, "sleeping");
    const nudge2 = await call("POST", `/device/${s.deviceId}/nudge`, user, { chatId: s.chatId });
    expect(nudge2.status).toBe(200);
    expect(await nudge2.json()).toMatchObject({ queued: true });

    await waitForSession(u, s.chatId, "starting");
    await runnerToken(u, s.deviceId, s.key);
    await waitForSession(u, s.chatId, "ready");

    const host2 = await openDeviceHostWs(s.deviceId, user);
    await expect.poll(() => host2.nudges.filter((n) => n.chatId === s.chatId).length, { timeout: 5_000 }).toBe(1);
    const receipt2 = JSON.parse(host2.nudges[0]!.payload) as { chatId: string; token: string };
    expect(receipt2.chatId).toBe(s.chatId);
    host2.socket.send(
      encodeDeviceFrame({ s: s.chatId, k: "nudgeAck" }, new TextEncoder().encode(JSON.stringify(receipt2)))
    );
    await new Promise((r) => setTimeout(r, 150));
    expect(host2.nudges.filter((n) => n.chatId === s.chatId).length).toBe(1);
    host2.socket.close();

    // Reconnecting again after ack receives ZERO duplicate nudges
    const host3 = await openDeviceHostWs(s.deviceId, user);
    await new Promise((r) => setTimeout(r, 150));
    expect(host3.nudges.filter((n) => n.chatId === s.chatId).length).toBe(0);
    host3.socket.close();
  });
});

describe("Strict Eval 2: Boat signed webhooks adversarial security & transitions", () => {
  it("rejects missing, invalid hex, tampered body, mismatched timestamp, stale (>300s), and future (>300s) signatures", async () => {
    const u = newUser("s2-sig");
    const s = await readySession(u);
    const nowSec = Math.floor(Date.now() / 1000);
    const deliveryId = `evt_adv_${rand()}`;
    const rawBody = JSON.stringify({
      id: deliveryId,
      type: "sandbox.degraded",
      data: { sandbox: { id: s.sandboxId }, healthCode: "host_disk_full" }
    });
    const validSig = await signBoatWebhook("boat_whsec_test", deliveryId, String(nowSec), rawBody);

    // Missing X-Ascii-Signature
    expect(
      (
        await postBoatWebhookRaw(rawBody, {
          "x-ascii-event": "sandbox.degraded",
          "x-ascii-delivery": deliveryId,
          "x-ascii-timestamp": String(nowSec)
        })
      ).status
    ).toBe(401);

    // Invalid hex signature
    expect(
      (
        await postBoatWebhookRaw(rawBody, {
          "x-ascii-event": "sandbox.degraded",
          "x-ascii-delivery": deliveryId,
          "x-ascii-timestamp": String(nowSec),
          "x-ascii-signature": `v1=${"z".repeat(64)}`
        })
      ).status
    ).toBe(401);

    // 1-byte tampered raw body (trailing space)
    expect(
      (
        await postBoatWebhookRaw(`${rawBody} `, {
          "x-ascii-event": "sandbox.degraded",
          "x-ascii-delivery": deliveryId,
          "x-ascii-timestamp": String(nowSec),
          "x-ascii-signature": validSig
        })
      ).status
    ).toBe(401);

    // Wrong timestamp header (signed with nowSec, sent with nowSec - 1)
    expect(
      (
        await postBoatWebhookRaw(rawBody, {
          "x-ascii-event": "sandbox.degraded",
          "x-ascii-delivery": deliveryId,
          "x-ascii-timestamp": String(nowSec - 1),
          "x-ascii-signature": validSig
        })
      ).status
    ).toBe(401);

    // Stale timestamp (>300s in past)
    const stale = await postBoatWebhook(
      { type: "sandbox.degraded", data: { sandbox: { id: s.sandboxId }, healthCode: "host_disk_full" } },
      { timestamp: String(nowSec - 305) }
    );
    expect(stale.status).toBe(401);

    // Future timestamp (>300s in future)
    const future = await postBoatWebhook(
      { type: "sandbox.degraded", data: { sandbox: { id: s.sandboxId }, healthCode: "host_disk_full" } },
      { timestamp: String(nowSec + 305) }
    );
    expect(future.status).toBe(401);

    // Session state was never mutated by rejected deliveries
    expect(((await session(u, s.chatId)) as SessionView & { healthCode?: string }).healthCode).toBeUndefined();
  });

  it("dedupes replayed X-Ascii-Delivery, applies state transitions, and handles unknown sandboxId cleanly", async () => {
    const u = newUser("s2-tx");
    const s = await readySession(u);

    // sandbox.hydrated sets diskHydrating: false
    const hydrated = await postBoatWebhook({ type: "sandbox.hydrated", data: { sandbox: { id: s.sandboxId } } });
    expect(hydrated.status).toBe(200);
    expect(((await session(u, s.chatId)) as SessionView & { diskHydrating?: boolean }).diskHydrating).toBe(false);

    // sandbox.degraded with healthCode: "host_disk_full"
    const replayId = `evt_replay_${rand()}`;
    const degraded1 = await postBoatWebhook(
      { type: "sandbox.degraded", data: { sandbox: { id: s.sandboxId }, healthCode: "host_disk_full" } },
      { deliveryId: replayId }
    );
    expect(degraded1.status).toBe(200);
    expect(await degraded1.json()).toEqual({ received: true, handled: true });
    expect(((await session(u, s.chatId)) as SessionView & { healthCode?: string }).healthCode).toBe("host_disk_full");

    // Replaying exact same X-Ascii-Delivery is deduped and does NOT mutate state
    const degraded2 = await postBoatWebhook(
      { type: "sandbox.archived", data: { sandbox: { id: s.sandboxId }, previousState: "ready", state: "archived" } },
      { deliveryId: replayId }
    );
    expect(degraded2.status).toBe(200);
    expect(await degraded2.json()).toEqual({ received: true, duplicate: true });
    const afterDup = (await session(u, s.chatId)) as SessionView & { healthCode?: string };
    expect(afterDup.state).toBe("ready");
    expect(afterDup.healthCode).toBe("host_disk_full");

    // sandbox.recovered clears healthCode
    const recovered = await postBoatWebhook({
      type: "sandbox.recovered",
      data: { sandbox: { id: s.sandboxId }, state: "ready" }
    });
    expect(recovered.status).toBe(200);
    expect(((await session(u, s.chatId)) as SessionView & { healthCode?: string }).healthCode).toBeUndefined();

    // sandbox.archived transitions awake session to sleeping with warmUntil (provider auto-stop)
    const beforeArchive = Date.now();
    const archived = await postBoatWebhook({
      type: "sandbox.archived",
      data: { sandbox: { id: s.sandboxId }, previousState: "ready", state: "archived" }
    });
    expect(archived.status).toBe(200);
    const sleeping = (await session(u, s.chatId)) as SessionView & { warmUntil?: number };
    expect(sleeping.state).toBe("sleeping");
    expect(sleeping.warmUntil).toBeGreaterThanOrEqual(beforeArchive + 9 * 60_000);

    // Unknown sandboxId with valid signature returns 200 cleanly without crashing
    const unknown = await postBoatWebhook({
      type: "sandbox.degraded",
      data: { sandbox: { id: "bx_doesnotexist" }, healthCode: "agent_silent" }
    });
    expect(unknown.status).toBe(200);
    expect(await unknown.json()).toEqual({ received: true, unknown: true });
  });
});

describe("Strict Eval 3: ProjectBakery & SnapshotBuildWorkflow zero-secret & reliability", () => {
  it("builds with noEnv:true, zero secrets in env, PACIFIC_CLOUD=1, PACIFIC_CLOUD_PREWARM=1, zero AMP_ORB, rate-limits & auth-gates", async () => {
    const orgId = `org-s3-${rand()}`;
    const u: TestUser = { userId: `u-s3-${rand()}`, orgId };
    const repo = { fullName: "acme/strict-bake", cloneUrl: "https://github.com/acme/strict-bake.git", defaultBranch: "main" };
    const expectedBase = await projectSnapshotName(orgId, u.userId, repo.fullName, repo.defaultBranch);
    const expectedName = `${expectedBase}-g1`;
    const secretToken = "ghs_super_secret_ephemeral_token_999";

    const rebuild = await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), {
      repo,
      cloneToken: secretToken
    });
    expect(rebuild.status).toBe(200);

    const bakery = projectBakeryStub(typedEnv(), orgId, u.userId)!;
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");

    const st = (await boatState()) as unknown as {
      calls: { method: string; path: string; sandboxId?: string; headers: Record<string, string>; body?: Record<string, unknown> }[];
      savedSnapshots: { name: string; sandboxId: string; noEnv?: boolean; env: Record<string, string> }[];
      sandboxes: { id: string; deleted: boolean; env: Record<string, string>; noEnv?: boolean }[];
    };
    const saved = st.savedSnapshots.find((sn) => sn.name === expectedName)!;
    expect(saved).toBeDefined();
    expect(saved.noEnv).toBe(true);
    expect(saved.env).toEqual({});

    const createCall = st.calls.find(
      (c) =>
        c.method === "POST" &&
        c.path === "/sandboxes" &&
        c.headers["idempotency-key"]?.startsWith(`snap-build-${expectedName}`)
    )!;
    expect(createCall).toBeDefined();
    expect(createCall.body?.noEnv).toBe(true);
    expect(createCall.body?.env).toBeUndefined();
    expect(JSON.stringify(createCall.body)).not.toContain(secretToken);
    expect(st.sandboxes.find((sb) => sb.id === saved.sandboxId)?.deleted).toBe(true);

    const buildCmds = st.calls
      .filter((c) => c.sandboxId === saved.sandboxId && c.path.endsWith("/commands"))
      .map((c) => decodeWrappedScript(String(c.body?.command ?? "")));
    const fetchScript = buildCmds.find((c) => c.includes("PACIFIC_HEAD_SHA="))!;
    const setupScript = buildCmds.find((c) => c.includes("PACIFIC_CLOUD_PREWARM=1"))!;
    expect(fetchScript).toBeDefined();
    expect(setupScript).toBeDefined();
    expect(setupScript).toContain("PACIFIC_CLOUD=1");
    expect(setupScript).toContain("PACIFIC_CLOUD_PREWARM=1");
    // Caller-supplied cloneToken must NEVER be used; token is minted via Vault inside fetch-repo ONLY
    expect(fetchScript).not.toContain(btoa(secretToken));
    expect(fetchScript).toContain(btoa("ghs_vault_ro_clone_tok"));
    expect(fetchScript).toContain("cleanup_tok\nunset GIT_ASKPASS");
    // run-setup must have ZERO clone token anywhere
    expect(setupScript).not.toContain(btoa(secretToken));
    expect(setupScript).not.toContain(btoa("ghs_vault_ro_clone_tok"));
    expect(setupScript).not.toContain("GIT_ASKPASS");
    expect(buildCmds.join("\n")).not.toContain("AMP_ORB");
    expect(SECRET_SCRUB_AND_VERIFY_COMMAND).not.toContain("AMP_ORB");

    // Second non-forced /snapshots/notify within 1h returns started: false
    const notify = await call("POST", `/cloud/${orgId}/snapshots/notify`, userBearer(u), { repo });
    expect(notify.status).toBe(200);
    expect(((await notify.json()) as { started: boolean }).started).toBe(false);

    // Forced /snapshots/rebuild by user succeeds even within 1h
    const forceRebuild = await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo });
    expect(forceRebuild.status).toBe(200);
    expect(((await forceRebuild.json()) as { started: boolean }).started).toBe(true);
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");

    // Runner calling /snapshots/rebuild gets 403
    const runnerUser = newUser("s3-auth");
    const sess = await readySession(runnerUser);
    const runner = `Bearer ${await runnerToken(runnerUser, sess.deviceId, sess.key)}`;
    const runnerRebuild = await call("POST", `/cloud/${runnerUser.orgId}/snapshots/rebuild`, runner, { repo });
    expect(runnerRebuild.status).toBe(403);
  });

  it("aborts snapshot save, deletes build VM, and preserves previous ready snapshot on SCRUB_FAILED", async () => {
    const orgId = `org-s3-scrub-${rand()}`;
    const u: TestUser = { userId: `u-s3-scrub-${rand()}`, orgId };
    const repo = { fullName: "acme/strict-scrub", cloneUrl: "https://github.com/acme/strict-scrub.git", defaultBranch: "main" };
    const expectedBase = await projectSnapshotName(orgId, u.userId, repo.fullName, repo.defaultBranch);
    const expectedName = `${expectedBase}-g1`;
    const expectedName2 = `${expectedBase}-g2`;
    const bakery = projectBakeryStub(typedEnv(), orgId, u.userId)!;

    // Seed initial ready snapshot
    await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo });
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");
    const prev = (await bakery.latest(repo.fullName, repo.defaultBranch))!;

    const prevScrubBuildKeys = new Set(
      (await boatState()).calls
        .filter((c) => c.method === "POST" && c.path === "/sandboxes" && c.headers["idempotency-key"]?.startsWith(`snap-build-${expectedBase}`))
        .map((c) => c.headers["idempotency-key"]!)
    );
    const savesBefore = (await boatState()).calls.filter(
      (c) => c.method === "POST" && c.path === "/saved-snapshots" && String(c.body?.name ?? "").startsWith(expectedBase)
    ).length;

    await boatControl("__fail", { op: "commands", match: "SCRUB_VERIFIED=ok", status: 400, code: "SCRUB_FAILED", times: 1 });
    expect((await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo })).status).toBe(200);
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.lastError, { timeout: 15_000, interval: 50 })
      .toContain("SCRUB_FAILED");

    const st = (await boatState()) as unknown as {
      calls: { method: string; path: string; sandboxId?: string; headers: Record<string, string>; body?: Record<string, unknown> }[];
      sandboxes: { id: string; deleted: boolean }[];
    };
    const savesAfter = st.calls.filter(
      (c) => c.method === "POST" && c.path === "/saved-snapshots" && String(c.body?.name ?? "").startsWith(expectedBase)
    ).length;
    expect(savesAfter).toBe(savesBefore);

    const newBuildCall = st.calls.find(
      (c) =>
        c.method === "POST" &&
        c.path === "/sandboxes" &&
        c.headers["idempotency-key"]?.startsWith(`snap-build-${expectedName2}`) &&
        !prevScrubBuildKeys.has(c.headers["idempotency-key"]!)
    )!;
    expect(newBuildCall).toBeDefined();
    // Wait for delete-build-sandbox step to delete the build VM associated with the failed scrub run
    await expect
      .poll(
        async () => {
          const cur = await boatState();
          const cmd = cur.calls.findLast(
            (c) => c.path.endsWith("/commands") && decodeWrappedScript(String(c.body?.command ?? "")).includes("acme/strict-scrub") && c.sandboxId
          );
          return cmd?.sandboxId ? cur.sandboxes.find((sb) => sb.id === cmd.sandboxId)?.deleted : false;
        },
        { timeout: 10_000 }
      )
      .toBe(true);

    const after = (await bakery.latest(repo.fullName, repo.defaultBranch))!;
    expect(after.status).toBe("ready");
    expect(after.snapshotName).toBe(expectedName);
    expect(after.bakedSha).toBe(prev.bakedSha);
  });

  it("keeps previous ready snapshot, records lastError/buildLogTail, and deletes build VM when .agents/setup fails", async () => {
    const orgId = `org-s3-setup-${rand()}`;
    const u: TestUser = { userId: `u-s3-setup-${rand()}`, orgId };
    const repo = { fullName: "acme/strict-setup", cloneUrl: "https://github.com/acme/strict-setup.git", defaultBranch: "main" };
    const bakery = projectBakeryStub(typedEnv(), orgId, u.userId)!;

    await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo });
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");
    const good = (await bakery.latest(repo.fullName, repo.defaultBranch))!;

    await boatControl("__fail", { op: "commands", match: "acme/strict-setup", status: 400, code: "setup_crash", times: 1 });
    expect((await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo })).status).toBe(200);
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.lastError, { timeout: 15_000, interval: 50 })
      .toBeTruthy();

    const after = (await bakery.latest(repo.fullName, repo.defaultBranch))!;
    expect(after.status).toBe("ready");
    expect(after.bakedSha).toBe(good.bakedSha);
    expect(after.lastError).toBeTruthy();
    expect(after.buildLogTail).toBeTruthy();

    await expect
      .poll(
        async () => {
          const cur = await boatState();
          const cmd = cur.calls.findLast(
            (c) => c.path.endsWith("/commands") && decodeWrappedScript(String(c.body?.command ?? "")).includes("acme/strict-setup") && c.sandboxId
          );
          return cmd?.sandboxId ? cur.sandboxes.find((sb) => sb.id === cmd.sandboxId)?.deleted : false;
        },
        { timeout: 10_000 }
      )
      .toBe(true);
  });

  it("runCloudCron GCs snapshots unused for >14 days via DELETE /saved-snapshots and preserves recent ones even without CloudAccount", async () => {
    const orgId = `org-s3-gc-${rand()}`;
    const u: TestUser = { userId: `u-s3-gc-${rand()}`, orgId };
    const staleRepo = { fullName: "acme/gc-stale", cloneUrl: "https://github.com/acme/gc-stale.git", defaultBranch: "main" };
    const freshRepo = { fullName: "acme/gc-fresh", cloneUrl: "https://github.com/acme/gc-fresh.git", defaultBranch: "main" };
    const staleName = `${await projectSnapshotName(orgId, u.userId, staleRepo.fullName, staleRepo.defaultBranch)}-g1`;
    const freshName = `${await projectSnapshotName(orgId, u.userId, freshRepo.fullName, freshRepo.defaultBranch)}-g1`;
    const bakery = projectBakeryStub(typedEnv(), orgId, u.userId)!;

    await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo: staleRepo });
    await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo: freshRepo });
    await expect
      .poll(async () => (await bakery.latest(staleRepo.fullName, staleRepo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");
    await expect
      .poll(async () => (await bakery.latest(freshRepo.fullName, freshRepo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");

    const now = Date.now();
    // Make stale snapshot 15 days old and fresh snapshot 2 days old relative to cronUtcMidnight
    const cronUtcMidnight = Date.UTC(2030, 0, 20, 0, 0, 0);
    await bakery.markUsed(staleRepo.fullName, staleRepo.defaultBranch, cronUtcMidnight - 15 * 24 * 60 * 60_000);
    await bakery.markUsed(freshRepo.fullName, freshRepo.defaultBranch, cronUtcMidnight - 2 * 24 * 60 * 60_000);
    expect(cronUtcMidnight).toBeGreaterThan(now);

    await runCloudCron(typedEnv(), cronUtcMidnight);

    expect(await bakery.latest(staleRepo.fullName, staleRepo.defaultBranch)).toBeUndefined();
    expect((await bakery.latest(freshRepo.fullName, freshRepo.defaultBranch))?.status).toBe("ready");

    const delCalls = (await boatState()).calls.filter(
      (c) => c.method === "DELETE" && c.path.startsWith("/saved-snapshots/")
    );
    expect(delCalls.some((c) => c.path === `/saved-snapshots/${staleName}`)).toBe(true);
    expect(delCalls.some((c) => c.path === `/saved-snapshots/${freshName}`)).toBe(false);
  });
});

describe("Strict Eval 4: MoveChatHost CAS, immediate revocation, dormant VMs & R2 handoff security", () => {
  it("resolves concurrent move-host CAS race with exactly one 200 (epoch 1) and one 409 host_epoch_conflict", async () => {
    const u = newUser("s4-cas");
    const user = userBearer(u);
    const main = await readySession(u);
    const macA = `mac-a-${rand()}`;
    const macB = `mac-b-${rand()}`;
    await pushRegistry(u.orgId, user, [
      upsert("devices", macA, { name: "Mac A" }, macA),
      upsert("devices", macB, { name: "Mac B" }, macB),
      upsert("chats", main.chatId, { deviceId: main.deviceId, spaceId: main.spaceId, title: "race" }, macA)
    ], macA);

    const [r1, r2] = await Promise.all([
      call("POST", `/registry/${u.orgId}/move-host`, user, {
        chatId: main.chatId,
        fromDeviceId: main.deviceId,
        toDeviceId: macA,
        expectedEpoch: 0
      }),
      call("POST", `/registry/${u.orgId}/move-host`, user, {
        chatId: main.chatId,
        fromDeviceId: main.deviceId,
        toDeviceId: macB,
        expectedEpoch: 0
      })
    ]);

    const statuses = [r1.status, r2.status].sort((a, b) => a - b);
    expect(statuses).toEqual([200, 409]);

    const winner = r1.status === 200 ? r1 : r2;
    const loser = r1.status === 409 ? r1 : r2;
    expect(await winner.json()).toMatchObject({ ok: true, hostEpoch: 1 });
    expect(await loser.json()).toMatchObject({ error: "host_epoch_conflict", currentEpoch: 1 });
  });

  it("blocks runner escalation and immediately revokes chat2 rows/push and handoff GET/PUT inside 5-min cache TTL", async () => {
    const u = newUser("s4-rev");
    const user = userBearer(u);
    const main = await readySession(u);
    const mac = `mac-${rand()}`;
    await pushRegistry(u.orgId, user, [
      upsert("devices", mac, { name: "Mac" }, mac),
      upsert("chats", main.chatId, { deviceId: main.deviceId, spaceId: main.spaceId, title: "hosted" }, mac)
    ], mac);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;

    // Runner privilege escalation attempts
    expect(
      (
        await call("POST", `/registry/${u.orgId}/move-host`, runner, {
          chatId: main.chatId,
          fromDeviceId: main.deviceId,
          toDeviceId: mac,
          expectedEpoch: 0
        })
      ).status
    ).toBe(403);

    const tamper = await pushRegistry(
      u.orgId,
      runner,
      [upsert("chats", main.chatId, { hostEpoch: 99, dormantCloudDeviceId: "cloud-spoof" }, main.deviceId)],
      main.deviceId
    );
    expect(tamper.applied).toBe(0);
    expect(tamper.rejected?.length).toBe(1);

    // Warm 5-minute isolate cache in runner-access.ts + upload handoff bundle epoch 1
    expect((await call("GET", `/chat2/${main.chatId}/stats`, runner)).status).toBe(200);
    expect((await call("GET", `/chat2/${main.chatId}/rows`, runner)).status).toBe(200);
    const bundle1 = new TextEncoder().encode("bundle-epoch-1");
    expect(
      (
        await rawCall("PUT", `/handoff/${u.orgId}/${main.chatId}/1`, runner, bundle1, {
          [HANDOFF_SHA256_HEADER]: await sha256Hex(bundle1)
        })
      ).status
    ).toBe(200);

    // User moves chat Cloud -> Mac
    const moved = await call("POST", `/registry/${u.orgId}/move-host`, user, {
      chatId: main.chatId,
      fromDeviceId: main.deviceId,
      toDeviceId: mac,
      expectedEpoch: 0,
      dormantCloudDeviceId: main.deviceId
    });
    expect(moved.status).toBe(200);

    // Old Cloud runner is IMMEDIATELY revoked across chat2 AND handoff (inside 5-min TTL!)
    expect((await call("GET", `/chat2/${main.chatId}/rows`, runner)).status).toBe(403);
    expect((await call("POST", `/chat2/${main.chatId}/rows?device=${main.deviceId}&batchId=b-rev`, runner, {})).status).toBe(403);
    expect((await call("GET", `/chat2/${main.chatId}/stats`, runner)).status).toBe(403);
    expect((await rawCall("GET", `/handoff/${u.orgId}/${main.chatId}/2`, runner)).status).toBe(403);
    expect((await rawCall("PUT", `/handoff/${u.orgId}/${main.chatId}/2`, runner, bundle1)).status).toBe(403);
    expect((await rawCall("GET", `/handoff/${u.orgId}/${main.chatId}/1`, runner)).status).toBe(403);

    await rawCall("DELETE", `/handoff/${u.orgId}/${main.chatId}/1`, user);
  });

  it("preserves dormant VM on detach, ignores autoWake, survives sweepOrphans on Mac, reuses exact VM on attach, and deletes after chat deletion", async () => {
    const u = newUser("s4-dorm");
    const user = userBearer(u);
    const main = await readySession(u);
    const mac = "mac-1";
    await pushRegistry(u.orgId, user, [
      upsert("chats", main.chatId, { deviceId: mac, spaceId: main.spaceId, hostEpoch: 1 }, mac)
    ], mac);

    const detached = await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/detach`, user, { force: true });
    expect(detached.status).toBe(200);
    expect(await detached.json()).toMatchObject({ session: { detached: true } });
    await waitForSession(u, main.chatId, "sleeping");
    expect((await boatState()).calls.some((c) => c.sandboxId === main.sandboxId && c.method === "DELETE")).toBe(false);

    // autoWake ignores detached VM while chat lives on Mac
    expect((await call("POST", `/device/${main.deviceId}/nudge`, user, { chatId: main.chatId })).status).toBe(200);
    await new Promise((r) => setTimeout(r, 200));
    expect((await session(u, main.chatId))?.state).toBe("sleeping");

    // sweepOrphans does NOT delete dormant VM while chat row exists on Mac
    await sweepOrphansAt(u, 20 * 60_000);
    expect((await session(u, main.chatId))?.sandbox?.id).toBe(main.sandboxId);

    // attach wakes that EXACT dormant Boat VM with ZERO new POST /sandboxes calls for this chat
    const createsBefore = (await boatState()).calls.filter(
      (c) =>
        c.method === "POST" &&
        c.path === "/sandboxes" &&
        (c.body as { env?: Record<string, string> } | undefined)?.env?.PACIFIC_CLOUD_CHAT === main.chatId
    ).length;
    const attached = await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/attach`, user, { handoffEpoch: 2 });
    expect(attached.status).toBe(200);
    expect(await attached.json()).toMatchObject({
      reused: true,
      session: { sandbox: { id: main.sandboxId }, handoffEpoch: 2 }
    });
    const createsAfter = (await boatState()).calls.filter(
      (c) =>
        c.method === "POST" &&
        c.path === "/sandboxes" &&
        (c.body as { env?: Record<string, string> } | undefined)?.env?.PACIFIC_CLOUD_CHAT === main.chatId
    ).length;
    expect(createsAfter).toBe(createsBefore);

    await runnerToken(u, main.deviceId, main.key);
    await waitForSession(u, main.chatId, "ready");

    // Delete chat row -> sweepOrphans deletes dormant VM cleanly
    await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/detach`, user, { force: true });
    await waitForSession(u, main.chatId, "sleeping");
    await pushRegistry(u.orgId, user, [{ kind: "chats", id: main.chatId, op: "delete", hlc: encodeHlc(Date.now(), clock++, mac) }], mac);
    await sweepOrphansAt(u, 20 * 60_000);
    await expect
      .poll(async () => (await sessions(u)).some((s) => s.chatId === main.chatId), { timeout: 15_000, interval: 50 })
      .toBe(false);
    expect((await boatState()).calls.some((c) => c.sandboxId === main.sandboxId && c.method === "DELETE")).toBe(true);
  });

  it("enforces R2 handoff SHA-256 mismatch, cross-org 403, runner DELETE 403, unadmitted runner 403, and 24h expiry cleanup", async () => {
    const u = newUser("s4-hf");
    const user = userBearer(u);
    const otherOrg = `Bearer ${u.userId}@org2`;
    const main = await readySession(u);
    const otherChat = `chat-iso-${rand()}`;
    await pushRegistry(u.orgId, user, [
      upsert("chats", main.chatId, { deviceId: main.deviceId, spaceId: main.spaceId, title: "mine" }, "mac-1"),
      upsert("chats", otherChat, { deviceId: "mac-1", spaceId: main.spaceId, title: "other" }, "mac-1")
    ]);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/reach`, user, { reach: "isolated" })).status).toBe(200);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    const payload = new TextEncoder().encode("strict-handoff-bytes");
    const sha = await sha256Hex(payload);

    // SHA-256 mismatch -> 400
    expect(
      (await rawCall("PUT", `/handoff/${u.orgId}/${main.chatId}/1`, user, payload, { [HANDOFF_SHA256_HEADER]: "f".repeat(64) })).status
    ).toBe(400);

    // Valid PUT
    expect(
      (await rawCall("PUT", `/handoff/${u.orgId}/${main.chatId}/1`, user, payload, { [HANDOFF_SHA256_HEADER]: sha })).status
    ).toBe(200);

    // Cross-org PUT/GET -> 403
    expect((await rawCall("PUT", `/handoff/${u.orgId}/${main.chatId}/1`, otherOrg, payload)).status).toBe(403);
    expect((await rawCall("GET", `/handoff/${u.orgId}/${main.chatId}/1`, otherOrg)).status).toBe(403);

    // Runner DELETE -> 403
    expect((await rawCall("DELETE", `/handoff/${u.orgId}/${main.chatId}/1`, runner)).status).toBe(403);

    // Unadmitted runner (different chat, isolated reach) GET/PUT -> 403
    expect((await rawCall("GET", `/handoff/${u.orgId}/${otherChat}/1`, runner)).status).toBe(403);
    expect((await rawCall("PUT", `/handoff/${u.orgId}/${otherChat}/1`, runner, payload)).status).toBe(403);

    // Valid GET returns integrity & expiry headers
    const okGet = await rawCall("GET", `/handoff/${u.orgId}/${main.chatId}/1`, runner);
    expect(okGet.status).toBe(200);
    expect(okGet.headers.get(HANDOFF_SHA256_HEADER)).toBe(sha);
    expect(Number(okGet.headers.get(HANDOFF_EXPIRES_HEADER))).toBeGreaterThan(Date.now());

    // Expired bundle (>24h) returns 404 and deletes object
    const now = Date.now();
    const expiredKey = handoffKey(u.orgId, u.userId, main.chatId, 9);
    await env.BLOBS.put(expiredKey, payload, {
      customMetadata: {
        sha256: sha,
        uploadedAt: String(now - HANDOFF_TTL_MS - 5000),
        expiresAt: String(now - 5000),
        sizeBytes: String(payload.byteLength),
        uploadedBy: u.userId
      }
    });
    expect((await rawCall("GET", `/handoff/${u.orgId}/${main.chatId}/9`, user)).status).toBe(404);
    expect(await env.BLOBS.head(expiredKey)).toBeNull();

    // cleanupExpiredHandoffs sweeps expired objects
    const sweepKey = handoffKey(u.orgId, u.userId, main.chatId, 10);
    await env.BLOBS.put(sweepKey, payload, {
      customMetadata: {
        sha256: sha,
        uploadedAt: String(now - HANDOFF_TTL_MS - 5000),
        expiresAt: String(now - 5000),
        sizeBytes: String(payload.byteLength),
        uploadedBy: u.userId
      }
    });
    expect(await cleanupExpiredHandoffs(env, now)).toBeGreaterThanOrEqual(1);
    expect(await env.BLOBS.head(sweepKey)).toBeNull();
    expect(await env.BLOBS.head(handoffKey(u.orgId, u.userId, main.chatId, 1))).not.toBeNull();

    await rawCall("DELETE", `/handoff/${u.orgId}/${main.chatId}/1`, user);
  });
});

describe("Strict Eval 5: Keep awake 4h, Boat host ports & shared-vs-fresh placement", () => {
  it("clamps keep-awake to 4h, extends Boat TTL, prevents idle sleep, rejects 402 at 0 credits, and allows CLOUD_UNLIMITED", async () => {
    const u = newUser("s5-ka");
    const s = await readySession(u);

    const kaRes = await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/keep-awake`, userBearer(u), { hours: 10 });
    expect(kaRes.status).toBe(200);
    const kaView = (await kaRes.json()) as SessionView & { keepAwakeUntil?: number };
    expect(kaView.keepAwakeUntil).toBeGreaterThan(Date.now() + 3.9 * 3_600_000);
    expect(kaView.keepAwakeUntil).toBeLessThanOrEqual(Date.now() + 4 * 3_600_000 + 10_000);

    // Boat TTL extended to 4h (14400s)
    await expect
      .poll(async () =>
        (await boatState()).calls.some(
          (c) => c.sandboxId === s.sandboxId && c.method === "PATCH" && Number(c.body?.ttlSeconds) === 14400
        )
      )
      .toBe(true);

    // Idle alarm while now < keepAwakeUntil must NOT sleep the session
    await runInDurableObject(accountStub(u), async (inst, state) => {
      const oldActive = Date.now() - 3 * 3_600_000;
      const pastCheck = Date.now() - 1000;
      const rec = (await state.storage.get<Record<string, unknown>>(`session:${s.chatId}`))!;
      rec.lastActiveAt = oldActive;
      rec.idleCheckAt = pastCheck;
      await state.storage.put(`session:${s.chatId}`, rec);
      const cached = (inst as unknown as { sessions: Map<string, { lastActiveAt?: number; idleCheckAt?: number }> }).sessions.get(s.chatId);
      if (cached) {
        cached.lastActiveAt = oldActive;
        cached.idleCheckAt = pastCheck;
      }
    });
    await runDurableObjectAlarm(accountStub(u));
    expect((await session(u, s.chatId))?.state).toBe("ready");

    // Drain credits to 0 -> keep-awake rejected with 402
    await runInDurableObject(accountStub(u), (inst) => inst.grantCredits(-10_000, "drain-test"));
    const noCredits = await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/keep-awake`, userBearer(u), { hours: 2 });
    expect(noCredits.status).toBe(402);

    // CLOUD_UNLIMITED user ("no-limits-user" in vitest.workerd.config.ts) succeeds even with 0 credits
    const unlimitedUser: TestUser = { userId: "no-limits-user", orgId: "org1" };
    const us = await readySession(unlimitedUser);
    await runInDurableObject(accountStub(unlimitedUser), (inst) => inst.grantCredits(-10_000, "drain-test"));
    const okUnlimited = await call(
      "POST",
      `/cloud/${unlimitedUser.orgId}/sessions/${us.chatId}/keep-awake`,
      userBearer(unlimitedUser),
      { hours: 10 }
    );
    expect(okUnlimited.status).toBe(200);
    const uView = (await okUnlimited.json()) as SessionView & { keepAwakeUntil?: number };
    expect(uView.keepAwakeUntil).toBeGreaterThan(Date.now() + 3.9 * 3_600_000);
    expect(uView.keepAwakeUntil).toBeLessThanOrEqual(Date.now() + 4 * 3_600_000 + 10_000);
  });

  it("enforces host-port ownership and port range validation (0, 70000 -> 400)", async () => {
    const u = newUser("s5-hp");
    const project = await enableCloud(u);
    const a = await readySession(u, `chat-s5a-${rand()}`, project);
    const b = await readySession(u, `chat-s5b-${rand()}`, project);
    const tokenA = `Bearer ${await runnerToken(u, a.deviceId, a.key)}`;
    const tokenB = `Bearer ${await runnerToken(u, b.deviceId, b.key)}`;

    expect((await call("POST", `/cloud/${u.orgId}/sessions/${a.chatId}/host-port`, userBearer(u), { port: 3000, title: "Web" })).status).toBe(200);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${a.chatId}/host-port`, tokenA, { port: 5173 })).status).toBe(200);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${a.chatId}/host-port`, tokenB, { port: 5173 })).status).toBe(403);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${a.chatId}/host-port`, userBearer(u), { port: 0 })).status).toBe(400);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${a.chatId}/host-port`, userBearer(u), { port: 70000 })).status).toBe(400);
  });

  it("handles placement: shared (reuses VM, safe delete without vault revoke) and placement: fresh (forks independent VM)", async () => {
    const u = newUser("s5-pl");
    const user = userBearer(u);
    const main = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;

    const sharedId = `shared-s5-${rand()}`;
    const sharedRes = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: sharedId,
      parentChatId: main.chatId,
      placement: "shared",
      config: { harness: "claude-code" }
    });
    expect(sharedRes.status).toBe(200);
    expect(await sharedRes.json()).toMatchObject({
      deviceId: main.deviceId,
      sharedSandbox: true,
      sandbox: { id: main.sandboxId }
    });

    const sharedCreates = (await boatState()).calls.filter(
      (c) =>
        (c.method === "POST" &&
          c.path === "/sandboxes" &&
          (c.body as { env?: Record<string, string> } | undefined)?.env?.PACIFIC_CLOUD_CHAT === sharedId) ||
        (c.method === "POST" && c.path === `/sandboxes/${main.sandboxId}/fork`)
    );
    expect(sharedCreates).toHaveLength(0);
    expect((await status(u)).awakeSessions).toBe(1);

    // Deleting shared child MUST NOT delete parent VM AND MUST NOT revoke parent Vault device
    const revokesBefore = (await vaultCalls()).filter(
      (c) => c.method === "revokeDevice" && c.args[1] === main.deviceId
    ).length;
    expect((await call("DELETE", `/cloud/${u.orgId}/sessions/${sharedId}`, runner)).status).toBe(200);
    expect((await session(u, main.chatId))?.state).toBe("ready");
    expect((await boatState()).calls.some((c) => c.sandboxId === main.sandboxId && c.method === "DELETE")).toBe(false);
    const revokesAfter = (await vaultCalls()).filter(
      (c) => c.method === "revokeDevice" && c.args[1] === main.deviceId
    ).length;
    expect(revokesAfter).toBe(revokesBefore);

    // placement: "fresh" forks/spawns an independent Boat VM
    const freshId = `fresh-s5-${rand()}`;
    const freshRes = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: freshId,
      parentChatId: main.chatId,
      placement: "fresh",
      config: { harness: "codex" }
    });
    expect(freshRes.status).toBe(200);
    const fresh = (await freshRes.json()) as SessionView;
    expect(fresh.deviceId).not.toBe(main.deviceId);
    await expect
      .poll(async () =>
        (await boatState()).calls.some((c) => c.method === "POST" && c.path === `/sandboxes/${main.sandboxId}/fork`),
        { timeout: 10_000, interval: 50 }
      )
      .toBe(true);

    // Confirm parent chat row is untouched
    const rows = await registryRows(u.orgId, user);
    expect(rows.find((r) => r.kind === "chats" && r.id === freshId)?.fields.deviceId).toBe(fresh.deviceId);
  });
});
