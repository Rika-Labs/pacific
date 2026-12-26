import { env, evictDurableObject, runDurableObjectAlarm, runInDurableObject, SELF } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { call, newUser, readySession, runnerToken, userBearer } from "./cloud-helpers";
import { driveName, drivePrefix } from "../../src/drive";
import { AUTH_ORG_HEADER, AUTH_USER_HEADER } from "../../src/env";

const workspace = (user: string, org = "org") => {
  const call = (action: string, body: unknown, token = `${user}@${org}`) => SELF.fetch(
    `https://edge.test/drive/${org}/${action}`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        [AUTH_USER_HEADER]: "spoof",
        [AUTH_ORG_HEADER]: "spoof",
        ...(token ? { authorization: `Bearer ${token}` } : {})
      },
      body: JSON.stringify(body)
    }
  );
  return {
    call,
    async ok(action: string, body: unknown) {
      const res = await call(action, body);
      const data = await res.json() as Record<string, any>;
      expect(res.status, JSON.stringify(data)).toBe(200);
      return data;
    },
    keys: async () => (await env.BLOBS.list({ prefix: drivePrefix(user) })).objects.map(o => o.key),
    stub: env.DRIVE_ROOMS.getByName(driveName(user))
  };
};

describe("private Drive", () => {
  it("shares artifacts with an enrolled Cloud thread until it is removed", async () => {
    const user = newUser();
    const local = workspace(user.userId, user.orgId);
    const { deviceId, key, chatId } = await readySession(user);
    const token = await runnerToken(user, deviceId, key);
    const path = "Projects/pacific/threads/plan.md";
    const saved = await local.call("write", { path, text: "cloud plan" }, token);
    expect(saved.status).toBe(200);
    const { id } = await saved.json<{ id: string }>();
    const entry = await local.ok("read", { id });
    expect(entry.text).toBe("cloud plan");
    await local.ok("write", { path, text: "local revision", rev: entry.rev });
    expect(await (await local.call("read", { id }, token)).json()).toMatchObject({ text: "local revision" });
    expect((await workspace(user.userId, "elsewhere").call("read", { id }, token)).status).toBe(403);
    expect((await workspace("other", user.orgId).call("read", { id })).status).toBe(404);
    expect((await call("DELETE", `/cloud/${user.orgId}/sessions/${chatId}`, userBearer(user))).ok).toBe(true);
    expect((await local.call("read", { id }, token)).status).toBe(403);
    expect((await local.call("delete", { path }, token)).status).toBe(403);
    expect((await local.ok("read", { id })).text).toBe("local revision");
  });

  it("binds each request to the signed-in owner and workspace, even by id", async () => {
    const alice = workspace("alice");
    const file = await alice.ok("write", { path: "secret", text: "private", requestId: "same" });
    expect((await alice.call("list", { path: "" }, "")).status).toBe(401);
    expect((await alice.call("list?token=alice@org", { path: "" }, "")).status).toBe(401);
    expect((await SELF.fetch("https://edge.test/drive/org/list", {
      headers: { authorization: "Bearer alice@org" }
    })).status).toBe(405);
    for (const token of ["alice", "alice@elsewhere", "runner:alice@org:cloud-1"]) {
      expect((await alice.call("read", { id: file.id }, token)).status).toBe(403);
      expect((await alice.call("write", { path: "other", text: "new" }, token)).status).toBe(403);
    }
    for (const other of [workspace("spoof"), workspace("alice", "spoof")]) {
      expect(await other.ok("list", { path: "" })).toEqual({ entries: [] });
      expect((await other.call("read", { id: file.id })).status).toBe(404);
      expect((await other.call("read", { path: "secret", userId: "alice" })).status).toBe(404);
      const own = await other.ok("write", { path: "secret", text: "other", requestId: "same" });
      expect(own.id).not.toBe(file.id);
    }
    expect((await alice.call("purge", {})).status).toBe(404);
    expect((await alice.stub.fetch("https://drive/purge", {
      method: "POST", headers: { [AUTH_USER_HEADER]: "spoof" }
    })).status).toBe(403);
    expect(await alice.ok("read", { id: file.id })).toMatchObject({ ...file, text: "private" });
  });

  it("creates parent directories, lists immediate children and searches by literal path or title", async () => {
    const { ok, keys } = workspace("laptop");
    const path = "Projects/Tree/spaces/🚀/threads/a%_b.md";
    const meta = { mime: "text/markdown", title: "Draft", threadId: "t1", artifactId: "a1" };
    const text = "\ufeffHello 🌿";
    const file = await ok("write", { path, text, ...meta });
    expect(file).toMatchObject({ path, name: "a%_b.md", dir: false, size: new TextEncoder().encode(text).length, ...meta });
    expect(file.updatedAt).toBeGreaterThan(1_700_000_000_000);
    expect(await ok("read", { path })).toEqual({ ...file, text });
    expect(await keys()).toEqual([expect.stringMatching(/^drive\/laptop\/org\/[a-z0-9-]+$/)]);
    expect((await ok("list", { path: "" })).entries).toEqual([expect.objectContaining({ path: "Projects", dir: true })]);
    await ok("write", { path: "Projects/Trees/aXXb.md", text: "" });
    expect(await ok("search", { query: "%_" })).toEqual({ entries: [file] });
    expect(await ok("search", { query: "draft" })).toEqual({ entries: [file] });
    expect(await ok("search", { path: "Projects/Tree/", query: ".MD" })).toEqual({ entries: [file] });
    const next = await ok("write", { path, rev: file.rev, text: "" });
    expect(await ok("read", { id: file.id })).toMatchObject({ ...meta, id: file.id, rev: next.rev, text: "", size: 0 });
    expect(await keys()).toHaveLength(2);
  });

  it("deduplicates retries with stable results and rejects changed payloads and concurrent stale writes", async () => {
    const { ok, call, keys, stub } = workspace("retry");
    const path = "Threads/test";
    const create = { path, text: "first", requestId: "req" };
    const [a, b] = await Promise.all([ok("write", create), ok("write", { requestId: "req", text: "first", path })]);
    expect(a).toEqual(b);
    await evictDurableObject(stub);
    expect(await ok("write", create)).toEqual(a);
    expect((await call("write", { ...create, title: "different" })).status).toBe(409);
    expect((await call("write", { path, text: "second" })).status).toBe(409);
    const writers = await Promise.all(["one", "two"].map(text => call("write", { path, text, rev: a.rev })));
    expect(writers.map(r => r.status).sort()).toEqual([200, 409]);
    const next = await writers.find(r => r.ok)!.json() as typeof a;
    expect(next.rev).toBeGreaterThan(a.rev);
    expect(next.id).toBe(a.id);
    expect(await ok("write", create)).toEqual(a);
    for (const action of ["write", "move", "delete"]) {
      expect((await call(action, { path, text: "no", to: "else", rev: a.rev })).status).toBe(409);
    }
    expect(await ok("read", { id: a.id })).toMatchObject(next);
    expect(await ok("delete", { path, rev: next.rev })).toEqual({ ok: true });
    expect(await keys()).toHaveLength(0);
    expect((await call("write", { path, text: "no", rev: next.rev })).status).toBe(409);
    const fresh = await ok("write", { path, text: "fresh" });
    expect(fresh.id).not.toBe(a.id);
    expect(fresh.rev).toBeGreaterThan(next.rev);
    expect((await call("delete", { path, rev: a.rev })).status).toBe(409);
  });

  it("moves entire subtrees without copying bytes or overwriting another entry", async () => {
    const { ok, call, keys } = workspace("folders");
    const folder = await ok("mkdir", { path: "🌲_%" });
    expect(await ok("mkdir", { path: folder.path })).toEqual(folder);
    const base64 = "AP/+AA==";
    const file = await ok("write", { path: "🌲_%/sub/f", base64 });
    const other = await ok("write", { path: "🌲_%2/f", text: "keep" });
    const before = await keys();
    expect((await call("delete", { path: folder.path })).status).toBe(409);
    for (const to of ["🌲_%/sub/child", "🌲_%2", other.path]) {
      expect((await call("move", { path: folder.path, to })).status).toBe(409);
    }
    const moved = await ok("move", { path: folder.path, to: "outer/new", rev: folder.rev });
    expect(moved).toMatchObject({ id: folder.id, path: "outer/new" });
    expect(moved.rev).not.toBe(folder.rev);
    expect((await ok("list", { path: "outer/new" })).entries[0].path).toBe("outer/new/sub");
    const updated = await ok("read", { id: file.id });
    expect(updated).toMatchObject({ path: "outer/new/sub/f", base64, size: 4 });
    expect(updated.rev).not.toBe(file.rev);
    expect(await ok("read", { path: other.path })).toMatchObject(other);
    expect((await call("read", { path: file.path })).status).toBe(404);
    await ok("move", { path: updated.path, to: "f", rev: updated.rev });
    expect(await ok("delete", { path: "outer/new/sub" })).toEqual({ ok: true });
    expect(await keys()).toEqual(before);
  });

  it("keeps file bytes out of SQLite and enforces the JSON request limit", async () => {
    const { ok, call, keys, stub } = workspace("large");
    const path = "large.txt";
    const text = "x".repeat(2_500_000);
    const file = await ok("write", { path, text, requestId: "large" });
    expect(file.size).toBe(text.length);
    await evictDurableObject(stub);
    expect((await ok("read", { id: file.id })).text === text).toBe(true);
    expect((await call("write", { path, rev: file.rev, text: "z".repeat(8 * 1024 * 1024) })).status).toBe(413);
    const [key] = await keys();
    await env.BLOBS.delete(key!);
    expect((await call("read", { path })).status).toBe(503);
    expect((await ok("list", { path: "" })).entries).toEqual([file]);
  });

  it("rejects invalid paths and bodies before upload and cleans abandoned uploads", async () => {
    const { call, ok, keys, stub } = workspace("invalid");
    for (const path of ["", "/etc", "C:", "C:/windows", "..", "a/../b", "a//b", "a/./b", "c\\d", "x\0y", "x".repeat(256)]) {
      expect((await call("write", { path, text: "" })).status).toBe(400);
    }
    for (const body of [null, [], { path: "x" }, { path: "x", text: "t", base64: "YQ==" }, { path: "x", base64: "!" }]) {
      expect((await call("write", body)).status).toBe(400);
    }
    await ok("write", { path: "parent", text: "keep" });
    expect((await call("write", { path: "parent/file", text: "blocked" })).status).toBe(409);
    expect((await call("mkdir", { path: "parent" })).status).toBe(409);
    expect(await keys()).toHaveLength(1);
    // Simulate a power loss after R2 upload, before publishing the entry.
    await runInDurableObject(stub, (_i, s) => {
      s.storage.sql.exec("INSERT INTO garbage VALUES (?)", "drive/invalid/org/staged");
    });
    await env.BLOBS.put("drive/invalid/org/staged", "unpublished");
    await runDurableObjectAlarm(stub);
    expect(await keys()).toHaveLength(1);
    expect(await ok("read", { path: "parent" })).toMatchObject({ text: "keep" });
    expect(await runInDurableObject(stub, (_i, s) => s.storage.sql.exec("SELECT * FROM garbage").toArray())).toEqual([]);
  });
});
