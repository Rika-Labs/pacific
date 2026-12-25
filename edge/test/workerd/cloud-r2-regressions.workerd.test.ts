import { env, runInDurableObject, SELF } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { cloudIndexStub } from "../../src/cloud/cloud-index";
import { CLOUD_BOOT_UNIT, isSnapshotRepoUrl } from "../../src/cloud/install-script";
import { cloudAccountName } from "../../src/cloud/policy";
import {
  RETIRED_SNAPSHOT_GRACE_MS,
  SECRET_SCRUB_AND_VERIFY_COMMAND,
  UNUSED_SNAPSHOT_GC_MS,
  buildFetchRepoCommand,
  buildRunSetupCommand,
  projectBakeryStub,
  redactSecrets,
  validateSnapshotRepo,
  type ProjectSnapshotRecord
} from "../../src/cloud/project-bakery";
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
  type SessionView,
  type TestUser
} from "./cloud-helpers";

const typedEnv = () => env as unknown as Env;
const rand = () => crypto.randomUUID().slice(0, 8);
let clock = 0;

const accountStub = (u: TestUser) =>
  typedEnv().CLOUD_ACCOUNTS!.get(typedEnv().CLOUD_ACCOUNTS!.idFromName(cloudAccountName(u.orgId, u.userId)));

const registryStub = (u: TestUser) =>
  typedEnv().REGISTRY_ROOMS!.get(typedEnv().REGISTRY_ROOMS!.idFromName(`reg1/${u.orgId}/${u.userId}`));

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

describe("R2-Edge: ProjectBakery cloneToken isolation, scrubbing & redaction", () => {
  it("strips inherited git config, uses GIT_CONFIG_NOSYSTEM/GLOBAL/ATTR_NOSYSTEM & safe -c flags, mktemp & shred", () => {
    const cmd = buildFetchRepoCommand({
      cloneUrl: "https://github.com/acme/app.git",
      baseBranch: "main",
      repoDir: "app",
      cloneToken: "ghs_secret_r2_tok"
    });
    const script = decodeWrappedScript(cmd);
    expect(script).toContain('rm -rf "$HOME/.gitconfig" "$HOME/.config/git"');
    expect(script).toContain("GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_ATTR_NOSYSTEM=1 git");
    expect(script).toContain("-c core.hooksPath=/dev/null");
    expect(script).toContain("-c core.fsmonitor=false");
    expect(script).toContain("-c core.sshCommand=/bin/false");
    expect(script).toContain("-c protocol.ext.allow=never");
    expect(script).toContain("-c credential.helper=");
    expect(script).toContain("-c http.extraHeader=");
    expect(script).toContain("mktemp /tmp/.pacific-clone-token-XXXXXX");
    expect(script).toContain("mktemp /tmp/.pacific-askpass-XXXXXX");
    expect(script).not.toContain("/tmp/.pacific-clone-token-$$");
    expect(script).not.toContain("/tmp/.pacific-askpass-$$");
    expect(script).toContain('chmod 600 "$tok_file"');
    expect(script).toContain("shred -u");
    expect(script).toContain("rm -f");
    expect(cmd).toContain("trap 'rm -f \"$f\"' EXIT");
    const setupScript = decodeWrappedScript(buildRunSetupCommand({ repoDir: "app" }));
    expect(setupScript).not.toContain("ghs_secret_r2_tok");
    expect(setupScript).not.toContain("GIT_ASKPASS");
  });

  it("expands SECRET_SCRUB_AND_VERIFY_COMMAND targets, recursive .git/config scan, and redactSecrets patterns", () => {
    for (const target of [
      "$HOME/.pacific/cloud",
      '"$HOME"/.pacific/logs/*',
      "$HOME/.gitconfig",
      '"$HOME"/.config/git/*',
      "$HOME/.config/gcloud",
      "$HOME/.azure",
      "$HOME/.kube/config",
      "$HOME/.gnupg",
      "$HOME/.claude.json",
      "$HOME/.bash_history",
      "$HOME/.zsh_history",
      "$HOME/.local/share/keyrings",
      "find \"$HOME\" -name config -path '*/.git/config'",
      "git config --file \"$cfg\" --list",
      "grep -Eiq",
      "credential\\..*helper",
      "include\\.",
      "includeIf\\.",
      "filter\\.",
      "alias\\.",
      "gitProxy",
      "http\\..*proxy",
      "sslVerify",
      "askPass",
      "diff\\.external"
    ]) {
      expect(SECRET_SCRUB_AND_VERIFY_COMMAND).toContain(target);
    }
    expect(SECRET_SCRUB_AND_VERIFY_COMMAND).not.toContain("-maxdepth 4");

    const input =
      "pat=github_pat_11ABCDEF_xyz x-access-token:tok123@github.com Basic dXNlcjpwYXNzMTIzNDU= aws=AKIAIOSFODNN7EXAMPLE gcp=AIzaSyA12345678901234567890123456789012 raw=custom_literal_tok";
    const redacted = redactSecrets(input, "custom_literal_tok");
    expect(redacted).not.toContain("github_pat_11ABCDEF_xyz");
    expect(redacted).not.toContain("tok123");
    expect(redacted).not.toContain("dXNlcjpwYXNzMTIzNDU=");
    expect(redacted).not.toContain("AKIAIOSFODNN7EXAMPLE");
    expect(redacted).not.toContain("AIzaSyA12345678901234567890123456789012");
    expect(redacted).not.toContain("custom_literal_tok");
    expect(redacted).toContain("[REDACTED_TOKEN]");
  });
});

