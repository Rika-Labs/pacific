import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { isHttpsUrl } from "../../src/cloud/cloud-account";
import { CLOUD_BOOT_UNIT, CLOUD_SERVICE_UNIT, FORK_SCRUB_EXTRA_TARGETS, SCRUB_GLOBS, SCRUB_TARGETS } from "../../src/cloud/install-script";
import { CLOUD_AGENTS } from "../../src/cloud/models";
import { cloudAccountName } from "../../src/cloud/policy";
import {
  GIT_SECRET_PATTERN,
  SECRET_SCRUB_AND_VERIFY_COMMAND,
  UNUSED_SNAPSHOT_GC_MS,
  buildFetchRepoCommand,
  buildRunSetupCommand,
  projectBakeryStub
} from "../../src/cloud/project-bakery";
import { handleHandoffRoute, handoffKey, HANDOFF_TTL_MS } from "../../src/cloud/handoff";
import type { Env } from "../../src/env";
import {
  boatState,
  call,
  newUser,
  readySession,
  runnerToken,
  session,
  userBearer,
  type SessionView,
  type TestUser
} from "./cloud-helpers";

const typedEnv = () => env as unknown as Env;
const rand = () => crypto.randomUUID().slice(0, 8);

const accountStub = (u: TestUser) =>
  typedEnv().CLOUD_ACCOUNTS!.get(typedEnv().CLOUD_ACCOUNTS!.idFromName(cloudAccountName(u.orgId, u.userId)));

const decodeWrappedScript = (cmd: string): string => {
  const m = /printf %s '([A-Za-z0-9+/=]+)' \| base64 -d/.exec(cmd);
  return m ? atob(m[1]!) : cmd;
};

describe("R3-Edge: isChildConfig accepts all 11 Cloud harnesses and rejects unknown", () => {
  it("accepts every harness in CLOUD_AGENTS and rejects unknown harnesses", async () => {
    const u = newUser("r3-harnesses");
    const main = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;

    expect(CLOUD_AGENTS.length).toBe(11);
    for (const harness of CLOUD_AGENTS) {
      const childId = `h-${harness}-${rand()}`.slice(0, 64);
      const res = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
        chatId: childId,
        parentChatId: main.chatId,
        placement: "shared",
        config: { harness }
      });
      expect(res.status, `harness ${harness}: ${await res.clone().text()}`).toBe(200);
    }

    const bad = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: `h-bad-${rand()}`,
      parentChatId: main.chatId,
      placement: "shared",
      config: { harness: "not-a-real-harness" }
    });
    expect(bad.status).toBe(400);
  });
});

