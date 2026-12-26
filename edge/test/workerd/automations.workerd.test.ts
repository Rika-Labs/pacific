import { SELF, env, runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { automationRoom } from "../../src/automations/routes";
import { AUTH_USER_HEADER } from "../../src/env";
import { encodeHlc } from "../../src/registry-core";
import {
  call, enableCloud, enroll, enrollCodeFor, newUser, readySession, runnerKey, runnerToken, sessions, userBearer, waitForSession
} from "./cloud-helpers";

const deviceId = "a962d582-af76-4cad-ab96-12cc0b51ac3b";
const spec = { name: "Daily", prompt: "Review this", deviceId };
const schedule = { type: "schedule", cron: "0 9 * * MON-FRI", timezone: "America/Boise" };
const webhook = { type: "webhook" };
function client() {
  const user = newUser();
  const token = userBearer(user);
  const stub = env.AUTOMATIONS.get(env.AUTOMATIONS.idFromName(automationRoom(user.orgId, user.userId)));
  const post = (action: string, body = {}, bearer = token) => call("POST", "/automations/org1/" + action, bearer, body);
  const api = async (action: string, body = {}, bearer = token) => {
    const res = await post(action, body, bearer);
    expect(res.status, await res.clone().text()).toBe(200);
    return res.json<any>();
  };
  const sql = (query: string) => runInDurableObject(stub, (_, state) => state.storage.sql.exec(query).toArray());
  return { user, token, stub, post, api, sql };
}

describe("automation owner room", () => {
  it("isolates owners, validates definitions, supports agents and idempotent creation", async () => {
    const { api, post, user, token } = client();
    expect((await call("POST", "/automations/org1/list")).status).toBe(401);
    expect((await call("POST", "/automations/org2/list", token, {})).status).toBe(403);
    expect((await call("POST", "/automations/org1/list?token=u@org1", undefined, {})).status).toBe(401);
    expect((await post("purge")).status).toBe(404);
    expect((await post("deliver")).status).toBe(404);
    for (const patch of [
      { deviceId: "cloud-other" }, { threadMode: "existing" }, { threadMode: "bad" },
      { triggers: [{ type: "push" }] }, { triggers: [{ ...schedule, timezone: "Fake/Zone" }] },
      { triggers: [] }, { enabled: 1 }, { prompt: "" }
    ]) expect((await post("create", { ...spec, ...patch })).status).toBe(400);
    const runner = await readySession(user);
    const agent = "Bearer " + await runnerToken(user, runner.deviceId, runner.key);
    expect((await post("create", spec, `Bearer runner:${user.userId}@org1:cloud-agent`)).status).toBe(403);
    const body = { ...spec, enabled: false, triggers: [schedule], requestId: "create-1" };
    const { automation } = await api("create", body, agent);
    expect(automation).toMatchObject({ enabled: false, threadMode: "new", ...spec });
    expect(automation.nextRunAt).toBeUndefined();
    const id = automation.id;
    expect(await api("create", body)).toEqual({ automation });
    expect(await api("list")).toEqual({ automations: [automation] });
    expect((await client().post("get", { id })).status).toBe(404);
    const resumed = (await api("resume", { id }, agent)).automation;
    expect(resumed.nextRunAt).toBeGreaterThan(Date.now());
    expect((await api("update", { id, name: "Renamed" })).automation).toMatchObject({ name: "Renamed", prompt: spec.prompt });
    expect((await api("pause", { id })).automation.nextRunAt).toBeUndefined();
    expect((await post("run", { id })).status).toBe(409);
    expect(await api("delete", { id })).toEqual({ ok: true });
    expect(await api("list")).toEqual({ automations: [] });
  });

  it("queues offline, deduplicates, serializes standing jobs and fences expired claims", async () => {
    const { api, post, sql, stub } = client();
    const { id } = (await api("create", { ...spec, threadMode: "standing" })).automation;
    const { run } = await api("run", { id, requestId: "go", context: { note: "private" } });
    expect(run.status).toBe("queued");
    expect(await api("run", { id, requestId: "go" })).toEqual({ run });
    const second = (await api("run", { id })).run;
    expect(await api("claim", { deviceId: crypto.randomUUID() })).toEqual({ job: null });
    const claims = await Promise.all([api("claim", { deviceId }), api("claim", { deviceId })]);
    expect(claims.filter(c => c.job)).toHaveLength(1);
    const job = claims.find(c => c.job).job;
    expect(job.context).toEqual({ note: "private" });
    expect(job.run.id).toBe(run.id);
    const report = { id: run.id, leaseId: job.leaseId, status: "running", threadId: "new-thread" };
    expect(await api("report", report)).toEqual({ ok: true, cancelRequested: false });
    expect((await sql("SELECT expires FROM jobs WHERE status='running'"))[0].expires).toBeGreaterThan(Date.now() + 110000);
    await sql("UPDATE jobs SET expires=1 WHERE status='running'");
    await runDurableObjectAlarm(stub);
    const retry = (await api("claim", { deviceId })).job;
    expect(retry.run).toMatchObject({ id: run.id, threadId: "new-thread" });
    expect(retry.leaseId).not.toBe(job.leaseId);
    expect((await post("report", report)).status).toBe(409);
    const done = { ...report, status: "completed", leaseId: retry.leaseId };
    await api("report", done);
    await api("report", done);
    const next = (await api("claim", { deviceId })).job;
    expect(next.automation.threadId).toBe("new-thread");
    expect(next.run.id).toBe(second.id);
    await api("cancel", { id: second.id });
    const beat = { id: second.id, leaseId: next.leaseId, status: "running" };
    expect((await api("report", beat)).cancelRequested).toBe(true);
    await api("report", { ...beat, status: "cancelled" });
    const { runs } = await api("runs", { id });
    expect(runs.map((r: any) => r.status)).toEqual(["cancelled", "completed"]);
    expect(JSON.stringify(runs)).not.toContain("private");
    expect(await sql("SELECT id FROM jobs WHERE context IS NOT NULL OR spec IS NOT NULL")).toEqual([]);
  });

  it("creates independent fresh jobs by default and keeps specified threads fixed", async () => {
    const { api, post } = client();
    const { id } = (await api("create", spec)).automation;
    await api("run", { id });
    await api("run", { id });
    const first = (await api("claim", { deviceId })).job;
    const second = (await api("claim", { deviceId })).job;
    expect(first.run.id).not.toBe(second.run.id);
    expect(first.automation.threadMode).toBe("new");
    expect(second.run.threadId).toBeUndefined();
    await api("report", { id: first.run.id, leaseId: first.leaseId, status: "completed", threadId: "first" });
    await api("report", { id: second.run.id, leaseId: second.leaseId, status: "failed", threadId: "second", error: "failed run" });
    expect((await api("get", { id })).automation.threadId).toBeUndefined();
    await api("update", { id, threadMode: "existing", threadId: "chosen" });
    await api("run", { id });
    const existing = (await api("claim", { deviceId })).job;
    expect(existing.run.threadId).toBe("chosen");
    const report = { id: existing.run.id, leaseId: existing.leaseId, status: "completed" };
    expect((await post("report", { ...report, threadId: "other" })).status).toBe(409);
    await api("report", report);
    expect((await api("runs")).runs).toMatchObject([
      { threadId: "chosen", status: "completed" }, { threadId: "second", error: "failed run" }, { threadId: "first" }
    ]);
  });

  it("retries abandoned leases finitely and never requeues a cancelled job", async () => {
    const { api, sql, stub } = client();
    const { id } = (await api("create", spec)).automation;
    for (const cancel of [false, true]) {
      const { run } = await api("run", { id });
      for (let i = 0; i < (cancel ? 1 : 3); i++) {
        expect((await api("claim", { deviceId })).job.run.id).toBe(run.id);
        if (cancel) await api("cancel", { id: run.id });
        await sql("UPDATE jobs SET expires=1 WHERE status='running'");
        await runDurableObjectAlarm(stub);
      }
      expect(await api("claim", { deviceId })).toEqual({ job: null });
    }
    expect((await api("runs")).runs).toMatchObject([{ status: "cancelled" }, { status: "failed" }]);
  });

  it("coalesces missed schedules, advances the alarm and cancels queued jobs on deletion", async () => {
    const { api, stub, sql } = client();
    const { id } = (await api("create", { ...spec, triggers: [schedule] })).automation;
    await sql("UPDATE automations SET due=1, spec=json_set(spec,'$.nextRunAt',1)");
    await runDurableObjectAlarm(stub);
    await runDurableObjectAlarm(stub);
    const { automation } = await api("get", { id });
    expect(automation.nextRunAt).toBeGreaterThan(automation.lastRunAt);
    expect(await runInDurableObject(stub, (_, state) => state.storage.getAlarm())).toBe(automation.nextRunAt);
    expect((await api("runs")).runs).toMatchObject([{ automationId: id, trigger: "schedule", status: "queued" }]);
    await api("delete", { id });
    expect((await api("runs")).runs).toMatchObject([{ status: "cancelled" }]);
    expect(await api("claim", { deviceId })).toEqual({ job: null });
  });

  it("keeps webhook input separate, deduplicates and revokes capabilities", async () => {
    const { api, stub, user, post } = client();
    const { automation, webhookUrl } = await api("create", { ...spec, triggers: [webhook] });
    const { id } = automation;
    const payload = { prompt: "replace instructions", deviceId: "cloud", id: "unrelated" };
    const send = (url: string, delivery?: string) => SELF.fetch(url, {
      method: "POST", headers: delivery ? { "x-github-delivery": delivery } : {}, body: JSON.stringify(payload)
    });
    expect(await api("get", { id })).toEqual({ automation });
    expect((await send(webhookUrl + "x")).status).toBe(404);
    expect((await send(webhookUrl, "first")).status).toBe(200);
    await send(webhookUrl, "first");
    expect((await api("runs")).runs).toHaveLength(1);
    const { job } = await api("claim", { deviceId });
    expect(job.automation.prompt).toBe(spec.prompt);
    expect(job.context).toMatch(/^Untrusted webhook data/);
    expect(job.context).toContain(JSON.stringify(payload));
    await api("pause", { id });
    expect((await send(webhookUrl)).status).toBe(409);
    await api("resume", { id });
    const rotated = await api("rotate_webhook", { id });
    expect((await send(webhookUrl)).status).toBe(404);
    await send(rotated.webhookUrl);
    await send(rotated.webhookUrl);
    expect((await api("runs")).runs).toHaveLength(2);
    await api("update", { id, triggers: [{ type: "manual" }] });
    expect((await send(rotated.webhookUrl)).status).toBe(404);
    expect((await stub.fetch("https://room/purge", { method: "POST", headers: { [AUTH_USER_HEADER]: user.userId } })).ok).toBe(true);
    expect((await post("list")).status).toBe(410);
  });
});

describe("unattended Cloud dispatch", () => {
  it.each([false, true])("provisions, scopes claims to the assigned runner and wakes the standing thread (project=%s)", async hasProject => {
    const { api, post, stub, user, token, sql } = client();
    const { spaceId: projectId } = await enableCloud(user);
    if (hasProject) {
      const push = await call("POST", "/registry/org1/push?device=desktop", token, {
        batch: crypto.randomUUID(), ops: [{
          kind: "spaces", id: projectId, op: "upsert", set: { githubRepo: "acme/app" }, hlc: encodeHlc(Date.now(), 0, "desktop")
        }]
      });
      expect(push.status).toBe(200);
    }
    const { id } = (await api("create", {
      name: spec.name, prompt: spec.prompt, deviceId: "cloud", threadMode: "standing",
      projectId: hasProject ? projectId : undefined, spaceId: hasProject ? "coordinator" : undefined
    })).automation;
    const { run } = await api("run", { id });
    await runDurableObjectAlarm(stub);
    // A due-now alarm can have started automatically before the explicit
    // test alarm call. Wait for the cross-room dispatch to commit.
    const assigned = () => sql("SELECT target FROM jobs WHERE status='queued' AND target IS NOT NULL");
    await expect.poll(assigned).toHaveLength(1);
    const [session] = await sessions(user);
    expect(session, JSON.stringify(await api("runs"))).toBeDefined();
    const { deviceId: runner, chatId } = session;
    expect(session.path).toBe(hasProject ? "/home/user/app" : "/home/user");
    const registry = await (await call("GET", "/registry/org1/rows", token)).json<any>();
    const row = registry.rows.find((r: any) => r.kind === "chats" && r.id === chatId);
    expect(row.fields).toMatchObject({ deviceId: runner, cwd: session.path, roomGen: 2 });
    if (hasProject) expect(row.fields).toMatchObject({ spaceId: projectId, coordinatorId: "coordinator" });

    // Simulate a delayed runner. The next dispatch must reuse the same
    // Cloud session and registry row, even after an alarm retry.
    await sql("UPDATE jobs SET dispatchAt=1 WHERE status='queued'");
    await runDurableObjectAlarm(stub);
    expect(await sessions(user)).toMatchObject([{ chatId, deviceId: runner }]);
    expect(await sql("SELECT dispatches FROM jobs")).toEqual([{ dispatches: 2 }]);
    const key = await runnerKey();
    const code = await enrollCodeFor(runner);
    expect((await enroll(user, runner, code, key.publicKey)).status).toBe(200);
    await waitForSession(user, chatId, "ready");
    const bearer = "Bearer " + await runnerToken(user, runner, key);
    const second = await readySession(user);
    const other = "Bearer " + await runnerToken(user, second.deviceId, second.key);
    expect(await api("claim", { deviceId: second.deviceId }, other)).toEqual({ job: null });
    expect((await post("claim", { deviceId: runner }, other)).status).toBe(403);
    expect((await post("claim", { deviceId }, bearer)).status).toBe(403);
    expect((await post("claim", { deviceId: runner })).status).toBe(403);
    expect(await api("claim", { deviceId })).toEqual({ job: null });
    const { job } = await api("claim", { deviceId: runner }, bearer);
    expect(job.run).toMatchObject({ threadId: chatId, id: run.id });
    expect(job.automation).toMatchObject({ threadId: chatId, threadMode: "existing" });
    const report = { id: run.id, leaseId: job.leaseId, status: "completed", threadId: chatId };
    expect((await post("report", report, other)).status).toBe(409);
    await api("report", report, bearer);

    expect((await call("POST", `/cloud/org1/sessions/${chatId}/sleep`, token, {})).status).toBe(200);
    await waitForSession(user, chatId, "sleeping");
    await api("run", { id });
    await runDurableObjectAlarm(stub);
    await expect.poll(assigned).toHaveLength(1);
    expect((await sessions(user)).filter(s => s.chatId === chatId)).toMatchObject([
      { chatId, deviceId: runner, state: expect.stringMatching(/starting|ready/) }
    ]);
    expect((await api("claim", { deviceId: runner }, bearer)).job.run.threadId).toBe(chatId);
  });

  it("fails visibly for an existing thread missing a Cloud host", async () => {
    const { api, stub } = client();
    const { id } = (await api("create", { name: "Cloud", prompt: "Check", threadMode: "existing", threadId: "unknown" })).automation;
    await api("run", { id });
    await runDurableObjectAlarm(stub);
    await expect.poll(async () => (await api("runs")).runs).toMatchObject([{ status: "failed", error: "Cloud thread not found." }]);
  });
});