describe("R2-Edge: strict repoFullName <-> cloneUrl matching & .git segment rejection", () => {
  it("rejects .git segments (case-insensitive) and mismatched cloneUrl on rebuild", async () => {
    expect(isSnapshotRepoUrl("https://github.com/acme/.GIT")).toBe(false);
    expect(isSnapshotRepoUrl("https://github.com/.git/app.git")).toBe(false);
    expect(validateSnapshotRepo("acme/.GIT", "https://github.com/acme/.git")).toBeDefined();
    expect(validateSnapshotRepo(".git/app", "https://github.com/.git/app.git")).toBeDefined();
    expect(validateSnapshotRepo("acme/app", "https://github.com/other/app.git")).toBeDefined();
    expect(validateSnapshotRepo("Acme/App", "https://github.com/acme/app.git")).toBeUndefined();
    expect(validateSnapshotRepo("acme/app", "https://github.com/acme/app")).toBeUndefined();

    const u = newUser("r2-repo");
    const user = userBearer(u);
    const mismatch = await call("POST", `/cloud/${u.orgId}/snapshots/rebuild`, user, {
      repo: { fullName: "acme/app", cloneUrl: "https://github.com/evil/other.git", defaultBranch: "main" }
    });
    expect(mismatch.status).toBe(400);

    const dotGit = await call("POST", `/cloud/${u.orgId}/snapshots/rebuild`, user, {
      repo: { fullName: "acme/.GIT", cloneUrl: "https://github.com/acme/.git", defaultBranch: "main" }
    });
    expect(dotGit.status).toBe(400);

    // Omitting cloneUrl canonicalizes to https://github.com/<repoFullName>.git
    const omitted = await call("POST", `/cloud/${u.orgId}/snapshots/rebuild`, user, {
      repo: { fullName: "acme/canonical-app", defaultBranch: "main" }
    });
    expect(omitted.status, await omitted.clone().text()).toBe(200);
    const body = (await omitted.json()) as { snapshot: ProjectSnapshotRecord; started: boolean };
    expect(body.started).toBe(true);
    expect(body.snapshot.repoFullName).toBe("acme/canonical-app");
  });
});