describe("R3-Edge: fetch-repo / run-setup split & git config neutralization", () => {
  it("wipes .git/config, hooks, info/attributes on reuse and keeps cloneToken out of run-setup", () => {
    const fetchCmd = buildFetchRepoCommand({
      cloneUrl: "https://github.com/acme/repo.git",
      baseBranch: "main",
      repoDir: "repo",
      cloneToken: "ghs_r3_secret_token"
    });
    const fetchScript = decodeWrappedScript(fetchCmd);
    expect(fetchCmd).toContain("trap 'rm -f \"$f\"' EXIT");
    expect(fetchCmd).toContain('shred -u "$f"');
    expect(fetchScript).toContain("GIT_ATTR_NOSYSTEM=1");
    expect(fetchScript).toContain("-c protocol.ext.allow=never");
    expect(fetchScript).toContain("-c core.sshCommand=/bin/false");
    expect(fetchScript).toContain('rm -rf "$repo_dir/.git/config" "$repo_dir/.git/config.worktree" "$repo_dir/.git/commondir" "$repo_dir/.git/hooks" "$repo_dir/.git/info/attributes"');
    expect(fetchScript).toContain("git_safe remote add origin");
    expect(fetchScript).toContain("PACIFIC_HEAD_SHA=");
    expect(fetchScript).not.toContain("PACIFIC_CLOUD_PREWARM=1");

    const setupCmd = buildRunSetupCommand({ repoDir: "repo" });
    const setupScript = decodeWrappedScript(setupCmd);
    expect(setupCmd).not.toContain("ghs_r3_secret_token");
    expect(setupScript).not.toContain("ghs_r3_secret_token");
    expect(setupScript).not.toContain("GIT_ASKPASS");
    expect(setupScript).not.toContain("tok_file");
    expect(setupScript).toContain("PACIFIC_CLOUD=1 PACIFIC_CLOUD_PREWARM=1");
    expect(setupScript).not.toContain("AMP_ORB");

    expect(SECRET_SCRUB_AND_VERIFY_COMMAND).toContain("grep -Eiq");
    expect(SECRET_SCRUB_AND_VERIFY_COMMAND).not.toContain("-maxdepth 4");
    expect(SECRET_SCRUB_AND_VERIFY_COMMAND).toContain('git config --file "$cfg" --list');
    expect(SECRET_SCRUB_AND_VERIFY_COMMAND).toContain(".git/commondir");
    expect(SECRET_SCRUB_AND_VERIFY_COMMAND).toContain(".git/config.worktree");
    expect(GIT_SECRET_PATTERN).toContain("://[^/[:space:]]+:[^@[:space:]]+@");
    expect(GIT_SECRET_PATTERN).not.toContain("\\s");
    expect(GIT_SECRET_PATTERN).toContain("sslVerify");
    expect(GIT_SECRET_PATTERN).toContain("diff\\.external");
    expect(GIT_SECRET_PATTERN).toContain("gitProxy");
    expect(GIT_SECRET_PATTERN).toContain("askPass");
  });
});

describe("R3-Edge: fork safety unit guards & minimal fork env", () => {
  it("protects pacific-cloud.service with ExecStartPre exit 78, RestartPreventExitStatus=78, no [Install], and passes only PACIFIC_FORK_PENDING_SCRUB on fork", async () => {
    expect(CLOUD_SERVICE_UNIT).not.toContain("[Install]");
    expect(CLOUD_SERVICE_UNIT).not.toContain("WantedBy=multi-user.target");
    expect(CLOUD_SERVICE_UNIT).toContain("ExecStartPre=+");
    expect(CLOUD_SERVICE_UNIT).toContain("RestartPreventExitStatus=78");
    expect(CLOUD_SERVICE_UNIT).toContain("exit 78");
    expect(CLOUD_BOOT_UNIT).toContain("PACIFIC_FORK_PENDING_SCRUB");
    expect(CLOUD_BOOT_UNIT).toContain(".pacific-fork-scrubbed");

    const u = newUser("r3-fork-env");
    const main = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    const childId = `fk-r3-${rand()}`;

    const res = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: childId,
      parentChatId: main.chatId,
      placement: "fresh",
      config: { harness: "cursor" }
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
          expect((forkCall.body?.env as Record<string, string>).PACIFIC_RUNNER_ENROLL).toBeUndefined();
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
          expect(scrubCmd).toContain("/etc/systemd/system/.pacific-fork-scrubbed");
          for (const target of [...SCRUB_TARGETS, ...FORK_SCRUB_EXTRA_TARGETS, ...SCRUB_GLOBS]) {
            expect(scrubCmd).toContain(target);
          }
          return true;
        },
        { timeout: 15_000, interval: 50 }
      )
      .toBe(true);
  });
});

