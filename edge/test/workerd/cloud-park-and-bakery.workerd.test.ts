import { env, runDurableObjectAlarm, runInDurableObject, SELF } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import type { Env } from "../../src/env";
import { PARK_ENGINE_COMMAND, STOP_ENGINE_COMMAND, WAKE_OR_START_COMMAND } from "../../src/cloud/install-script";
import { cloudAccountName } from "../../src/cloud/policy";
import { projectBakeryStub, projectSnapshotName, type ProjectSnapshotRecord } from "../../src/cloud/project-bakery";
import {
  boatControl,
  boatState,
  call,
  createSession,
  enableCloud,
  newUser,
  readySession,
  runnerToken,
  session,
  userBearer,
  waitForSession,
  type SessionView
} from "./cloud-helpers";

const typedEnv = () => env as unknown as Env;

const accountStub = (u: { orgId: string; userId: string }) =>
  typedEnv().CLOUD_ACCOUNTS!.get(typedEnv().CLOUD_ACCOUNTS!.idFromName(cloudAccountName(u.orgId, u.userId)));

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

const postBoatWebhook = async (
  payload: Record<string, unknown>,
  options: { deliveryId?: string; timestamp?: string; signature?: string } = {}
) => {
  const deliveryId = options.deliveryId ?? `evt_${crypto.randomUUID().slice(0, 12)}`;
  const timestamp = options.timestamp ?? String(Math.floor(Date.now() / 1000));
  const rawBody = JSON.stringify({ id: deliveryId, createdAt: new Date().toISOString(), ...payload });
  const signature = options.signature ?? (await signBoatWebhook("boat_whsec_test", deliveryId, timestamp, rawBody));
  return SELF.fetch("https://edge.test/webhooks/boat", {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-ascii-event": String(payload.type ?? ""),
      "x-ascii-delivery": deliveryId,
      "x-ascii-timestamp": timestamp,
      "x-ascii-signature": signature
    },
    body: rawBody
  });
};

describe("Boat signed webhooks", () => {
  it("rejects invalid or stale signatures and dedupes repeat deliveries", async () => {
    const u = newUser("wh");
    const s = await readySession(u);

    const badSig = await postBoatWebhook(
      { type: "sandbox.degraded", data: { sandbox: { id: s.sandboxId }, healthCode: "host_disk_full" } },
      { signature: `v1=${"0".repeat(64)}` }
    );
    expect(badSig.status).toBe(401);

    const stale = await postBoatWebhook(
      { type: "sandbox.degraded", data: { sandbox: { id: s.sandboxId }, healthCode: "host_disk_full" } },
      { timestamp: String(Math.floor(Date.now() / 1000) - 600) }
    );
    expect(stale.status).toBe(401);

    const deliveryId = `evt_dedupe_${crypto.randomUUID().slice(0, 8)}`;
    const first = await postBoatWebhook(
      { type: "sandbox.degraded", data: { sandbox: { id: s.sandboxId }, healthCode: "host_disk_full", reason: "disk full" } },
      { deliveryId }
    );
    expect(first.status).toBe(200);
    expect(await first.json()).toEqual({ received: true, handled: true });

    const view1 = (await session(u, s.chatId)) as SessionView & { healthCode?: string };
    expect(view1.healthCode).toBe("host_disk_full");

    const second = await postBoatWebhook(
      { type: "sandbox.degraded", data: { sandbox: { id: s.sandboxId }, healthCode: "agent_silent" } },
      { deliveryId }
    );
    expect(second.status).toBe(200);
    expect(await second.json()).toEqual({ received: true, duplicate: true });
    // Duplicate delivery did not overwrite healthCode
    expect(((await session(u, s.chatId)) as SessionView & { healthCode?: string }).healthCode).toBe("host_disk_full");

    const recovered = await postBoatWebhook({
      type: "sandbox.recovered",
      data: { sandbox: { id: s.sandboxId }, state: "ready" }
    });
    expect(recovered.status).toBe(200);
    expect(((await session(u, s.chatId)) as SessionView & { healthCode?: string }).healthCode).toBeUndefined();
  });

  it("handles sandbox.hydrated and sandbox.archived webhooks", async () => {
    const u = newUser("wh2");
    const s = await readySession(u);

    await postBoatWebhook({ type: "sandbox.hydrated", data: { sandbox: { id: s.sandboxId } } });
    expect(((await session(u, s.chatId)) as SessionView & { diskHydrating?: boolean }).diskHydrating).toBe(false);

    await postBoatWebhook({
      type: "sandbox.archived",
      data: { sandbox: { id: s.sandboxId }, previousState: "ready", state: "archived" }
    });
    const sleeping = (await session(u, s.chatId)) as SessionView & { warmUntil?: number };
    expect(sleeping.state).toBe("sleeping");
    expect(sleeping.warmUntil).toBeGreaterThan(Date.now());
  });
});

