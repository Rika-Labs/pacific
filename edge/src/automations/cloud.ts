import type { RepoInput } from "../cloud/cloud-account";
import { isEdgeOrigin } from "../cloud/install-script";
import { cloudAccountName } from "../cloud/policy";
import { cloudAvailable, cloudOffered } from "../cloud/routes";
import { AUTH_USER_HEADER, type Env } from "../env";
import { encodeHlc } from "../registry-core";
import type { Automation } from "./definition";

export type Owner = { orgId: string; userId: string; origin: string };
type Dispatch = { deviceId: string } | { error: string; retry: boolean };

const failed = (error: string, retry = false): Dispatch => ({ error, retry });
const transient = (status: number) => status === 429 || status >= 500;

export async function dispatchCloud(env: Env, owner: Owner, automation: Automation, threadId: string): Promise<Dispatch> {
  const { orgId, userId, origin } = owner;
  const caller = { orgId, userId };
  const ns = env.CLOUD_ACCOUNTS;
  const edgeUrl = env.CLOUD_EDGE_URL ?? origin;
  if (!ns || !cloudOffered(env, caller) || !cloudAvailable(env) || !isEdgeOrigin(edgeUrl)) {
    return failed("Cloud is unavailable.");
  }
  const account = ns.get(ns.idFromName(cloudAccountName(orgId, userId)));
  const registry = env.REGISTRY_ROOMS.get(env.REGISTRY_ROOMS.idFromName(`reg1/${orgId}/${userId}`));
  const headers = { [AUTH_USER_HEADER]: userId };
  const host = async () => {
    const res = await registry.fetch(`https://registry/chat-host?chat=${threadId}`, { headers });
    if (!res.ok) throw new Error("Registry unavailable");
    return res.json<{ known: boolean; deviceId: string | null }>();
  };

  // Only provision a new, Edge-generated id. Existing threads must already
  // have a live Cloud host. Never take over local, deleted or detached rows.
  const row = await host();
  if (row.known) {
    const list = await account.listSessions(caller);
    if (!list.ok) return failed("Cannot read Cloud sessions.", transient(list.status));
    const session = list.value.sessions.find(s => s.chatId === threadId);
    if (!session || !row.deviceId || session.deviceId !== row.deviceId || session.detached || session.state === "deleting") {
      return failed("This thread has no active Cloud session.");
    }
    const wake = await account.wakeSession(caller, threadId);
    if (!wake.ok) return failed(`Cloud wake failed (${wake.error}).`, transient(wake.status));
    return { deviceId: wake.value.deviceId };
  }
  if (automation.threadId) return failed("Cloud thread not found.");

  let repo: RepoInput | null = null;
  if (automation.projectId) {
    const res = await registry.fetch(`https://registry/automation-project?id=${automation.projectId}`, { headers });
    if (!res.ok) return failed("Registry unavailable.", true);
    const project = await res.json<{ known: boolean; githubRepo: unknown }>();
    if (!project.known) return failed("Project not found.");
    if (typeof project.githubRepo !== "string" || !project.githubRepo) return failed("This project has no Cloud repository.");
    const listing = await env.VAULT?.githubListing({ ...caller, kind: "user" }, project.githubRepo);
    if (!listing?.ok) return failed("Cannot read project repositories.", !listing || transient(listing.status));
    repo = listing.value.repos.find(r => r.fullName.toLowerCase() === String(project.githubRepo).toLowerCase()) ?? null;
    if (!repo) return failed("Cloud cannot access the project's repository.");
  }

  // CloudAccount handles idempotency by chat id, metering, credentials,
  // shared account policy, and asynchronous provisioning via Workflows.
  const created = await account.createSession(caller, threadId, automation.projectId ?? threadId, repo, edgeUrl);
  if (!created.ok) return failed(`Cloud provisioning failed (${created.error}).`, transient(created.status));
  const { deviceId, path } = created.value;
  const writer = "cloud-edge";
  const set = {
    id: threadId, deviceId, cwd: path, title: automation.name, archived: false, roomGen: 2, createdAt: Date.now(),
    spaceId: automation.projectId, coordinatorId: automation.spaceId, branch: repo?.defaultBranch,
    config: { harness: automation.harness ?? "codex", model: automation.model, sandbox: "workspace-write" }
  };
  const push = await registry.fetch(`https://registry/push?device=${writer}`, {
    method: "POST",
    headers: { ...headers, "content-type": "application/json" },
    body: JSON.stringify({
      batch: `automation-${threadId}`,
      ops: [{ kind: "chats", id: threadId, op: "upsert", set, hlc: encodeHlc(Date.now(), 0, writer) }]
    })
  });
  if (!push.ok || (await host()).deviceId !== deviceId) return failed("Could not register Cloud thread.", true);
  return { deviceId };
}