describe("R3-Edge: ProjectBakery orphan snapshot gate, deleting guard & monotonic build_gen", () => {
  it("refuses retiring an active live snapshot, rejects deleting-row updates, and keeps build_gen monotonic across GC", async () => {
    const orgId = `org-r3-bakery-${rand()}`;
    const u: TestUser = { userId: `u-r3-bakery-${rand()}`, orgId };
    const repo = { fullName: "acme/r3-bakery", cloneUrl: "https://github.com/acme/r3-bakery.git", defaultBranch: "main" };
    const bakery = projectBakeryStub(typedEnv(), orgId, u.userId)!;

    // Seed initial ready snapshot row directly (fenced at build_gen=2 so the g1 workflow cannot overwrite it).
    const g1SnapName = "pproj-r3-bakery-g2";
    const seedRes = await bakery.requestBuild({ orgId, userId: u.userId, repoFullName: repo.fullName, cloneUrl: repo.cloneUrl, baseBranch: repo.defaultBranch, force: true });
    expect(seedRes.ok).toBe(true);
    const g1 = (await bakery.latest(repo.fullName, repo.defaultBranch))!;
    expect(g1.buildGen).toBe(1);
    await runInDurableObject(bakery, async (_inst, state) => {
      state.storage.sql.exec("UPDATE bakery_meta SET val = 2 WHERE key = 'next_build_gen'");
      state.storage.sql.exec(
        "UPDATE snapshots SET build_gen = 2, snapshot_name = ?, baked_sha = 'abc1234', status = 'ready', built_at = ? WHERE repo_full_name = ? AND base_branch = ?",
        g1SnapName,
        Date.now(),
        repo.fullName,
        repo.defaultBranch
      );
    });
    const g1Live = (await bakery.latest(repo.fullName, repo.defaultBranch))!;
    expect(g1Live.snapshotName).toBe(g1SnapName);

    // retireOrphanSnapshot must refuse deleting an active live snapshot.
    const liveRefuse = await bakery.retireOrphanSnapshot(g1Live.snapshotName);
    expect(liveRefuse.safeToDelete).toBe(false);

    // retireOrphanSnapshot allows an unreferenced snapshot once, then returns false on duplicate.
    const orphanOk = await bakery.retireOrphanSnapshot("orphan-unreferenced-snap");
    expect(orphanOk.safeToDelete).toBe(true);
    const orphanDup = await bakery.retireOrphanSnapshot("orphan-unreferenced-snap");
    expect(orphanDup.safeToDelete).toBe(false);

    // wfBuildSucceeded / wfBuildFailed must reject rows in status='deleting'.
    await runInDurableObject(bakery, async (_inst, state) => {
      state.storage.sql.exec(
        "UPDATE snapshots SET status = 'deleting' WHERE repo_full_name = ? AND base_branch = ?",
        repo.fullName,
        repo.defaultBranch
      );
    });
    const okWhileDeleting = await bakery.wfBuildSucceeded(repo.fullName, repo.defaultBranch, g1Live.buildGen, {
      snapshotName: "should-not-apply",
      bakedSha: "1111111",
      builtAt: Date.now()
    });
    expect(okWhileDeleting.applied).toBe(false);
    const failWhileDeleting = await bakery.wfBuildFailed(repo.fullName, repo.defaultBranch, g1Live.buildGen, {
      error: "should-not-apply"
    });
    expect(failWhileDeleting).toBe(false);
    expect((await bakery.latest(repo.fullName, repo.defaultBranch))?.status).toBe("deleting");

    // Flip back to ready, GC the row, then rebuild: build_gen must be strictly > 1 (monotonic!).
    await runInDurableObject(bakery, async (_inst, state) => {
      state.storage.sql.exec(
        "UPDATE snapshots SET status = 'ready', last_used_at = ? WHERE repo_full_name = ? AND base_branch = ?",
        Date.now() - UNUSED_SNAPSHOT_GC_MS - 10_000,
        repo.fullName,
        repo.defaultBranch
      );
    });
    const deleted = await bakery.gcUnused(Date.now());
    expect(deleted).toContain(g1Live.snapshotName);
    expect(await bakery.latest(repo.fullName, repo.defaultBranch)).toBeUndefined();

    const rebuildRes = await bakery.requestBuild({ orgId, userId: u.userId, repoFullName: repo.fullName, cloneUrl: repo.cloneUrl, baseBranch: repo.defaultBranch, force: true });
    expect(rebuildRes.ok).toBe(true);
    const g2 = (await bakery.latest(repo.fullName, repo.defaultBranch))!;
    expect(g2.buildGen).toBeGreaterThan(g1Live.buildGen);
    expect(g2.snapshotName.endsWith(`-g${g2.buildGen}`)).toBe(true);
  });
});

