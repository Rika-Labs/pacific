import { env } from "cloudflare:workers";
import { runInDurableObject } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { accountStub } from "../../src/names";
import {
  connectGithub,
  githubConnectRoutes,
  json,
  mockUpstream,
  setup,
  signedGrant,
  value,
  vault,
  type UpstreamCall
} from "./helpers";

afterEach(() => vi.restoreAllMocks());

const API = "https://api.github.com";
const INSTALLATIONS = `${API}/user/installations?per_page=100`;
const USER_TOKEN = "ghu_user_SECRET_token_0001";
const mintUrl = (id: number) => `${API}/app/installations/${id}/access_tokens`;
const SCOPED = `${API}/applications/Iv1.testclient/token/scoped`;
const BASIC = `Basic ${btoa("Iv1.testclient:test-client-secret")}`;
const HOUR = 60 * 60_000;

const installation = (id: number, login: string, extra: Record<string, unknown> = {}) => ({
  id,
  account: { login, type: "Organization" },
  suspended_at: null,
  ...extra
});

const minted = (token: string, expiresAt = Date.now() + HOUR) =>
  json({ token, expires_at: new Date(expiresAt).toISOString(), permissions: { contents: "write" } }, 201);

const bearer = (call: UpstreamCall) => new Headers(call.init?.headers).get("authorization")?.replace(/^Bearer /, "");

const tokenRows = (userId: string) =>
  runInDurableObject(accountStub(env, userId, "github"), (_instance, state) =>
    state.storage.sql
      .exec<{ key: string; login: string; installation_id: number; envelope: string; expires_at: number }>("SELECT * FROM github_tokens")
      .toArray()
  );

const connected = async (routes: Parameters<typeof mockUpstream>[0]) => {
  const ctx = await setup("cloud");
  const upstream = mockUpstream({ ...githubConnectRoutes(), ...routes });
  await connectGithub(ctx.caller, ctx.device.deviceId);
  const grant = async (repo?: string) =>
    vault().grant(ctx.caller, await signedGrant(ctx.device, ctx.userId, "github", undefined, repo));
  return { ...ctx, upstream, grant };
};