describe("R2-Edge: ProjectBakery claim during rebuild, retired_snapshots grace & gcUnused TOCTOU", () => {
  it("keeps serving previous ready snapshot while status is building, retires previousSnapshotName with 15m grace, and guards gcUnused", async () => {
    const orgId = `org-r2-bk-${rand()}`;
    const u: TestUser = { userId: `u-r2-bk-${rand()}`, orgId };
    const repo = { fullName: "acme/bk-app", cloneUrl: "https://github.com/acme/bk-app.git", defaultBranch: "main" };
    const bakery = projectBakeryStub(typedEnv(), orgId, u.userId)!;

    await call("POST", `/cloud/${orgId}/snapshots/rebuild`, userBearer(u), { repo });
    await expect
      .poll(async () => (await bakery.latest(repo.fullName, repo.defaultBranch))?.status, { timeout: 15_000, interval: 50 })
      .toBe("ready");
    const g1 = (await bakery.latest(repo.fullName, repo.defaultBranch))!;

    // Flip to 'building' while retaining snapshot_name & baked_sha -> claimForProvision STILL returns g1!
    await runInDurableObject(bakery, async (_inst, state) => {
      state.storage.sql.exec(
        "UPDATE snapshots SET status = 'building', build_gen = ?, last_build_attempt_at = ? WHERE repo_full_name = ? AND base_branch = ?",
        g1.buildGen + 1,
        Date.now(),
        repo.fullName,
        repo.defaultBranch
      );
    });
    const claimed = await bakery.claimForProvision(repo.fullName, repo.defaultBranch);
    expect(claimed?.snapshotName).toBe(g1.snapshotName);
    expect(claimed?.bakedSha).toBe(g1.bakedSha);
    expect(claimed?.status).toBe("building");

    // Promote gen+1 -> g1 is retired with 15m grace window (NOT deleted immediately)
    const now = Date.now();
    const g2Name = `${g1.snapshotName.replace(/-g\d+$/, "")}-g${g1.buildGen + 1}`;
    const promoted = await bakery.wfBuildSucceeded(repo.fullName, repo.defaultBranch, g1.buildGen + 1, {
      snapshotName: g2Name,
      bakedSha: "bbbbbbb",
      builtAt: now
    });
    expect(promoted.applied).toBe(true);
    expect(promoted.previousSnapshotName).toBe(g1.snapshotName);

    const retiredRows = await runInDurableObject(bakery, async (_inst, state) => [
      ...state.storage.sql.exec("SELECT snapshot_name, delete_after FROM retired_snapshots WHERE snapshot_name = ?", g1.snapshotName)
    ]);
    expect(retiredRows).toHaveLength(1);
    expect(Number(retiredRows[0]!.delete_after)).toBe(now + RETIRED_SNAPSHOT_GRACE_MS);

    // Before grace expires, gcUnused leaves retired snapshot intact
    const deletedEarly = await bakery.gcUnused(now + RETIRED_SNAPSHOT_GRACE_MS - 1_000, UNUSED_SNAPSHOT_GC_MS);
    expect(deletedEarly).not.toContain(g1.snapshotName);

    // After grace expires, gcUnused deletes retired snapshot
    const deletedAfter = await bakery.gcUnused(now + RETIRED_SNAPSHOT_GRACE_MS + 1_000, UNUSED_SNAPSHOT_GC_MS);
    expect(deletedAfter).toContain(g1.snapshotName);
  });
});