describe("R3-Edge: isHttpsUrl DNS/length checks, attachLocalChat host guard & handoff missing sha256", () => {
  it("rejects >1024-char URLs and invalid DNS labels in isHttpsUrl", () => {
    expect(isHttpsUrl("https://bx-abc-3000.on.boat.dev/?_token=ok")).toBe(true);
    expect(isHttpsUrl("https://a.b.on.boat.dev")).toBe(true);
    expect(isHttpsUrl(`https://a.on.boat.dev/${"x".repeat(1024)}`)).toBe(false);
    expect(isHttpsUrl("https://-bad.on.boat.dev")).toBe(false);
    expect(isHttpsUrl("https://bad-.on.boat.dev")).toBe(false);
    expect(isHttpsUrl("https://bad_label.on.boat.dev")).toBe(false);
    expect(isHttpsUrl(`https://${"a".repeat(64)}.on.boat.dev`)).toBe(false);
    expect(isHttpsUrl("https://a..b.on.boat.dev")).toBe(false);
    expect(isHttpsUrl("https://evil.example.com")).toBe(false);
    expect(isHttpsUrl("http://bx-abc-3000.on.boat.dev")).toBe(false);
  });

  it("does not overwrite a parent host handoffEpoch when attaching a shared child in error state", async () => {
    const u = newUser("r3-attach-epoch");
    const main = await readySession(u);
    const runner = `Bearer ${await runnerToken(u, main.deviceId, main.key)}`;
    const childId = `sh-r3-${rand()}`;

    const created = await call("POST", `/cloud/${u.orgId}/sessions`, runner, {
      chatId: childId,
      parentChatId: main.chatId,
      placement: "shared",
      config: { harness: "opencode" }
    });
    expect(created.status).toBe(200);

    await runInDurableObject(accountStub(u), async (inst, state) => {
      const hostRec = (await state.storage.get<Record<string, unknown>>(`session:${main.chatId}`))!;
      hostRec.state = "error";
      hostRec.runnerKey = undefined;
      hostRec.handoffEpoch = 7;
      await state.storage.put(`session:${main.chatId}`, hostRec);
      const cached = (inst as unknown as { sessions: Map<string, Record<string, unknown>> }).sessions.get(main.chatId);
      if (cached) {
        cached.state = "error";
        cached.runnerKey = undefined;
        cached.handoffEpoch = 7;
      }
    });

    const attached = await call("POST", `/cloud/${u.orgId}/sessions/${childId}/attach`, userBearer(u), {
      handoffEpoch: 99
    });
    expect(attached.status).toBe(200);
    expect(((await attached.json()) as { session: SessionView; reused: boolean }).reused).toBe(true);

    const hostEpoch = await runInDurableObject(accountStub(u), async (_inst, state) => {
      const hostRec = (await state.storage.get<Record<string, unknown>>(`session:${main.chatId}`))!;
      return hostRec.handoffEpoch;
    });
    expect(hostEpoch).toBe(7);
    expect((await session(u, main.chatId))?.chatId).toBe(main.chatId);
  });

  it("fails closed with 500 when GET /handoff object is missing sha256 customMetadata", async () => {
    const u = newUser("r3-handoff-sha");
    const key = handoffKey(u.orgId, u.userId, "chat-no-sha", 1);
    const now = Date.now();
    await typedEnv().BLOBS.put(key, new Uint8Array([1, 2, 3]), {
      httpMetadata: { contentType: "application/octet-stream" },
      customMetadata: {
        uploadedAt: String(now),
        expiresAt: String(now + HANDOFF_TTL_MS),
        sizeBytes: "3",
        uploadedBy: u.userId
      }
    });

    const req = new Request(`https://edge.test/handoff/${u.orgId}/chat-no-sha/1`, { method: "GET" });
    const res = await handleHandoffRoute(
      req,
      typedEnv(),
      { kind: "user", userId: u.userId, orgId: u.orgId },
      new URL(req.url),
      now
    );
    expect(res).toBeDefined();
    expect(res!.status).toBe(500);
  });
});
