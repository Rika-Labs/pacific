import { env } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { encodeHlc, type Op } from "../../src/registry-core";
import {
  call,
  enableCloud,
  enrollCodeFor,
  enroll,
  legacyChild,
  newUser,
  readySession,
  runnerKey,
  runnerToken,
  session,
  userBearer,
  waitForSession,
  type TestUser
} from "./cloud-helpers";

const readyChild = async (u: TestUser, runner: string, parent: string) => {
  const threadId = `child-${crypto.randomUUID().slice(0, 8)}`;
  const started = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
    chatId: threadId,
    parentChatId: parent,
    config: { harness: "codex" }
  });
  expect(started.status, await started.clone().text()).toBe(200);
  const { deviceId } = (await started.json()) as { deviceId: string };
  const key = await runnerKey();
  expect((await enroll(u, deviceId, await enrollCodeFor(deviceId), key.publicKey)).status).toBe(200);
  const bearer = `Bearer ${await runnerToken(u, deviceId, key)}`;
  await waitForSession(u, threadId, "ready");
  return { chatId: threadId, deviceId, bearer };
};

const rand = () => crypto.randomUUID().slice(0, 8);

describe("a machine and machine sizes", () => {
  it("can wake its delegate, but never chooses the size it wakes on", async () => {
    const u: TestUser = { ...newUser("dg"), orgId: "org1" };
    const main = await readySession(u);
    const bearer = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    const child = await readyChild(u, bearer, main.chatId);
    const sized = await call("POST", `/cloud/${u.orgId}/sessions/${child.chatId}/wake`, bearer, { machine: "xlarge" });
    expect(sized.status).toBe(403);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${child.chatId}/wake`, bearer, {})).status).toBe(200);
  });
});
let clock = 0;
const upsert = (kind: string, id: string, set: Op["set"], device: string): Op => ({
  kind,
  id,
  op: "upsert",
  set,
  hlc: encodeHlc(Date.now(), clock++, device)
});

type WireRow = { kind: string; id: string; deleted: boolean; fields: Record<string, unknown> };
const rows = async (bearer: string) =>
  ((await (await call("GET", "/registry/org1/rows", bearer)).json()) as { rows: WireRow[] }).rows;
const find = (list: WireRow[], kind: string, id: string) => list.find((r) => r.kind === kind && r.id === id && !r.deleted);

const world = async () => {
  const u: TestUser = { ...newUser("dg"), orgId: "org1" };
  const user = userBearer(u);
  const main = await readySession(u);
  const other = await readySession(u, undefined, { accountDeviceId: main.accountDeviceId, spaceId: main.spaceId });
  const push = await call("POST", "/registry/org1/push?device=laptop", user, {
    batch: `b-${rand()}`,
    ops: [
      upsert("chats", main.chatId, { deviceId: main.deviceId, spaceId: main.spaceId, title: "main" }, "laptop"),
      upsert("chats", other.chatId, { deviceId: other.deviceId, spaceId: other.spaceId, title: "other main" }, "laptop")
    ]
  });
  expect(push.status, await push.clone().text()).toBe(200);
  const slept = await call("POST", `/cloud/${u.orgId}/sessions/${other.chatId}/sleep`, user, {});
  expect(slept.status, await slept.clone().text()).toBe(200);
  await waitForSession(u, other.chatId, "sleeping");
  const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
  return { u, user, main, other, runner };
};

const startChild = (u: TestUser, runner: string, threadId: string, parentThreadId: string, body: Record<string, unknown> = {}) =>
  call("POST", `/cloud/${u.orgId}/sessions`, runner, { chatId: threadId, parentChatId: parentThreadId, config: { harness: "codex" }, ...body });

describe("Cloud delegates", () => {
  it("hosts a projectless isolated Space and keeps its visible members separate from side threads", async () => {
    const u = newUser("space");
    await enableCloud(u);
    const user = userBearer(u);
    const id = `space-${rand()}`;
    const start = await call("POST", "/cloud/org1/sessions", user, { chatId: id, projectless: true, reach: "isolated" });
    expect(start.status, await start.clone().text()).toBe(200);
    const { deviceId } = await start.json() as { deviceId: string };
    const key = await runnerKey();
    expect((await enroll(u, deviceId, await enrollCodeFor(deviceId), key.publicKey)).status).toBe(200);
    await waitForSession(u, id, "ready");
    const runner = `Bearer ${await runnerToken(u, deviceId, key)}`;
    const push = await call("POST", "/registry/org1/push?device=laptop", user, {
      batch: rand(), ops: [upsert("chats", id, { deviceId, role: "coordinator", hostEpoch: 2 }, "laptop")]
    });
    expect(push.status).toBe(200);
    const member = `member-${rand()}`;
    const res = await call("POST", "/cloud/org1/sessions", runner, { chatId: member, coordinatorId: id, config: { harness: "codex" } });
    expect(res.status, await res.clone().text()).toBe(200);
    const row = find(await rows(runner), "chats", member)!.fields;
    expect(row.coordinatorId).toBe(id);
    expect(row.deviceId).not.toBe(deviceId);
    for (const field of ["parentChatId", "childKind", "spaceId", "role"]) expect(row[field]).toBeUndefined();
    expect((await call("GET", `/chat2/${member}/stats`, runner)).status).toBe(200);
    expect(find(await rows(user), "chats", id)?.fields.hostEpoch).toBe(2);
    const busy = await startChild(u, runner, `busy-${rand()}`, id, { placement: "shared" });
    expect(await busy.json()).toMatchObject({ error: "too_many_awake" });
  });

  it("allows a Space to target a known local device with devices reach and cannot forge a move", async () => {
    const { user, runner, main } = await world();
    await call("POST", "/registry/org1/push?device=laptop", user, {
      batch: rand(), ops: [
        upsert("chats", main.chatId, { role: "coordinator" }, "laptop"),
        upsert("devices", "laptop", { name: "Laptop" }, "laptop")
      ]
    });
    const local = { deviceId: "laptop", parentChatId: null, coordinatorId: main.chatId, hostEpoch: null, dormantCloudDeviceId: null };
    const result = await call("POST", `/registry/org1/push?device=${main.deviceId}`, runner, {
      batch: rand(), ops: [
        upsert("chats", "local", local, main.deviceId),
        upsert("chats", "forged", { ...local, hostEpoch: 5 }, main.deviceId),
        upsert("chats", "shared", { ...local, deviceId: main.deviceId }, main.deviceId)
      ]
    });
    expect(await result.json()).toMatchObject({ applied: 1, rejected: [{ id: "forged" }, { id: "shared" }] });
    expect(find(await rows(user), "chats", "local")?.fields).toMatchObject({ coordinatorId: main.chatId, deviceId: "laptop" });
  });

  it("a delegate never takes an existing or deleted thread's id", async () => {
    const { u, user, main, other, runner } = await world();
    const laptopThread = `laptop-${rand()}`;
    const gone = `gone-${rand()}`;
    const push = await call("POST", "/registry/org1/push?device=laptop", user, {
      batch: `b-${rand()}`,
      ops: [
        upsert("chats", laptopThread, { deviceId: "laptop", spaceId: main.spaceId, title: "on the laptop" }, "laptop"),
        upsert("chats", gone, { deviceId: "laptop", spaceId: main.spaceId, title: "deleted" }, "laptop")
      ]
    });
    expect(push.status, await push.clone().text()).toBe(200);
    const del = await call("POST", "/registry/org1/push?device=laptop", user, {
      batch: `b-${rand()}`,
      ops: [{ kind: "chats", id: gone, op: "delete", hlc: encodeHlc(Date.now(), clock++, "laptop") }]
    });
    expect(del.status, await del.clone().text()).toBe(200);
    for (const taken of [laptopThread, gone, other.chatId]) {
      expect((await startChild(u, runner, taken, main.chatId)).status, taken).toBe(409);
    }
    const after = await rows(user);
    expect(find(after, "chats", laptopThread)?.fields.deviceId).toBe("laptop");
    expect(find(after, "chats", gone)).toBeUndefined();
  });

  it("a main thread's machine starts a child on a machine of its own, with its thread row", async () => {
    const { u, user, main, runner } = await world();
    const child = `child-${rand()}`;
    const started = await startChild(u, runner, child, main.chatId, { labels: ["review"], stackedOn: "branch" });
    expect(started.status, await started.clone().text()).toBe(200);
    const { deviceId } = (await started.json()) as { deviceId: string };
    expect(deviceId).not.toBe(main.deviceId);

    const row = find(await rows(user), "chats", child)!;
    expect(row.fields).toMatchObject({
      deviceId,
      parentChatId: main.chatId,
      childKind: "subagent",
      isolation: "cloud",
      labels: ["review"],
      stackedOn: "branch",
      spaceId: main.spaceId,
      roomGen: 2,
      archived: false,
      config: { harness: "codex" }
    });
    const again = await startChild(u, runner, child, main.chatId);
    expect(((await again.json()) as { deviceId: string }).deviceId).toBe(deviceId);

    expect((await startChild(u, runner, `bad-kind-${rand()}`, main.chatId, { childKind: "bogus" })).status).toBe(400);
    expect((await call("DELETE", `/cloud/${u.orgId}/sessions/${child}`, runner)).status).toBe(200);
    const side = `side-${rand()}`;
    const startedSide = await startChild(u, runner, side, main.chatId, { childKind: "side" });
    expect(startedSide.status, await startedSide.clone().text()).toBe(200);
    expect(find(await rows(user), "chats", side)?.fields.childKind).toBe("side");
  });

  it("carries a stricter harness policy to a nested machine", async () => {
    const { u, main, runner } = await world();
    const child = `child-${rand()}`;
    const made = await startChild(u, runner, child, main.chatId, { maxDepth: 1, forkFromParent: false });
    expect(made.status).toBe(200);
    const { deviceId } = await made.json() as { deviceId: string };
    const key = await runnerKey();
    expect((await enroll(u, deviceId, await enrollCodeFor(deviceId), key.publicKey)).status).toBe(200);
    const grandchild = await startChild(u, `Bearer ${await runnerToken(u, deviceId, key)}`, `g-${rand()}`, child, { maxDepth: 3 });
    expect(grandchild.status).toBe(409);
    expect(await grandchild.json()).toMatchObject({ error: "depth_limit" });
  });

  it("sees and reaches its children and every other thread, but hosts only its own room", async () => {
    const { u, main, other, runner } = await world();
    const child = `child-${rand()}`;
    const { deviceId } = (await (await startChild(u, runner, child, main.chatId)).json()) as { deviceId: string };

    const seen = await rows(runner);
    expect(find(seen, "chats", child)).toBeDefined();
    expect(find(seen, "chats", main.chatId)).toBeDefined();
    expect(find(seen, "chats", other.chatId)).toBeDefined();

    expect((await call("GET", `/chat2/${child}/stats`, runner)).status).toBe(200);
    expect((await call("GET", `/chat2/${other.chatId}/stats`, runner)).status).toBe(200);
    for (const device of [deviceId, other.deviceId]) {
      const link = await call("GET", `/device/${device}/ws?role=client`, runner, undefined, { upgrade: "websocket" });
      expect(link.status, device).toBe(101);
      link.webSocket!.accept();
      link.webSocket!.close();
    }
    expect((await call("GET", `/device/${deviceId}/ws?role=host`, runner, undefined, { upgrade: "websocket" })).status).toBe(403);
    expect((await call("GET", `/device/${other.deviceId}/ws?role=host`, runner, undefined, { upgrade: "websocket" })).status).toBe(403);
  });

  it("manages its children's machines, and only theirs", async () => {
    const { u, main, other, runner } = await world();
    const child = `child-${rand()}`;
    expect((await startChild(u, runner, child, main.chatId)).status).toBe(200);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${child}/sleep`, runner, {})).status).toBe(200);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${other.chatId}/sleep`, runner, {})).status).toBe(403);
    expect((await call("DELETE", `/cloud/${u.orgId}/sessions/${other.chatId}`, runner)).status).toBe(403);
    expect((await call("DELETE", `/cloud/${u.orgId}/sessions/${main.chatId}`, runner)).status).toBe(403);
    expect((await call("DELETE", `/cloud/${u.orgId}/sessions/${child}`, runner)).status).toBe(200);
    expect((await call("GET", `/cloud/${u.orgId}/sessions`, runner)).status).toBe(403);
    expect((await call("DELETE", `/cloud/${u.orgId}`, runner)).status).toBe(403);
  });

  it("gives new work from a historical shared thread a dedicated machine", async () => {
    const { u, runner, main } = await world();
    const old = `old-${rand()}`;
    const next = `next-${rand()}`;
    await legacyChild(u, main.chatId, old);
    const started = await startChild(u, runner, next, old);
    expect(started.status, await started.clone().text()).toBe(200);
    const { deviceId } = await started.json() as { deviceId: string };
    expect(deviceId).not.toEqual(main.deviceId);
    expect(find(await rows(userBearer(u)), "chats", next)?.fields).toMatchObject({
      parentChatId: old, rootChatId: main.chatId, depth: 2
    });
    expect((await call("DELETE", `/cloud/${u.orgId}/sessions/${next}`, runner)).status).toBe(200);
  });

  it("starts nested delegates on their own machines within the harness depth limit", async () => {
    const { u, main, other, runner } = await world();
    expect((await startChild(u, runner, `x-${rand()}`, other.chatId)).status).toBe(403);
    const asUser = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: `x-${rand()}`,
      spaceId: main.spaceId,
      repo: { fullName: "someone/else", cloneUrl: "https://github.com/someone/else.git", defaultBranch: "main" }
    });
    expect(asUser.status).toBe(403);
    expect((await startChild(u, runner, `x-${rand()}`, main.chatId, { config: { harness: "unknown-harness" } })).status).toBe(400);

    const child = `child-${rand()}`;
    const { deviceId } = (await (await startChild(u, runner, child, main.chatId)).json()) as { deviceId: string };
    const key = await runnerKey();
    expect((await enroll(u, deviceId, await enrollCodeFor(deviceId), key.publicKey)).status).toBe(200);
    const childRunner = `Bearer ${await runnerToken(u, deviceId, key)}`;
    const denied = await startChild(u, childRunner, `g-${rand()}`, child, { maxDepth: 1 });
    expect(await denied.json()).toMatchObject({ error: "depth_limit" });
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/sleep`, userBearer(u), {})).status).toBe(200);
    await waitForSession(u, main.chatId, "sleeping");
    const grandchild = `g-${rand()}`;
    const started = await startChild(u, childRunner, grandchild, child, { placement: "shared", treePath: "1.1" });
    expect(started.status, await started.clone().text()).toBe(200);
    const grand = await started.json() as { deviceId: string };
    expect([main.deviceId, deviceId]).not.toContain(grand.deviceId);
    expect(find(await rows(userBearer(u)), "chats", grandchild)?.fields).toMatchObject({
      parentChatId: child, deviceId: grand.deviceId, depth: 2, rootChatId: main.chatId, treePath: "1.1"
    });
  });

  it("wakes a sleeping Cloud thread when it sends to it, as a person's send would", async () => {
    const { u, main, runner } = await world();
    const child = await readyChild(u, runner, main.chatId);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${child.chatId}/sleep`, runner, {})).status).toBe(200);
    await waitForSession(u, child.chatId, "sleeping");
    expect((await call("POST", `/device/${child.deviceId}/nudge`, runner, { chatId: child.chatId })).status).toBe(200);
    await waitForSession(u, child.chatId, "starting");
  });

  it("wakes another of the person's sleeping Cloud threads it sends to, not only its children", async () => {
    const { u, other, runner } = await world();
    expect((await session(u, other.chatId))?.state).toBe("sleeping");
    expect((await call("POST", `/device/${other.deviceId}/nudge`, runner, { chatId: other.chatId })).status).toBe(200);
    await waitForSession(u, other.chatId, "starting");
  });

  it("wakes its sleeping parent once it stops working: finished, or waiting on an answer", async () => {
    const { u, user, main, runner } = await world();
    const child = await readyChild(u, runner, main.chatId);
    const state = async () => (await session(u, main.chatId))?.state;
    const beat = (body: Record<string, number>) =>
      call("POST", "/runner/heartbeat", child.bearer, { activeRuns: 0, clients: 0, ...body });
    expect((await beat({ activeRuns: 1 })).status).toBe(200);
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/sleep`, user, {})).status).toBe(200);
    await waitForSession(u, main.chatId, "sleeping");
    expect((await beat({ activeRuns: 1 })).status).toBe(200);
    await new Promise((r) => setTimeout(r, 200));
    expect(await state()).toBe("sleeping");
    expect((await beat({ activeRuns: 1, waitingRuns: 1 })).status).toBe(200);
    await waitForSession(u, main.chatId, "starting");
  });

  it("a delegate's GitHub grant names its parent's machine; a main thread's names none, and no body can", async () => {
    const { u, main, runner } = await world();
    const github = { provider: "github", ts: Date.now(), sig: "c2ln", repo: "acme/app" };
    const lastGrant = async () => (await env.VAULT.calls()).filter((c) => c.method === "grant").at(-1)!.args[1];

    const asMain = { ...github, deviceId: main.deviceId };
    expect((await call("POST", "/vault/org1/grant", runner, { ...asMain, inheritFrom: "cloud-other" })).status).toBe(200);
    expect(await lastGrant()).toEqual(asMain);

    const { deviceId } = (await (await startChild(u, runner, `child-${rand()}`, main.chatId)).json()) as { deviceId: string };
    const key = await runnerKey();
    expect((await enroll(u, deviceId, await enrollCodeFor(deviceId), key.publicKey)).status).toBe(200);
    const childRunner = `Bearer ${await runnerToken(u, deviceId, key)}`;
    const asChild = { ...github, deviceId };
    expect((await call("POST", "/vault/org1/grant", childRunner, { ...asChild, inheritFrom: "cloud-other" })).status).toBe(200);
    expect(await lastGrant()).toEqual({ ...asChild, inheritFrom: main.deviceId });
    expect((await call("POST", "/vault/org1/grant", childRunner, { ...asChild, repo: "acme/other" })).status).toBe(403);

    const codex = { provider: "codex", deviceId, ts: Date.now(), sig: "c2ln" };
    expect((await call("POST", "/vault/org1/grant", childRunner, codex)).status).toBe(200);
    expect(await lastGrant()).toEqual(codex);
  });
});
