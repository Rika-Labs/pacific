import { env, runInDurableObject, SELF } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { HANDOFF_SHA256_HEADER } from "../../src/cloud/handoff";
import { cloudAccountName } from "../../src/cloud/policy";
import {
  STALE_BUILDING_MS,
  buildFetchRepoCommand,
  buildRunSetupCommand,
  projectBakeryStub,
  projectSnapshotName,
  redactSecrets,
  SECRET_SCRUB_AND_VERIFY_COMMAND,
  type ProjectSnapshotRecord
} from "../../src/cloud/project-bakery";
import { verifyBoatWebhookSignature } from "../../src/cloud/providers/boat";
import type { Env } from "../../src/env";
import { encodeHlc, type Op } from "../../src/registry-core";
import { runnerOpRefusal } from "../../src/registry-runner";
import {
  REPO,
  boatControl,
  boatState,
  call,
  newUser,
  readySession,
  runnerToken,
  session,
  sessions,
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

const upsert = (kind: string, id: string, set: Op["set"], device: string): Op => ({
  kind,
  id,
  op: "upsert",
  set,
  hlc: encodeHlc(Date.now(), clock++, device)
});

const pushRegistry = async (orgId: string, bearer: string, ops: Op[], device = "mac-1") => {
  const reply = await call("POST", `/registry/${orgId}/push?device=${device}`, bearer, { batch: `b-${rand()}`, ops });
  expect(reply.status, await reply.clone().text()).toBe(200);
  return (await reply.json()) as { applied: number; rejected?: { kind: string; id: string; error: string }[] };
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

const decodeWrappedScript = (cmd: string): string => {
  const m = /printf %s '([A-Za-z0-9+/=]+)' \| base64 -d/.exec(cmd);
  return m ? atob(m[1]!) : cmd;
};

describe("R1-Edge regressions: ProjectBakery isolation, SSRF, Vault token, fencing & scrubbing", () => {
  it("isolates ProjectBakery per (orgId, userId) so User A cannot see or poison User B's snapshots", async () => {
    const orgId = `org-iso-${rand()}`;
    const userA: TestUser = { userId: `ua-${rand()}`, orgId };
    const userB: TestUser = { userId: `ub-${rand()}`, orgId };
    const repo = { fullName: "acme/shared-name", cloneUrl: "https://github.com/acme/shared-name.git", defaultBranch: "main" };

    const snapNameA = await projectSnapshotName(orgId, userA.userId, repo.fullName, repo.defaultBranch);
    const snapNameB = await projectSnapshotName(orgId, userB.userId, repo.fullName, repo.defaultBranch);
    expect(snapNameA).not.toBe(snapNameB);

    const resA = await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(userA), { repo });
    expect(resA.status).toBe(200);
    const bakeryA = projectBakeryStub(typedEnv(), orgId, userA.userId)!;
    const bakeryB = projectBakeryStub(typedEnv(), orgId, userB.userId)!;

    await expect
      .poll(async () => (await bakeryA.latest(repo.fullName, repo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");
    expect(await bakeryB.latest(repo.fullName, repo.defaultBranch)).toBeUndefined();
    const listB = (await (await call("GET", `/cloud/${orgId}/snapshots`, userBearer(userB))).json()) as {
      snapshots: ProjectSnapshotRecord[];
    };
    expect(listB.snapshots).toHaveLength(0);
  });

  it("blocks SSRF/non-GitHub cloneUrls on /snapshots/rebuild and forces session-derived repo on runner /snapshots/notify", async () => {
    const u = newUser("r1-ssrf");
    const user = userBearer(u);

    for (const badUrl of [
      "https://localhost/acme/app.git",
      "https://127.0.0.1/acme/app.git",
      "https://169.254.169.254/latest/meta-data",
      "https://10.0.0.5/acme/app.git",
      "https://2130706433/acme/app.git",
      "https://[::1]/acme/app.git",
      "https://evil.example/acme/app.git"
    ]) {
      const res = await call("POST", `/cloud/${u.orgId}/snapshots/rebuild`, user, {
        repo: { fullName: "acme/app", cloneUrl: badUrl, defaultBranch: "main" }
      });
      expect(res.status, badUrl).toBe(400);
    }

    const s = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, s.deviceId, s.key)}`;

    // Runner trying to notify a different repo -> 403
    const wrongRepo = await call("POST", `/cloud/${u.orgId}/snapshots/notify`, runner, {
      repo: { fullName: "evil/poison", cloneUrl: "https://github.com/evil/poison.git" },
      machine: "xlarge",
      cloneToken: "ghp_evil"
    });
    expect(wrongRepo.status).toBe(403);

    // Runner notifying its own repo with tampered cloneUrl/machine/cloneToken succeeds using session-derived repo & default machine
    const okNotify = await call("POST", `/cloud/${u.orgId}/snapshots/notify`, runner, {
      repo: { fullName: REPO.fullName, cloneUrl: "https://evil.example/override.git", defaultBranch: "evil-branch" },
      branch: "evil-branch",
      machine: "xlarge",
      cloneToken: "ghp_attacker_token"
    });
    expect(okNotify.status, await okNotify.clone().text()).toBe(200);
    const body = (await okNotify.json()) as { snapshot: ProjectSnapshotRecord; started: boolean };
    expect(body.started).toBe(true);
    expect(body.snapshot.repoFullName).toBe(REPO.fullName);
    expect(body.snapshot.baseBranch).toBe(REPO.defaultBranch);

    const bakery = projectBakeryStub(typedEnv(), u.orgId, u.userId)!;
    await expect
      .poll(async () => (await bakery.latest(REPO.fullName, REPO.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");
  });

  it("hardens buildFetchRepoCommand and buildRunSetupCommand (separate steps, safe PATH quoting, PGID kill, executable check) and scrub/redaction", () => {
    const fetchCmd = buildFetchRepoCommand({
      cloneUrl: "https://github.com/acme/app.git",
      baseBranch: "main",
      repoDir: "app",
      cloneToken: "ghs_test_token_abc"
    });
    const fetchScript = decodeWrappedScript(fetchCmd);
    expect(fetchScript).toContain("cleanup_tok\nunset GIT_ASKPASS");
    expect(fetchScript).not.toContain(".agents/setup");
    expect(fetchScript).not.toContain("PACIFIC_CLOUD_PREWARM=1");

    const setupCmd = buildRunSetupCommand({ repoDir: "app" });
    const setupScript = decodeWrappedScript(setupCmd);
    expect(setupScript).not.toContain("ghs_test_token_abc");
    expect(setupScript).not.toContain("GIT_ASKPASS");
    expect(setupScript).toContain('if [ -x ".agents/setup" ]');
    expect(setupScript).toContain("kill -TERM -\"$pgid\"");
    expect(setupScript).toContain("kill -KILL -\"$pgid\"");
    expect(setupScript).not.toContain("pkill -P $$");
    expect(setupScript).toContain("case \"$d\" in /*) ;; *) continue ;; esac");
    expect(setupScript).toContain("case \"$d\" in *[!A-Za-z0-9._/@+-]*) continue ;; esac");
    expect(setupScript).toContain("export PATH='%s'");
    expect(setupScript).toContain("PACIFIC_SETUP_WARNING=");

    // Expanded secret scrub targets and git config check
    for (const target of [
      ".pacific/cloud-session.json",
      ".pacific/docs.sqlite*",
      ".pacific/logs/setup.log",
      ".config/gh/hosts.yml",
      ".ssh/*",
      ".aws/credentials",
      ".npmrc",
      ".pypirc",
      ".docker/config.json",
      ".claude/.credentials.json",
      ".codex/auth.json",
      "/tmp/.pacific-*",
      "/var/tmp/*token*",
      "git config --global --list",
      "x-access-token|ghs_|ghp_"
    ]) {
      expect(SECRET_SCRUB_AND_VERIFY_COMMAND).toContain(target);
    }

    // Secret redaction
    expect(redactSecrets("err ghp_secret123 sk-abcXYZ_99 Bearer tok.en/123")).toBe(
      "err [REDACTED_GH_TOKEN] [REDACTED_KEY] Bearer [REDACTED]"
    );
  });

  it("fences buildGen updates and unsticks stale building rows older than 45 minutes", async () => {
    const orgId = `org-fence-${rand()}`;
    const u: TestUser = { userId: `u-fence-${rand()}`, orgId };
    const repo = { fullName: "acme/fence-app", cloneUrl: "https://github.com/acme/fence-app.git", defaultBranch: "main" };
    const bakery = projectBakeryStub(typedEnv(), orgId, u.userId)!;

    await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo });
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");
    const g1 = (await bakery.latest(repo.fullName, repo.defaultBranch))!;
    expect(g1.buildGen).toBe(1);
    expect(g1.snapshotName.endsWith("-g1")).toBe(true);

    // Stale completion for buildGen 0 is ignored
    const staleOk = await bakery.wfBuildSucceeded(repo.fullName, repo.defaultBranch, 0, {
      snapshotName: "stale-snap-g0",
      bakedSha: "0000000",
      builtAt: Date.now()
    });
    expect(staleOk.applied).toBe(false);
    expect((await bakery.latest(repo.fullName, repo.defaultBranch))?.snapshotName).toBe(g1.snapshotName);

    const staleFail = await bakery.wfBuildFailed(repo.fullName, repo.defaultBranch, 0, { error: "stale err" });
    expect(staleFail).toBe(false);
    expect((await bakery.latest(repo.fullName, repo.defaultBranch))?.lastError).toBeUndefined();

    // Mark row as stuck building > 45m ago and verify non-forced requestBuild unsticks it!
    await runInDurableObject(bakery, async (_inst, state) => {
      state.storage.sql.exec(
        "UPDATE snapshots SET status = 'building', last_build_attempt_at = ? WHERE repo_full_name = ? AND base_branch = ?",
        Date.now() - STALE_BUILDING_MS - 60_000,
        repo.fullName,
        repo.defaultBranch
      );
    });
    const unstuck = await bakery.requestBuild({
      orgId,
      userId: u.userId,
      repoFullName: repo.fullName,
      cloneUrl: repo.cloneUrl,
      baseBranch: repo.defaultBranch,
      force: false
    });
    expect(unstuck.ok).toBe(true);
    if (unstuck.ok) expect(unstuck.value.started).toBe(true);
  });
});

describe("R1-Edge regressions: Boat webhook hardening & out-of-order safety", () => {
  it("validates webhook header/body event match, timestamp format, and ignores stale sandbox.archived", async () => {
    const u = newUser("r1-wh");
    const s = await readySession(u);
    const nowSec = Math.floor(Date.now() / 1000);

    // Reject non-digit timestamps in signature verifier
    const validForFloat = await signBoatWebhook("boat_whsec_test", "d1", `${nowSec}.5`, "{}");
    expect(await verifyBoatWebhookSignature("boat_whsec_test", "d1", `${nowSec}.5`, "{}", validForFloat)).toBe(false);
    expect(await verifyBoatWebhookSignature("boat_whsec_test", "d1", ` ${nowSec}`, "{}", validForFloat)).toBe(false);

    // Reject mismatched X-Ascii-Event vs payload.type with 400
    const mismatchBody = JSON.stringify({
      id: `evt_mm_${rand()}`,
      type: "sandbox.degraded",
      data: { sandbox: { id: s.sandboxId } }
    });
    const mmSig = await signBoatWebhook("boat_whsec_test", "evt_mm", String(nowSec), mismatchBody);
    const mismatch = await SELF.fetch("https://edge.test/webhooks/boat", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-ascii-event": "sandbox.archived",
        "x-ascii-delivery": "evt_mm",
        "x-ascii-timestamp": String(nowSec),
        "x-ascii-signature": mmSig
      },
      body: mismatchBody
    });
    expect(mismatch.status).toBe(400);

    // Out-of-order sandbox.archived from before awakeSince is ignored
    const staleArchiveBody = JSON.stringify({
      id: `evt_old_${rand()}`,
      type: "sandbox.archived",
      createdAt: new Date(Date.now() - 60_000).toISOString(),
      data: { sandbox: { id: s.sandboxId } }
    });
    const oldDel = `evt_old_${rand()}`;
    const oldSig = await signBoatWebhook("boat_whsec_test", oldDel, String(nowSec), staleArchiveBody);
    const staleRes = await SELF.fetch("https://edge.test/webhooks/boat", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-ascii-event": "sandbox.archived",
        "x-ascii-delivery": oldDel,
        "x-ascii-timestamp": String(nowSec),
        "x-ascii-signature": oldSig
      },
      body: staleArchiveBody
    });
    expect(staleRes.status).toBe(200);
    expect(await staleRes.json()).toEqual({ received: true, handled: false });
    expect((await session(u, s.chatId))?.state).toBe("ready");

    // Current sandbox.archived resets runtime fields completely
    await runInDurableObject(accountStub(u), async (inst, state) => {
      const rec = (await state.storage.get<Record<string, unknown>>(`session:${s.chatId}`))!;
      rec.activeRuns = 2;
      rec.clients = 3;
      rec.backgroundRuns = 1;
      rec.waitingRuns = 1;
      rec.beatEveryMs = 5000;
      rec.awaitingOnline = true;
      await state.storage.put(`session:${s.chatId}`, rec);
      const cached = (inst as unknown as { sessions: Map<string, Record<string, unknown>> }).sessions.get(s.chatId);
      if (cached) Object.assign(cached, { activeRuns: 2, clients: 3, backgroundRuns: 1, waitingRuns: 1, beatEveryMs: 5000, awaitingOnline: true });
    });

    const freshDel = `evt_fresh_${rand()}`;
    const freshBody = JSON.stringify({
      id: freshDel,
      type: "sandbox.archived",
      createdAt: new Date(Date.now() + 1000).toISOString(),
      data: { sandbox: { id: s.sandboxId } }
    });
    const freshSig = await signBoatWebhook("boat_whsec_test", freshDel, String(nowSec), freshBody);
    const freshRes = await SELF.fetch("https://edge.test/webhooks/boat", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-ascii-event": "sandbox.archived",
        "x-ascii-delivery": freshDel,
        "x-ascii-timestamp": String(nowSec),
        "x-ascii-signature": freshSig
      },
      body: freshBody
    });
    expect(freshRes.status).toBe(200);
    expect((await session(u, s.chatId))?.state).toBe("sleeping");

    const after = await runInDurableObject(accountStub(u), async (_inst, state) =>
      state.storage.get<Record<string, unknown>>(`session:${s.chatId}`)
    );
    expect(after?.activeRuns).toBe(0);
    expect(after?.clients).toBe(0);
    expect(after?.backgroundRuns).toBe(0);
    expect(after?.waitingRuns).toBe(0);
    expect(after?.beatEveryMs).toBeUndefined();
    expect(after?.awaitingOnline).toBe(false);
  });
});

describe("R1-Edge regressions: Handoff write-once, uncached auth, move-host & parentChatId", () => {
  it("enforces write-once PUT (409 on different SHA), uncached runner epoch check, move-host branch:null & child revocation", async () => {
    const u = newUser("r1-hf");
    const user = userBearer(u);
    const main = await readySession(u);
    const mac = `mac-${rand()}`;
    const otherChat = `other-${rand()}`;
    const childChat = `child-${rand()}`;
    await pushRegistry(
      u.orgId,
      user,
      [
        upsert("devices", mac, { name: "Mac" }, mac),
        upsert("chats", main.chatId, { deviceId: main.deviceId, spaceId: main.spaceId, branch: "feat/a", title: "main" }, mac),
        upsert("chats", childChat, { deviceId: main.deviceId, spaceId: main.spaceId, parentChatId: main.chatId, title: "child" }, mac),
        upsert("chats", otherChat, { deviceId: mac, spaceId: main.spaceId, title: "other" }, mac)
      ],
      mac
    );

    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    const bytesA = new TextEncoder().encode("bundle-A");
    const bytesB = new TextEncoder().encode("bundle-B");

    // Cross-org handoff denied for runner
    expect((await rawCall("GET", `/handoff/other-org/${main.chatId}/1`, runner)).status).toBe(403);

    // Runner GET on unrelated chat denied even under reach: "devices"!
    expect((await rawCall("GET", `/handoff/${u.orgId}/${otherChat}/1`, runner)).status).toBe(403);

    // Runner PUT with wrong epoch (epoch 5 when currentEpoch is 0) denied 403!
    expect((await rawCall("PUT", `/handoff/${u.orgId}/${main.chatId}/5`, runner, bytesA)).status).toBe(403);

    // Runner PUT with exact next epoch (0 + 1 = 1) succeeds
    const shaA = await sha256Hex(bytesA);
    expect(
      (await rawCall("PUT", `/handoff/${u.orgId}/${main.chatId}/1`, runner, bytesA, { [HANDOFF_SHA256_HEADER]: shaA })).status
    ).toBe(200);

    // Re-PUT with identical SHA-256 is idempotent 200
    expect(
      (await rawCall("PUT", `/handoff/${u.orgId}/${main.chatId}/1`, runner, bytesA, { [HANDOFF_SHA256_HEADER]: shaA })).status
    ).toBe(200);

    // Re-PUT with different content returns 409 handoff_exists
    const conflict = await rawCall("PUT", `/handoff/${u.orgId}/${main.chatId}/1`, runner, bytesB, {
      [HANDOFF_SHA256_HEADER]: await sha256Hex(bytesB)
    });
    expect(conflict.status).toBe(409);
    expect(await conflict.json()).toMatchObject({ error: "handoff_exists" });

    // move-host rejects unknown non-cloud destination device
    const badDest = await call("POST", `/registry/${u.orgId}/move-host`, user, {
      chatId: main.chatId,
      fromDeviceId: main.deviceId,
      toDeviceId: "ghost-laptop-999",
      expectedEpoch: 0
    });
    expect(badDest.status).toBe(400);

    // move-host accepts branch: null (detached HEAD) and revokes childChat too
    const moved = await call("POST", `/registry/${u.orgId}/move-host`, user, {
      chatId: main.chatId,
      fromDeviceId: main.deviceId,
      toDeviceId: mac,
      expectedEpoch: 0,
      branch: null
    });
    expect(moved.status, await moved.clone().text()).toBe(200);
    const rows = ((await (await call("GET", `/registry/${u.orgId}/rows`, user)).json()) as {
      rows: { kind: string; id: string; fields: Record<string, unknown> }[];
    }).rows;
    expect("branch" in rows.find((r) => r.kind === "chats" && r.id === main.chatId)!.fields).toBe(false);

    // Moved runner cannot access childChat handoff or chat2 anymore
    expect((await call("GET", `/chat2/${childChat}/stats`, runner)).status).toBe(403);

    // runnerOpRefusal blocks parentChatId mutation on rows hosted by another device
    const otherRow = {
      kind: "chats",
      id: "c-other",
      seq: 1,
      deleted: false,
      fields: { deviceId: mac, title: "other" },
      clocks: { deviceId: encodeHlc(Date.now(), 0, mac), title: encodeHlc(Date.now(), 0, mac) }
    };
    expect(
      runnerOpRefusal(
        main.deviceId,
        otherRow,
        { kind: "chats", id: "c-other", op: "update", set: { parentChatId: main.chatId }, hlc: encodeHlc(Date.now(), 1, main.deviceId) },
        "devices"
      )
    ).toBe("runners cannot modify parentChatId");

    await rawCall("DELETE", `/handoff/${u.orgId}/${main.chatId}/1`, user);
  });
});

describe("R1-Edge regressions: hostPort safety, sharedSandbox lifecycle & fork scrubbing", () => {
  it("rejects reserved Boat ports and runner privileged ports <1024", async () => {
    const u = newUser("r1-hp");
    const s = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, s.deviceId, s.key)}`;

    for (const reserved of [22, 6080, 8090, 8911, 47984, 48010]) {
      const res = await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/host-port`, userBearer(u), { port: reserved });
      expect(res.status, String(reserved)).toBe(400);
    }
    const privRunner = await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/host-port`, runner, { port: 443 });
    expect(privRunner.status).toBe(403);
  });

  it("derives shared child state from parent and cascade-deletes shared children when parent is deleted", async () => {
    const u = newUser("r1-sh");
    const main = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    const childId = `sh-child-${rand()}`;

    const created = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: childId,
      parentChatId: main.chatId,
      placement: "shared",
      config: { harness: "claude-code" }
    });
    expect(created.status).toBe(200);

    // Put parent to sleep -> shared child dynamically reflects sleeping state
    expect((await call("POST", `/cloud/${u.orgId}/sessions/${main.chatId}/sleep`, userBearer(u), {})).status).toBe(200);
    await waitForSession(u, main.chatId, "sleeping");
    expect((await session(u, childId))?.state).toBe("sleeping");

    // Delete parent -> shared child is cascade-deleted too
    expect((await call("DELETE", `/cloud/${u.orgId}/sessions/${main.chatId}`, userBearer(u))).status).toBe(200);
    await expect
      .poll(async () => (await sessions(u)).some((x) => x.chatId === childId), { timeout: 15_000, interval: 50 })
      .toBe(false);
  });

  it("scrubs forked child identity before install-engine and uses distinct -fork idempotency key", async () => {
    const u = newUser("r1-fork");
    const main = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    const forkedChild = `fk-child-${rand()}`;

    const res = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: forkedChild,
      parentChatId: main.chatId,
      placement: "fresh",
      config: { harness: "codex" }
    });
    expect(res.status).toBe(200);
    const child = (await res.json()) as SessionView;

    await expect
      .poll(
        async () => {
          const st = await boatState();
          const forkCall = st.calls.find(
            (c) => c.method === "POST" && c.path === `/sandboxes/${main.sandboxId}/fork`
          );
          if (!forkCall) return false;
          const childSandbox = st.sandboxes.find((sb) =>
            st.calls.some(
              (c) =>
                c.sandboxId === sb.id &&
                c.path.endsWith("/commands") &&
                String(c.body?.command ?? "").includes(`.${child.deviceId}.`)
            )
          );
          if (!childSandbox) return false;
          expect(Object.keys(childSandbox.env ?? {})).toEqual(["PACIFIC_FORK_PENDING_SCRUB"]);
          expect(childSandbox.env?.PACIFIC_FORK_PENDING_SCRUB).toMatch(new RegExp(`^${child.deviceId}-g\\d+$`));
          const cmds = st.calls
            .filter((c) => c.sandboxId === childSandbox.id && c.path.endsWith("/commands"))
            .map((c) => String(c.body?.command ?? ""));
          const scrubIdx = cmds.findIndex((c) => c.includes("handoff-applied") && c.includes("docs.sqlite*"));
          const installIdx = cmds.findIndex((c) => c.includes("PACIFIC_RUNNER_ENROLL="));
          return scrubIdx >= 0 && installIdx > scrubIdx;
        },
        { timeout: 15_000, interval: 50 }
      )
      .toBe(true);
    expect(child.deviceId).not.toBe(main.deviceId);
  });
});
