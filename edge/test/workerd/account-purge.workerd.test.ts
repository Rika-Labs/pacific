import { env, introspectWorkflow, runInDurableObject, SELF } from "cloudflare:test";
import { beforeAll, describe, expect, it } from "vitest";
import { applyErrorSchema } from "./account-deletion-fixture";
import { automationRoom } from "../../src/automations/routes";
import { signCookiePayload, type AdminSession } from "../../src/admin-auth";
import { handleAdminDashboard } from "../../src/admin-ui";
import type { Env } from "../../src/env";

const ADMIN = "https://admin.localhost";
const SESSION_SECRET = "purge-test-session-secret";
const adminEnv = {
  ...(env as unknown as Env),
  WORKOS_API_KEY: "sk_test",
  ADMIN_SESSION_SECRET: SESSION_SECRET,
  ADMIN_ACCESS: "@pacific.rikalabs.sh",
  PACIFIC_SUPERADMIN: "founder@pacific.rikalabs.sh"
};
const sessionHeaders = async (email: string) => {
  const userId = `user_${email.split("@")[0]}`;
  // Admin access is re-checked against the live WorkOS profile on every request.
  await workosControl("__users", { id: userId, email });
  const session: AdminSession = {
    v: 1,
    typ: "admin_session",
    userId,
    email,
    name: null,
    orgIds: [],
    exp: Date.now() + 3_600_000
  };
  return {
    cookie: `__Host-pacific_admin=${await signCookiePayload(`explicit:${SESSION_SECRET}`, session, "admin_session")}`,
    "x-pacific-admin": "1",
    "content-type": "application/json"
  };
};
let adminHeaders: Record<string, string> = {};
const admin = (path: string, init: RequestInit = {}) => {
  const url = new URL(`${ADMIN}${path}`);
  return handleAdminDashboard(new Request(url, init), adminEnv, url);
};

const newId = (prefix: string) => `${prefix}_${crypto.randomUUID().replaceAll("-", "").slice(0, 16)}`;

const workosControl = (path: string, body: unknown) =>
  fetch(`https://api.workos.com/${path}`, { method: "POST", body: JSON.stringify(body) }).then(
    (r) => r.json() as Promise<Record<string, string>>
  );
const workosState = async () =>
  (await (await fetch("https://api.workos.com/__state")).json()) as {
    users: { id: string }[];
    deletedOrgs: string[];
  };

const tables = (stub: DurableObjectStub) =>
  runInDurableObject(stub, (_instance, state) =>
    state.storage.sql
      .exec<{ name: string }>("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '\\_%' ESCAPE '\\' AND name NOT LIKE 'sqlite_%'")
      .toArray()
      .map((r) => r.name)
      .sort()
  );

const threadStub = (threadId: string) => env.CHAT_ROOMS.get(env.CHAT_ROOMS.idFromName(`chat2/${threadId}`));
const registryStub = (orgId: string, userId: string) => env.REGISTRY_ROOMS.get(env.REGISTRY_ROOMS.idFromName(`reg1/${orgId}/${userId}`));
const deviceStub = (deviceId: string) => env.DEVICE_ROOMS.get(env.DEVICE_ROOMS.idFromName(`d2/${deviceId}`));

const seedThread = (threadId: string, owner: string) =>
  runInDurableObject(threadStub(threadId), (_i, state) => {
    state.storage.sql.exec("INSERT INTO meta (key, value) VALUES ('owner', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value", owner);
    state.storage.sql.exec(
      "INSERT INTO rows (seq, device, batch_id, bytes, received_at) VALUES (1, 'laptop', 'b1', ?, ?)",
      new TextEncoder().encode("my secret thread"),
      Date.now()
    );
    return state.id.toString();
  });