describe("github repository grants", () => {
  it("narrow the person's token to the one repository, so its work is theirs; their own token never leaves", async () => {
    const { upstream, grant } = await connected({
      [INSTALLATIONS]: () => json({ installations: [installation(11, "octo-org"), installation(12, "octocat")] }),
      [SCOPED]: () => minted("ghu_scoped_eleven")
    });
    const before = Date.now();
    const result = value(await grant("Octo-Org/app"));
    expect(result).toMatchObject({ provider: "github", accessToken: "ghu_scoped_eleven", account: "octocat", generation: 1 });
    expect(result.expiresAt).toBeGreaterThan(before + HOUR - 60_000);
    expect(JSON.stringify(result)).not.toContain(USER_TOKEN);

    const lookup = upstream.calls.find((call) => call.url === INSTALLATIONS)!;
    expect(bearer(lookup)).toBe(USER_TOKEN);
    const mint = upstream.calls.find((call) => call.url === SCOPED)!;
    expect(mint.init?.method).toBe("POST");
    expect(new Headers(mint.init?.headers).get("authorization")).toBe(BASIC);
    expect(JSON.parse(mint.body)).toEqual({ access_token: USER_TOKEN, target: "Octo-Org", repositories: ["app"] });
    expect(upstream.calls.some((call) => call.url.includes("/access_tokens"))).toBe(false);
  });

  it("reuse a sealed token until 15 minutes before it expires, re-checking access every time", async () => {
    let mints = 0;
    const { userId, upstream, grant } = await connected({
      [INSTALLATIONS]: () => json({ installations: [installation(21, "octocat", { account: { login: "octocat" } })] }),
      [SCOPED]: () => minted(`ghu_scoped_${++mints}`)
    });
    expect(value(await grant("octocat/one")).accessToken).toBe("ghu_scoped_1");
    expect(value(await grant("octocat/one")).accessToken).toBe("ghu_scoped_1");
    expect(mints).toBe(1);
    expect(upstream.count(INSTALLATIONS)).toBe(2);
    expect(value(await grant("octocat/two")).accessToken).toBe("ghu_scoped_2");
    expect(mints).toBe(2);
    const rows = await tokenRows(userId);
    expect(rows.map((r) => r.key).sort()).toEqual(["user:1:21:octocat/one:write", "user:1:21:octocat/two:write"]);
    expect(rows.every((r) => r.installation_id === 21 && !r.envelope.includes("ghu_scoped_"))).toBe(true);
    expect(rows.every((r) => r.login === "login:octocat")).toBe(true);

    await runInDurableObject(accountStub(env, userId, "github"), (_instance, state) => {
      state.storage.sql.exec("UPDATE github_tokens SET expires_at = ?", Date.now() + 10 * 60_000);
    });
    expect(value(await grant("octocat/one")).accessToken).toBe("ghu_scoped_3");
    expect(mints).toBe(3);
  });

  it("mint for the one repository asked for, read-only when the user can't push, nothing when they can't see it", async () => {
    let mints = 0;
    const { upstream, grant } = await connected({
      [INSTALLATIONS]: () => json({ installations: [installation(41, "octo-org")] }),
      [SCOPED]: () => minted(`ghu_scoped_${++mints}`),
      [`${API}/repos/octo-org/readable`]: () => json({ permissions: { pull: true, push: false } }),
      [`${API}/repos/octo-org/hidden`]: () => json({ message: "Not Found" }, 404)
    });
    value(await grant("octo-org/writable"));
    value(await grant("octo-org/readable"));
    const bodies = upstream.calls.filter((call) => call.url === SCOPED).map((call) => JSON.parse(call.body));
    expect(bodies[0]).toEqual({ access_token: USER_TOKEN, target: "octo-org", repositories: ["writable"] });
    expect(bodies[1]).toEqual({ access_token: USER_TOKEN, target: "octo-org", repositories: ["readable"], permissions: { contents: "read", metadata: "read", pull_requests: "read" } });
    expect(bearer(upstream.calls.find((call) => call.url === `${API}/repos/octo-org/readable`)!)).toBe(USER_TOKEN);

    const hidden = await grant("octo-org/hidden");
    expect(hidden).toMatchObject({ ok: false, error: "not_found" });
    expect(mints).toBe(2);
  });

  it("refuse an owner the App isn't installed on (or is suspended on), naming the install link", async () => {
    const { upstream, grant } = await connected({
      [INSTALLATIONS]: () =>
        json({ installations: [installation(31, "elsewhere"), installation(32, "acme", { suspended_at: "2026-09-01T00:00:00Z" })] })
    });
    for (const repo of ["octocat/app", "acme/app"]) {
      const result = await grant(repo);
      expect(result).toMatchObject({ ok: false, error: "not_found", status: 404 });
      expect(!result.ok && result.message).toContain("github_app_not_installed");
      expect(!result.ok && result.message).toContain("https://github.com/apps/pacific-test/installations/new");
    }
    expect(upstream.calls.some((call) => call.url === SCOPED)).toBe(false);
  });

  it("need a well-formed repository, checked before the device's ts is spent", async () => {
    const { userId, caller, device } = await connected({
      [INSTALLATIONS]: () => json({ installations: [] })
    });
    const ts = Date.now();
    const at = (repo?: string) => signedGrant(device, userId, "github", ts, repo);
    expect(await vault().grant(caller, await at())).toMatchObject({ ok: false, error: "bad_request" });
    for (const repo of ["octocat", "../x", "octocat/app/extra", "-bad/app"]) {
      expect(await vault().grant(caller, await at(repo))).toMatchObject({ ok: false, error: "bad_request" });
    }
    expect(await vault().grant(caller, await at("octocat/app"))).toMatchObject({ ok: false, error: "not_found" });
  });

  it("a 401 on the installation lookup means the user must reconnect", async () => {
    const { caller, grant } = await connected({
      [INSTALLATIONS]: () => json({ message: "Bad credentials" }, 401)
    });
    expect(await grant("octocat/app")).toMatchObject({ ok: false, error: "needs_reconnect", status: 409 });
    const status = value(await vault().status(caller));
    expect(status.connections.find((c) => c.provider === "github")?.status).toBe("needsReconnect");
  });

  it("an uninstalled App is not_found; rejected App credentials are ours and leave the user connected", async () => {
    let mintStatus = 404;
    const { caller, grant } = await connected({
      [INSTALLATIONS]: () => json({ installations: [installation(41, "octocat")] }),
      [SCOPED]: () => json({ message: "nope" }, mintStatus)
    });
    expect(await grant("octocat/app")).toMatchObject({ ok: false, error: "not_found" });
    mintStatus = 401;
    expect(await grant("octocat/app")).toMatchObject({ ok: false, error: "unavailable", status: 503 });
    mintStatus = 500;
    expect(await grant("octocat/app")).toMatchObject({ ok: false, error: "upstream", status: 502 });
    const status = value(await vault().status(caller));
    expect(status.connections.find((c) => c.provider === "github")?.status).toBe("connected");
  });

  it("disconnecting GitHub revokes the repository tokens and the user token", async () => {
    const { userId, caller, grant, upstream } = await connected({
      [INSTALLATIONS]: () => json({ installations: [installation(51, "octocat")] }),
      [SCOPED]: () => minted("ghu_scoped_51"),
      [`${API}/applications/Iv1.testclient/token`]: () => new Response(null, { status: 204 })
    });
    value(await grant("octocat/app"));
    expect(await tokenRows(userId)).toHaveLength(1);
    value(await vault().disconnect(caller, "github"));
    expect(await tokenRows(userId)).toHaveLength(0);
    const revokes = upstream.calls.filter((call) => call.url === `${API}/applications/Iv1.testclient/token`);
    expect(revokes.every((call) => call.init?.method === "DELETE")).toBe(true);
    expect(revokes.every((call) => new Headers(call.init?.headers).get("authorization") === BASIC)).toBe(true);
    expect(revokes.map((call) => JSON.parse(call.body).access_token).sort()).toEqual(["ghu_scoped_51", USER_TOKEN].sort());
  });

  it("status carries the App's install link", async () => {
    const { caller } = await setup();
    expect(value(await vault().status(caller)).githubInstallUrl).toBe(
      "https://github.com/apps/pacific-test/installations/new"
    );
  });

  it("adminGithubAppInfo and adminGithubBotToken strictly restrict access to first-party rika-labs installations", async () => {
    const upstream = mockUpstream({
      [`${API}/app/installations?per_page=100`]: () =>
        json([
          installation(701, "external-customer"),
          installation(702, "rika-labs")
        ]),
      [mintUrl(702)]: () => minted("ghs_rika-labs_only_token"),
      [`${API}/installation/repositories?per_page=100`]: () =>
        json({
          repositories: [
            { full_name: "rika-labs/pacific", default_branch: "main", private: true, pushed_at: "2026-12-01T00:00:00Z" }
          ]
        })
    });

    const info = value(await vault().adminGithubAppInfo());
    expect(info.configured).toBe(true);
    expect(info.installations.map((i) => i.target)).toEqual(["rika-labs"]);
    expect(info.installations[0]?.repos.map((r) => r.fullName)).toEqual(["rika-labs/pacific"]);
    // Never minted an installation token for the external customer installation!
    expect(upstream.count(mintUrl(701))).toBe(0);
    expect(upstream.count(mintUrl(702))).toBe(1);

    // Rejecting external customer repo/owner in adminGithubBotToken with 403 forbidden
    const blockedRepo = await vault().adminGithubBotToken({ repo: "external-customer/secret" });
    expect(blockedRepo).toMatchObject({ ok: false, error: "forbidden", status: 403 });
    const blockedOwner = await vault().adminGithubBotToken({ owner: "external-customer" });
    expect(blockedOwner).toMatchObject({ ok: false, error: "forbidden", status: 403 });
    expect(upstream.count(mintUrl(701))).toBe(0);

    // First-party rika-labs repo succeeds
    const allowed = value(await vault().adminGithubBotToken({ repo: "rika-labs/pacific" }));
    expect(allowed.owner).toBe("rika-labs");
    expect(allowed.token).toBe("ghs_rika-labs_only_token");
  });

  it("adminGithubBotToken allows an external repo only when ownerProofToken and expectedRepoId match", async () => {
    const upstream = mockUpstream({
      [`${API}/app/installations?per_page=100`]: () =>
        json([
          installation(701, "external-customer"),
          installation(703, "alice-gh")
        ]),
      [`${API}/repos/external-customer/secret`]: () =>
        json({ id: 8001, full_name: "external-customer/secret", owner: { login: "external-customer" }, permissions: { admin: false, push: false, pull: true } }),
      [`${API}/repos/alice-gh/my-app`]: () =>
        json({ id: 9001, full_name: "alice-gh/my-app", owner: { login: "alice-gh" }, permissions: { admin: true, push: true, pull: true } }),
      [`${API}/user`]: () => json({ login: "alice-gh" }),
      [mintUrl(703)]: () => minted("ghs_alice_scoped_token")
    });

    // Unowned external repo rejected even with ownerProofToken and expectedRepoId
    const denied = await vault().adminGithubBotToken({
      repo: "external-customer/secret",
      ownerProofToken: "ghu_alice_token",
      expectedRepoId: 8001
    });
    expect(denied).toMatchObject({ ok: false, error: "forbidden", status: 403 });
    expect(upstream.count(mintUrl(701))).toBe(0);

    // Owned external repo WITHOUT expectedRepoId is rejected (immutable ID binding required)
    const missingId = await vault().adminGithubBotToken({
      repo: "alice-gh/my-app",
      ownerProofToken: "ghu_alice_token",
      permissions: "read"
    });
    expect(missingId).toMatchObject({ ok: false, error: "forbidden", status: 403 });

    // Owned external repo with MISMATCHED expectedRepoId (e.g. replaced repo under same name) is rejected
    const wrongId = await vault().adminGithubBotToken({
      repo: "alice-gh/my-app",
      ownerProofToken: "ghu_alice_token",
      expectedRepoId: 9999,
      permissions: "read"
    });
    expect(wrongId).toMatchObject({ ok: false, error: "forbidden", status: 403 });
    expect(upstream.count(mintUrl(703))).toBe(0);

    // Owned external repo with matching expectedRepoId succeeds and scopes minted token via repository_ids
    const allowed = value(
      await vault().adminGithubBotToken({
        repo: "alice-gh/my-app",
        ownerProofToken: "ghu_alice_token",
        expectedRepoId: 9001,
        permissions: "read"
      })
    );
    expect(allowed.owner).toBe("alice-gh");
    expect(allowed.token).toBe("ghs_alice_scoped_token");
    const mintCall = upstream.calls.find((c) => c.url === mintUrl(703))!;
    expect(JSON.parse(mintCall.body)).toMatchObject({ repository_ids: [9001] });
  });
});