describe("R2-Edge: parentChatId protection, delegatesTo epoch admission & child move-back cleanup", () => {
  it("blocks runners from setting parentChatId even on create, caches epoch on delegatesTo, and clears child moved keys on move-back", async () => {
    const nowHlc = encodeHlc(Date.now(), 1, "cloud-1");
    expect(
      runnerOpRefusal(
        "cloud-1",
        undefined,
        { kind: "chats", id: "c-new", op: "upsert", set: { deviceId: "cloud-1", parentChatId: "p1" }, hlc: nowHlc },
        "devices"
      )
    ).toBe("runners cannot modify parentChatId");

    const u = newUser("r2-rm");
    const user = userBearer(u);
    const main = await readySession(u);
    const mac = `mac-${rand()}`;
    const childChat = `child-${rand()}`;
    const childCloud = `cloud-del-${rand()}`;

    await pushRegistry(
      u.orgId,
      user,
      [
        upsert("devices", mac, { name: "Mac" }, mac),
        upsert("devices", childCloud, { name: "Child Cloud" }, mac),
        upsert("chats", main.chatId, { deviceId: main.deviceId, spaceId: main.spaceId, title: "main" }, mac),
        upsert("chats", childChat, { deviceId: childCloud, spaceId: main.spaceId, parentChatId: main.chatId, title: "child" }, mac)
      ],
      mac
    );

    // delegatesTo admission returns epoch and tracks runner_rooms
    const room = registryStub(u);
    const admitRes = await room.fetch(
      new Request(`https://registry/runner-admit?device=${main.deviceId}&target=${childCloud}`, {
        headers: { "x-pacific-auth-user": u.userId }
      })
    );
    expect(admitRes.status).toBe(200);
    const admitBody = (await admitRes.json()) as { ok: boolean; epoch?: number };
    expect(admitBody.ok).toBe(true);
    expect(typeof admitBody.epoch).toBe("number");
    const trackedRooms = await runInDurableObject(room, async (inst) => [
      ...(inst as unknown as { sql: { exec: (q: string, ...a: unknown[]) => Iterable<Record<string, unknown>> } }).sql.exec(
        "SELECT room FROM runner_rooms WHERE device = ? AND room = ?",
        main.deviceId,
        `device:${childCloud}`
      )
    ]);
    expect(trackedRooms).toHaveLength(1);

    // Move main away from main.deviceId to mac -> marks both main & child moved
    const away = await call("POST", `/registry/${u.orgId}/move-host`, user, {
      chatId: main.chatId,
      fromDeviceId: main.deviceId,
      toDeviceId: mac,
      expectedEpoch: 0
    });
    expect(away.status).toBe(200);

    // Move main back to main.deviceId -> clears runnerMoved for main AND childChat and pending runner_rooms
    const back = await call("POST", `/registry/${u.orgId}/move-host`, user, {
      chatId: main.chatId,
      fromDeviceId: mac,
      toDeviceId: main.deviceId,
      expectedEpoch: 1
    });
    expect(back.status).toBe(200);

    const movedKeys = await runInDurableObject(room, async (_inst, state) => [
      ...state.storage.sql.exec(
        "SELECT key FROM meta WHERE key IN (?, ?)",
        `runnerMoved:${main.deviceId}:${main.chatId}`,
        `runnerMoved:${main.deviceId}:${childChat}`
      )
    ]);
    expect(movedKeys).toHaveLength(0);
    const pendingRooms = await runInDurableObject(room, async (_inst, state) => [
      ...state.storage.sql.exec(
        "SELECT room FROM runner_rooms WHERE device = ? AND room IN (?, ?)",
        main.deviceId,
        `chat:${main.chatId}`,
        `chat:${childChat}`
      )
    ]);
    expect(pendingRooms).toHaveLength(0);
  });
});