const seedRegistry = (orgId: string, userId: string, rows: { kind: string; id: string }[]) =>
  runInDurableObject(registryStub(orgId, userId), (_i, state) => {
    let seq = 0;
    for (const row of rows) {
      state.storage.sql.exec(
        "INSERT INTO rows (kind, id, seq, deleted, del_hlc, fields, clocks) VALUES (?, ?, ?, 0, NULL, ?, '{}')",
        row.kind,
        row.id,
        ++seq,
        JSON.stringify({ title: "Project Zeus", cwd: "/Users/someone/secret" })
      );
    }
    state.storage.sql.exec("INSERT INTO push_targets (device, token, environment, prefs, updated_at) VALUES ('phone', 'abcdef0123456789abcdef0123456789', 'production', '{}', 1)");
    return state.id.toString();
  });

const seedDevice = (deviceId: string, owner: string) =>
  runInDurableObject(deviceStub(deviceId), (_i, state) => {
    state.storage.sql.exec("INSERT INTO meta (key, value) VALUES ('owner', ?)", owner);
  });

const bucketKeys = async (prefix: string) => (await env.BLOBS.list({ prefix })).objects.map((o) => o.key);

describe("admin account deletion", () => {
  beforeAll(async () => {
    await applyErrorSchema(env.ERRORS_DB);
    adminHeaders = await sessionHeaders("founder@pacific.rikalabs.sh");
  });

  it("is limited to PACIFIC_SUPERADMIN: maintainers and the operator token are refused", async () => {
    const userId = newId("user");
    const email = `${newId("doomed")}@example.net`;
    await workosControl("__users", { id: userId, email });
    for (const headers of [
      await sessionHeaders("maintainer@pacific.rikalabs.sh"),
      { authorization: "Bearer test-admin-token", "content-type": "application/json" }
    ]) {
      const lookup = await admin(`/api/users/lookup?q=${encodeURIComponent(email)}`, { headers });
      expect(lookup.status).toBe(403);
      expect(((await lookup.json()) as { error: string }).error).toBe("superadmin_required");
      const del = await admin(`/api/users/${userId}/delete`, { method: "POST", headers, body: JSON.stringify({ confirm: email }) });
      expect(del.status).toBe(403);
    }
    expect((await workosState()).users.some((u) => u.id === userId)).toBe(true);

    const me = await admin("/api/me", { headers: await sessionHeaders("maintainer@pacific.rikalabs.sh") });
    expect(((await me.json()) as { user: { superadmin: boolean } }).user.superadmin).toBe(false);
    const founder = await admin("/api/me", { headers: adminHeaders });
    expect(((await founder.json()) as { user: { superadmin: boolean } }).user.superadmin).toBe(true);
  });

  it("refuses without admin auth or a matching confirmation", async () => {
    const userId = newId("user");
    const email = `${newId("doomed")}@example.net`;
    await workosControl("__users", { id: userId, email });

    const anonymous = await admin(`/api/users/${userId}/delete`, { method: "POST", body: "{}" });
    expect(anonymous.status).toBe(401);

    const wrong = await admin(`/api/users/${userId}/delete`, {
      method: "POST",
      headers: adminHeaders,
      body: JSON.stringify({ confirm: "someone-else@example.net" })
    });
    expect(wrong.status).toBe(400);
    expect(((await wrong.json()) as { error: string }).error).toBe("confirm_mismatch");
    expect((await workosState()).users.some((u) => u.id === userId)).toBe(true);
  });

  it("looks a user up, deletes them, and purges threads, devices, blobs, backups, credentials and error reports", async () => {
    const userId = newId("user");
    const otherUser = newId("user");
    const email = `${newId("doomed")}@example.net`;
    const soloOrg = newId("org");
    const sharedOrg = newId("org");
    await workosControl("__users", { id: userId, email, first_name: "Doomed" });
    await workosControl("__users", { id: otherUser, email: `${newId("stays")}@example.net` });
    await workosControl("__memberships", { user_id: userId, organization_id: soloOrg, role: "admin" });
    await workosControl("__memberships", { user_id: userId, organization_id: sharedOrg, role: "member" });
    await workosControl("__memberships", { user_id: otherUser, organization_id: sharedOrg, role: "admin" });

    const mine = [newId("chat"), newId("chat")];
    const sharedThread = newId("chat");
    const foreignThread = newId("chat");
    const device = newId("laptop");
    const threadDoIds = await Promise.all(mine.map((c) => seedThread(c, userId)));
    await seedThread(sharedThread, userId);
    await seedThread(foreignThread, otherUser);
    await seedDevice(device, userId);
    const registryDoId = await seedRegistry(soloOrg, userId, [
      ...mine.map((id) => ({ kind: "chats", id })),
      { kind: "chats", id: foreignThread },
      { kind: "devices", id: device }
    ]);
    await seedRegistry(sharedOrg, userId, [{ kind: "chats", id: sharedThread }]);

    const createAutomation = (user: string) => SELF.fetch(`https://edge.test/automations/${sharedOrg}/create`, {
      method: "POST", headers: { authorization: `Bearer ${user}@${sharedOrg}` },
      body: JSON.stringify({
        name: "Check", prompt: "Check on this", triggers: [
          { type: "schedule", cron: "0 9 * * *", timezone: "UTC" }, { type: "webhook" }
        ]
      })
    });
    const created = await createAutomation(userId);
    expect(created.status).toBe(200);
    const { webhookUrl } = await created.json<{ webhookUrl: string }>();
    const scheduled = env.AUTOMATIONS.getByName(automationRoom(sharedOrg, userId));
    const alarm = () => runInDurableObject(scheduled, (_, state) => state.storage.getAlarm());
    expect(await alarm()).not.toBeNull();

    const driveWrite = (user: string, org: string) => SELF.fetch(`https://edge.test/drive/${org}/write`, {
      method: "POST", headers: { authorization: `Bearer ${user}@${org}` },
      body: JSON.stringify({ path: "Threads/private", text: "secret", requestId: "upload" })
    });
    expect((await driveWrite(userId, sharedOrg)).status).toBe(200);
    expect((await driveWrite(userId, "former_org")).status).toBe(200);
    expect((await driveWrite(otherUser, sharedOrg)).status).toBe(200);
    expect(await bucketKeys(`drive/${userId}/`)).toHaveLength(2);

    await env.BLOBS.put(`attachments/${userId}/${mine[0]}/up1`, "file");
    await env.BLOBS.put(`blob/${userId}/${mine[0]}/part1`, "tool output");
    await env.BLOBS.put(`backup/chat2/${threadDoIds[0]}/latest.json`, "{}");
    await env.BLOBS.put(`backup/registry/${registryDoId}/latest.json`, "{}");
    await env.BLOBS.put(`attachments/${otherUser}/c/keep`, "not theirs");

    await env.ERRORS_DB.prepare(
      "INSERT INTO error_issues (id, fingerprint, title, kind, source, first_seen, last_seen, sample_message) VALUES ('iss_p', 'fp_p', 't', 'panic', 'desktop', 1, 1, 'm')"
    ).run();
    await env.ERRORS_DB.prepare(
      "INSERT INTO error_events (id, issue_id, kind, source, message, user_id, user_email, created_at) VALUES ('ev_p1', 'iss_p', 'panic', 'desktop', 'm', ?, ?, 1), ('ev_p2', 'iss_p', 'panic', 'desktop', 'm', NULL, ?, 1)"
    )
      .bind(userId, email, email.toUpperCase())
      .run();

    const looked = await admin(`/api/users/lookup?q=${encodeURIComponent(email)}`, { headers: adminHeaders });
    expect(looked.status).toBe(200);
    const preview = (await looked.json()) as {
      user: { id: string; email: string };
      orgs: { id: string; soleMember: boolean }[];
      inventory: { chats: number; devices: number };
    };
    expect(preview.user.id).toBe(userId);
    expect(preview.inventory).toMatchObject({ chats: 4, devices: 1 });
    expect(preview.orgs.find((o) => o.id === soloOrg)?.soleMember).toBe(true);
    expect(preview.orgs.find((o) => o.id === sharedOrg)?.soleMember).toBe(false);

    await using purges = await introspectWorkflow(env.ACCOUNT_PURGE);
    const deleted = await admin(`/api/users/${userId}/delete`, {
      method: "POST",
      headers: adminHeaders,
      body: JSON.stringify({ confirm: email.toUpperCase() })
    });
    expect(deleted.status).toBe(200);
    const { deletionId, deletedOrgs } = (await deleted.json()) as { deletionId: string; deletedOrgs: string[] };
    expect(deletedOrgs).toEqual([soloOrg]);

    const state = await workosState();
    expect(state.users.some((u) => u.id === userId)).toBe(false);
    expect(state.deletedOrgs).toContain(soloOrg);
    expect(state.deletedOrgs).not.toContain(sharedOrg);

    const [instance] = await purges.get();
    await instance!.waitForStatus("complete");

    for (const threadId of [...mine, sharedThread]) expect(await tables(threadStub(threadId))).toEqual(["purge_marker"]);
    expect(await tables(threadStub(foreignThread))).not.toEqual(["purge_marker"]);
    expect(await tables(deviceStub(device))).toEqual(["purge_marker"]);
    expect(await tables(registryStub(soloOrg, userId))).toEqual(["purge_marker"]);
    expect(await tables(registryStub(sharedOrg, userId))).toEqual(["purge_marker"]);

    expect(await tables(scheduled)).toEqual(["purge_marker"]);
    expect(await alarm()).toBeNull();
    expect((await createAutomation(userId)).status).toBe(410);
    expect((await SELF.fetch(webhookUrl, { method: "POST", body: "{}" })).status).toBe(410);
    expect((await createAutomation(otherUser)).status).toBe(200);

    expect(await tables(env.DRIVE_ROOMS.getByName(`drive1/${userId}`))).toEqual(["purge_marker"]);
    expect((await driveWrite(userId, sharedOrg)).status).toBe(410);
    expect((await driveWrite(userId, "former_org")).status).toBe(410);
    expect(await bucketKeys(`drive/${userId}/`)).toEqual([]);
    expect(await bucketKeys(`drive/${otherUser}/`)).toHaveLength(1);

    expect(await bucketKeys(`attachments/${userId}/`)).toEqual([]);
    expect(await bucketKeys(`blob/${userId}/`)).toEqual([]);
    expect(await bucketKeys(`backup/chat2/${threadDoIds[0]}/`)).toEqual([]);
    expect(await bucketKeys(`backup/registry/${registryDoId}/`)).toEqual([]);
    expect(await bucketKeys(`attachments/${otherUser}/`)).toHaveLength(1);

    const events = await env.ERRORS_DB.prepare("SELECT id FROM error_events WHERE id IN ('ev_p1', 'ev_p2')").all();
    expect(events.results).toEqual([]);

    const vaultCalls = await env.VAULT.calls();
    expect(vaultCalls.some((c) => c.method === "purgeUser" && c.args[0] === userId)).toBe(true);

    // A device still holding a valid token can't sync the data back.
    const bearer = `Bearer ${userId}@${soloOrg}`;
    expect((await SELF.fetch(`https://edge.test/registry/${soloOrg}/stats`, { headers: { authorization: bearer } })).status).toBe(410);
    expect((await SELF.fetch(`https://edge.test/chat2/${mine[0]}/stats`, { headers: { authorization: bearer } })).status).toBe(410);

    const log = await admin(`/api/users/deletions?userId=${userId}`, { headers: adminHeaders });
    const { deletions } = (await log.json()) as {
      deletions: { id: string; status: string; source: string; requestedBy: string; report: Record<string, number> }[];
    };
    expect(deletions).toHaveLength(1);
    expect(deletions[0]).toMatchObject({ id: deletionId, status: "done", source: "admin", requestedBy: "founder@pacific.rikalabs.sh" });
    expect(deletions[0]!.report).toMatchObject({ chats: 3, chatsSkipped: 1, devices: 1, orgs: 2 });
    expect(JSON.stringify(deletions)).not.toContain(email);

    const again = await admin(`/api/users/${userId}/delete`, {
      method: "POST",
      headers: adminHeaders,
      body: JSON.stringify({ confirm: userId })
    });
    expect(again.status).toBe(200);
    expect(await again.json()).toMatchObject({ deletionId, alreadyRunning: true });
  });
});