describe("park-on-sleep and warm wake", () => {
  it("parks without systemctl stop, records warmUntil, and marks warm wake", async () => {
    const u = newUser("warm");
    const s = await readySession(u);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/sleep`, userBearer(u), {})).status).toBe(200);
    await waitForSession(u, s.chatId, "sleeping");

    const sleeping = (await session(u, s.chatId)) as SessionView & { warmUntil?: number };
    expect(sleeping.warmUntil).toBeGreaterThan(Date.now());

    const calls = (await boatState()).calls.filter((c) => c.sandboxId === s.sandboxId && c.method === "POST");
    expect(calls.some((c) => c.body?.command === PARK_ENGINE_COMMAND)).toBe(true);
    expect(calls.some((c) => c.body?.command === STOP_ENGINE_COMMAND)).toBe(false);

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

    const wakes = await runInDurableObject(accountStub(u), (inst) => inst.wakeTimings());
    const lastTiming = JSON.parse(wakes.at(-1)!.detail!) as { wakeKind?: string };
    expect(lastTiming.wakeKind).toBe("warm");
  });
});

describe("keep-awake and host-port", () => {
  it("clamps keep-awake to 4h, prevents idle sleep, and clears when set to 0", async () => {
    const u = newUser("keep");
    const s = await readySession(u);

    const keepRes = await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/keep-awake`, userBearer(u), { hours: 10 });
    expect(keepRes.status).toBe(200);
    const keepView = (await keepRes.json()) as SessionView & { keepAwakeUntil?: number };
    const maxExpected = Date.now() + 4 * 3_600_000 + 60_000;
    expect(keepView.keepAwakeUntil).toBeGreaterThan(Date.now() + 3.5 * 3_600_000);
    expect(keepView.keepAwakeUntil).toBeLessThanOrEqual(maxExpected);

    // Push lastActiveAt into the past and trigger alarm: keepAwakeUntil must keep it awake.
    await runInDurableObject(accountStub(u), async (_inst, state) => {
      const rec = (await state.storage.get<Record<string, unknown>>(`session:${s.chatId}`))!;
      rec.lastActiveAt = Date.now() - 2 * 3_600_000;
      rec.idleCheckAt = Date.now() - 1000;
      await state.storage.put(`session:${s.chatId}`, rec);
    });
    await runDurableObjectAlarm(accountStub(u));
    expect((await session(u, s.chatId))?.state).toBe("ready");

    const clearRes = await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/keep-awake`, userBearer(u), { hours: 0 });
    expect(clearRes.status).toBe(200);
    expect(((await clearRes.json()) as SessionView & { keepAwakeUntil?: number }).keepAwakeUntil).toBeUndefined();
  });

  it("allows host-port for the user or that session's own runner, rejecting other runners", async () => {
    const u = newUser("hp");
    const project = await enableCloud(u);
    const a = await readySession(u, `chat-hp-a-${crypto.randomUUID().slice(0, 6)}`, project);
    const b = await readySession(u, `chat-hp-b-${crypto.randomUUID().slice(0, 6)}`, project);
    const tokenA = await runnerToken(u, a.deviceId, a.key);
    const tokenB = await runnerToken(u, b.deviceId, b.key);

    const userRes = await call("POST", `/cloud/${u.orgId}/sessions/${a.chatId}/host-port`, userBearer(u), {
      port: 3000,
      title: "App"
    });
    expect(userRes.status).toBe(200);
    expect(await userRes.json()).toMatchObject({
      port: 3000,
      title: "App",
      url: expect.stringContaining(".on.boat.dev?_token=")
    });

    const ownRunnerRes = await call("POST", `/cloud/${u.orgId}/sessions/${a.chatId}/host-port`, `Bearer ${tokenA}`, {
      port: 5173
    });
    expect(ownRunnerRes.status).toBe(200);

    const otherRunnerRes = await call("POST", `/cloud/${u.orgId}/sessions/${a.chatId}/host-port`, `Bearer ${tokenB}`, {
      port: 5173
    });
    expect(otherRunnerRes.status).toBe(403);
  });
});

describe("ProjectBakery and SnapshotBuildWorkflow", () => {
  it("builds a scrubbed snapshot with noEnv:true, rate-limits auto-builds, and boots new sessions from it", async () => {
    const orgId = `org-bake-${crypto.randomUUID().slice(0, 6)}`;
    const u = { userId: `u-bake-${crypto.randomUUID().slice(0, 6)}`, orgId };
    const repo = { fullName: "acme/bakery-app", cloneUrl: "https://github.com/acme/bakery-app.git", defaultBranch: "main" };
    const expectedBase = await projectSnapshotName(orgId, u.userId, repo.fullName, repo.defaultBranch);
    const expectedName = `${expectedBase}-g1`;

    const rebuild = await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), {
      repo
    });
    expect(rebuild.status).toBe(200);
    const started = (await rebuild.json()) as { snapshot: ProjectSnapshotRecord; started: boolean };
    expect(started.started).toBe(true);
    expect(started.snapshot.snapshotName).toBe(expectedName);

    const bakery = projectBakeryStub(typedEnv(), orgId, u.userId)!;
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");

    const baked = (await bakery.latest(repo.fullName, repo.defaultBranch))!;
    expect(baked.bakedSha).toBe("abc1234deadbeef");
    expect(baked.setupHash).toBe("feedface0123");

    const st = (await boatState()) as unknown as {
      calls: { method: string; path: string; body?: Record<string, unknown> }[];
      savedSnapshots: { name: string; sandboxId: string; noEnv?: boolean; env: Record<string, string> }[];
      sandboxes: { id: string; deleted: boolean; from?: string; env: Record<string, string>; noEnv?: boolean }[];
    };
    const saved = st.savedSnapshots.find((sn) => sn.name === expectedName)!;
    expect(saved).toBeDefined();
    expect(saved.noEnv).toBe(true);
    expect(saved.env).toEqual({});
    // Ephemeral build sandbox was deleted in finally.
    expect(st.sandboxes.find((sb) => sb.id === saved.sandboxId)?.deleted).toBe(true);
    // Clone token was never passed via --env.
    const createCall = st.calls.find((c) => c.method === "POST" && c.path === "/sandboxes" && c.body?.noEnv === true && c.body?.env === undefined);
    expect(createCall).toBeDefined();

    // Auto-build notify is rate-limited to 1/hour.
    const notify = await call("POST", `/cloud/${orgId}/snapshots/notify`, userBearer(u), { repo });
    expect(notify.status).toBe(200);
    expect(((await notify.json()) as { started: boolean }).started).toBe(false);

    // Provisioning a new session boots from the baked snapshot with PACIFIC_CLOUD_SNAPSHOT_SHA.
    const { spaceId } = await enableCloud(u);
    const created = await createSession(u, "chat-from-snap", spaceId, "main", repo);
    expect(created.status).toBe(200);
    await expect
      .poll(async () => {
        const after = (await boatState()) as unknown as {
          sandboxes: { id: string; from?: string; env: Record<string, string> }[];
        };
        return after.sandboxes.find((sb) => sb.from === expectedName);
      }, { timeout: 10_000, interval: 50 })
      .toBeDefined();

    const afterState = (await boatState()) as unknown as {
      calls: { method: string; path: string; sandboxId?: string; body?: Record<string, unknown> }[];
      sandboxes: { id: string; from?: string; env: Record<string, string> }[];
    };
    const spawned = afterState.sandboxes.find((sb) => sb.from === expectedName)!;
    expect(spawned.env.PACIFIC_CLOUD_CHAT).toBe("chat-from-snap");
    await expect
      .poll(async () => {
        const cur = (await boatState()) as unknown as {
          calls: { sandboxId?: string; path: string; body?: Record<string, unknown> }[];
        };
        return cur.calls.some(
          (c) =>
            c.sandboxId === spawned.id &&
            c.path.endsWith("/commands") &&
            String(c.body?.command ?? "").includes("PACIFIC_CLOUD_SNAPSHOT_SHA='abc1234deadbeef'")
        );
      }, { timeout: 10_000, interval: 50 })
      .toBe(true);

    // 14-day unused snapshot GC removes stale snapshots.
    const deleted = await bakery.gcUnused(Date.now() + 15 * 24 * 60 * 60_000);
    expect(deleted).toEqual([expectedName]);
    expect(await bakery.latest(repo.fullName, repo.defaultBranch)).toBeUndefined();
  });

  it("keeps the previous snapshot active if a rebuild fails setup", async () => {
    const orgId = `org-fail-${crypto.randomUUID().slice(0, 6)}`;
    const u = { userId: `u-fail-${crypto.randomUUID().slice(0, 6)}`, orgId };
    const repo = { fullName: "acme/fail-app", cloneUrl: "https://github.com/acme/fail-app.git", defaultBranch: "main" };
    const bakery = projectBakeryStub(typedEnv(), orgId, u.userId)!;

    // First build succeeds.
    await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo });
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");
    const good = (await bakery.latest(repo.fullName, repo.defaultBranch))!;

    // Inject non-retryable failure specifically on the next .agents/setup command.
    await boatControl("__fail", { op: "commands", match: "acme/fail-app", status: 400, code: "setup_crash", times: 1 });
    const rebuild2 = await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo });
    expect(rebuild2.status, await rebuild2.clone().text()).toBe(200);
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.lastError, { timeout: 15_000, interval: 50 })
      .toBeTruthy();

    const after = (await bakery.latest(repo.fullName, repo.defaultBranch))!;
    expect(after.status).toBe("ready");
    expect(after.bakedSha).toBe(good.bakedSha);
  });

  it("aborts snapshot save without overwriting if secret scrub verification fails", async () => {
    const orgId = `org-scrub-${crypto.randomUUID().slice(0, 6)}`;
    const u = { userId: `u-scrub-${crypto.randomUUID().slice(0, 6)}`, orgId };
    const repo = { fullName: "acme/scrub-app", cloneUrl: "https://github.com/acme/scrub-app.git", defaultBranch: "main" };
    const expectedName = `${await projectSnapshotName(orgId, u.userId, repo.fullName, repo.defaultBranch)}-g1`;
    const bakery = projectBakeryStub(typedEnv(), orgId, u.userId)!;

    await boatControl("__fail", { op: "commands", createKeyPrefix: `snap-build-${expectedName}-`, match: "SCRUB_VERIFIED=ok", status: 400, code: "scrub_failed", times: 1 });
    const res = await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo });
    expect(res.status).toBe(200);
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("failed");

    const st = (await boatState()) as unknown as { savedSnapshots: { name: string }[] };
    expect(st.savedSnapshots.some((sn) => sn.name === expectedName)).toBe(false);
  });
});