describe("R2-Edge: webhook strictness, atomic claim & out-of-order guards", () => {
  it("requires payload type (no X-Ascii-Event fallback), claims atomically, releases on failure, and verifies archived without createdAt", async () => {
    const u = newUser("r2-wh");
    const s = await readySession(u);
    const nowSec = Math.floor(Date.now() / 1000);

    // Missing payload.type -> 400 even when X-Ascii-Event header is set
    const missingTypeBody = JSON.stringify({ data: { sandbox: { id: s.sandboxId } } });
    const missingTypeDel = `evt_mt_${rand()}`;
    const missingTypeSig = await signBoatWebhook("boat_whsec_test", missingTypeDel, String(nowSec), missingTypeBody);
    const missingRes = await SELF.fetch("https://edge.test/webhooks/boat", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-ascii-event": "sandbox.archived",
        "x-ascii-delivery": missingTypeDel,
        "x-ascii-timestamp": String(nowSec),
        "x-ascii-signature": missingTypeSig
      },
      body: missingTypeBody
    });
    expect(missingRes.status).toBe(400);

    // Atomic claimWebhookDelivery & releaseWebhookDelivery
    const index = cloudIndexStub(typedEnv())!;
    const delId = `del_atomic_${rand()}`;
    const [c1, c2] = await Promise.all([
      index.claimWebhookDelivery(delId, Date.now()),
      index.claimWebhookDelivery(delId, Date.now())
    ]);
    expect([c1.claimed, c2.claimed].filter(Boolean)).toHaveLength(1);
    await index.releaseWebhookDelivery(delId);
    expect((await index.claimWebhookDelivery(delId, Date.now())).claimed).toBe(true);

    // Health event without createdAt does NOT advance lastWebhookAt
    const prevWebhookAt = await runInDurableObject(accountStub(u), async (_inst, state) =>
      (await state.storage.get<Record<string, unknown>>(`session:${s.chatId}`))?.lastWebhookAt
    );
    const degDel = `evt_deg_${rand()}`;
    const degBody = JSON.stringify({
      type: "sandbox.degraded",
      data: { sandbox: { id: s.sandboxId }, healthCode: "disk_slow" }
    });
    const degSig = await signBoatWebhook("boat_whsec_test", degDel, String(nowSec), degBody);
    const degRes = await SELF.fetch("https://edge.test/webhooks/boat", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-ascii-delivery": degDel,
        "x-ascii-timestamp": String(nowSec),
        "x-ascii-signature": degSig
      },
      body: degBody
    });
    expect(degRes.status).toBe(200);
    const afterDegAt = await runInDurableObject(accountStub(u), async (_inst, state) =>
      (await state.storage.get<Record<string, unknown>>(`session:${s.chatId}`))?.lastWebhookAt
    );
    expect(afterDegAt).toBe(prevWebhookAt);

    // sandbox.archived without createdAt while provider reports still running -> ignored!
    const archDel = `evt_arch_nots_${rand()}`;
    const archBody = JSON.stringify({
      type: "sandbox.archived",
      data: { sandbox: { id: s.sandboxId } }
    });
    const archSig = await signBoatWebhook("boat_whsec_test", archDel, String(nowSec), archBody);
    const archRes = await SELF.fetch("https://edge.test/webhooks/boat", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-ascii-delivery": archDel,
        "x-ascii-timestamp": String(nowSec),
        "x-ascii-signature": archSig
      },
      body: archBody
    });
    expect(archRes.status).toBe(200);
    expect(await archRes.json()).toEqual({ received: true, handled: false });
    expect((await session(u, s.chatId))?.state).toBe("ready");
  });
});

describe("R2-Edge: fork noEnv:true, scrub hardening, sharedSandbox retry/attach & Boat URL validation", () => {
  it("passes noEnv:true and per-fork PACIFIC_FORK_PENDING_SCRUB on fork, guards CLOUD_BOOT_UNIT, and expands fork scrub", async () => {
    expect(CLOUD_BOOT_UNIT).toContain("PACIFIC_FORK_PENDING_SCRUB");
    expect(CLOUD_BOOT_UNIT).toContain(".pacific-fork-scrubbed");
    expect(CLOUD_BOOT_UNIT).toContain("/proc/1/environ");

    const u = newUser("r2-fork");
    const main = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    const forkedChild = `fk-r2-${rand()}`;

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
          const forkCall = st.calls.find((c) => c.method === "POST" && c.path === `/sandboxes/${main.sandboxId}/fork`);
          if (!forkCall) return false;
          expect(forkCall.body?.noEnv).toBe(true);
          expect(Object.keys((forkCall.body?.env as Record<string, string>) ?? {})).toEqual(["PACIFIC_FORK_PENDING_SCRUB"]);
          expect((forkCall.body?.env as Record<string, string>).PACIFIC_FORK_PENDING_SCRUB).toMatch(
            new RegExp(`^${child.deviceId}-g\\d+$`)
          );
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
          const scrubCmd = st.calls
            .filter((c) => c.sandboxId === childSandbox.id && c.path.endsWith("/commands"))
            .map((c) => String(c.body?.command ?? ""))
            .find((c) => c.includes("snapshot-booted"));
          if (!scrubCmd) return false;
          expect(scrubCmd).toContain("zeron-cloud.service");
          expect(scrubCmd).toContain(".pacific/cloud");
          expect(scrubCmd).toContain(".aws/credentials");
          expect(scrubCmd).toContain(".codex/auth.json");
          return true;
        },
        { timeout: 15_000, interval: 50 }
      )
      .toBe(true);
    expect(child.deviceId).not.toBe(main.deviceId);

    // Retryable 500 on fork MUST rethrow/retry fork with the same -fork idempotency key instead of falling back to create.
    expect((await call("DELETE", `/cloud/${u.orgId}/sessions/${forkedChild}`, runner)).status).toBe(200);
    await expect
      .poll(async () => (await sessions(u)).some((x) => x.chatId === forkedChild), { timeout: 15_000, interval: 50 })
      .toBe(false);
    const retryForkChild = `fk-r2-retry-${rand()}`;
    await boatControl("__fail", { sandboxId: main.sandboxId, op: "fork", status: 500, code: "transient" });
    const retryRes = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: retryForkChild,
      parentChatId: main.chatId,
      placement: "fresh",
      config: { harness: "codex" }
    });
    expect(retryRes.status, await retryRes.clone().text()).toBe(200);
    const retryChild = (await retryRes.json()) as SessionView;
    await expect
      .poll(
        async () => {
          const st = await boatState();
          const retryForkCalls = st.calls.filter(
            (c) =>
              c.method === "POST" &&
              c.path === `/sandboxes/${main.sandboxId}/fork` &&
              c.headers["idempotency-key"]?.startsWith(`${retryChild.deviceId}-`)
          );
          return retryForkCalls.length >= 2;
        },
        { timeout: 15_000, interval: 50 }
      )
      .toBe(true);
    const stAfterRetry = await boatState();
    const retryForkKeys = stAfterRetry.calls
      .filter(
        (c) =>
          c.method === "POST" &&
          c.path === `/sandboxes/${main.sandboxId}/fork` &&
          c.headers["idempotency-key"]?.startsWith(`${retryChild.deviceId}-`)
      )
      .map((c) => c.headers["idempotency-key"]);
    expect(new Set(retryForkKeys).size).toBe(1);
    expect(retryForkKeys[0]).toMatch(/-fork$/);
    const fellBack = stAfterRetry.calls.some(
      (c) =>
        c.method === "POST" &&
        c.path === "/sandboxes" &&
        (c.body as { env?: Record<string, string> } | undefined)?.env?.PACIFIC_CLOUD_CHAT === retryForkChild
    );
    expect(fellBack).toBe(false);
  });

  it("resolves host session in retrySession & attachLocalChat for sharedSandbox children", async () => {
    const u = newUser("r2-sh-host");
    const main = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    const childId = `sh-r2-${rand()}`;

    const created = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: childId,
      parentChatId: main.chatId,
      placement: "shared",
      config: { harness: "claude-code" }
    });
    expect(created.status).toBe(200);

    // Put child into state='error' with NO runnerKey while parent is ready.
    // Calling retry/attach must operate on host, NOT call beginProvision on child!
    await runInDurableObject(accountStub(u), async (inst, state) => {
      const rec = (await state.storage.get<Record<string, unknown>>(`session:${childId}`))!;
      rec.state = "error";
      rec.runnerKey = undefined;
      await state.storage.put(`session:${childId}`, rec);
      const cached = (inst as unknown as { sessions: Map<string, Record<string, unknown>> }).sessions.get(childId);
      if (cached) {
        cached.state = "error";
        cached.runnerKey = undefined;
      }
    });

    const retried = await call("POST", `/cloud/${u.orgId}/sessions/${childId}/retry`, userBearer(u), {});
    expect(retried.status).toBe(200);
    // Child still derives 'ready' from parent instead of starting a provision workflow on itself
    expect(((await retried.json()) as SessionView).state).toBe("ready");

    const attached = await call("POST", `/cloud/${u.orgId}/sessions/${childId}/attach`, userBearer(u), {});
    expect(attached.status).toBe(200);
    expect(((await attached.json()) as { session: SessionView; reused: boolean }).reused).toBe(true);
    expect((await session(u, main.chatId))?.state).toBe("ready");
  });

  it("only accepts https://*.on.boat.dev URLs from hostPort", async () => {
    const u = newUser("r2-hp-url");
    const s = await readySession(u);
    const ok = await call("POST", `/cloud/${u.orgId}/sessions/${s.chatId}/host-port`, userBearer(u), { port: 3000 });
    expect(ok.status).toBe(200);
    const body = (await ok.json()) as { url: string };
    expect(new URL(body.url).hostname.endsWith(".on.boat.dev")).toBe(true);
    // REPO constant unused check silencer
    expect(REPO.fullName).toContain("/");
  });
});
