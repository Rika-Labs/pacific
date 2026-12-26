import { authenticate } from "./auth";
import { threadRoute } from "./thread-route";
import { dialDeviceRoom } from "./device-link";
import { deviceParam, forward, isRegistryRowsSafeToRetry } from "./forward";
import { handleAuthRoute } from "./auth-routes";
import { handlePublicCardRoute, handleUsernameRoute } from "./card-routes";
import { publicCardGate } from "./card-gate";
import type { Env } from "./env";
import { SessionRoom } from "./session-room";
import { previewRoute } from "./preview-route";
import { driveRoute } from "./drive";
import { modelListRoute } from "./model-list";
import { openThreadRoute } from "./open-thread";
import { releaseRoute } from "./releases";
import { PreviewRoom } from "./preview-room";
import { DeviceRoom } from "./device-room";
import { RegistryRoom } from "./registry-room";
import { ThreadRoom } from "./thread-room";
import { CloudAccount } from "./cloud/cloud-account";
import { CloudIndex } from "./cloud/cloud-index";
import { ProjectBakery, SnapshotBuildWorkflow } from "./cloud/project-bakery";
import { DeleteWorkflow, ProvisionWorkflow, SleepWorkflow, WakeWorkflow } from "./cloud/workflows";
import { automationRoute, automationWebhook } from "./automations/routes";
import { handleBoatWebhookRoute } from "./cloud/webhooks";
import { handleHandoffRoute } from "./cloud/handoff";
import { CLOUD_DEVICE_PREFIX } from "./cloud/policy";
import { AccountPurgeWorkflow } from "./account-purge";
import {
  autoWakeCloudDevice,
  handleBillingPublicRoute,
  handleCloudRoute,
  handleRunnerPublicRoute
} from "./cloud/routes";
import { handleAdminRoute, runCloudCron } from "./cloud/billing";
import { cleanupExpiredMcpLoginStates } from "./admin-auth";
import { sandboxProvider } from "./cloud/providers";
import { FakeProvider } from "./cloud/providers/fake";
import { handleAttachmentBlob, handleToolSidecarBlob } from "./attachment-blobs";
import { invalidateRunnerChatCache, runnerThreadGate, runnerDeviceGate } from "./runner-access";
import type { RunnerDrop } from "./runner-revocation";
import { runnerRefusal } from "./runner-policy";
import { handleOnboardingRoute } from "./onboarding-routes";
import { handlePluginKeyRoute } from "./plugin-keys";
import { handleVaultRoute } from "./vault-routes";
import { handleUserDirectoryRoute, UserDirectory } from "./user-directory";
import { handleAdminDashboard, isAdminHost } from "./admin-ui";
import { handlePublicPagesHost, isPublicPagesHost } from "./public-pages";
import { PrReviewer } from "./pr-reviewer-do";
import { captureWorkerError, handleErrorIngest, runErrorRetentionCron, withEdgeFetchErrorHandling } from "./errors";
import installSh from "./install.sh";

export { DriveRoom } from "./drive";
export { SessionRoom, DeviceRoom, RegistryRoom, ThreadRoom as ChatRoom, PreviewRoom, CloudAccount, CloudIndex, ProjectBakery, UserDirectory, PrReviewer };
export { ProvisionWorkflow, WakeWorkflow, SleepWorkflow, DeleteWorkflow, SnapshotBuildWorkflow, AccountPurgeWorkflow };
export { AutomationRoom } from "./automations/room";

const ID_RE = /^[A-Za-z0-9_-]{1,128}$/;

const safeDecode = (segment: string): string | undefined => {
  try {
    return decodeURIComponent(segment);
  } catch {
    return undefined;
  }
};
const PART_RE = /^[A-Za-z0-9._:#~-]{1,200}$/;
const MAX_TOOL_BLOB_BYTES = 1024 * 1024;

const json = (value: unknown, status = 200): Response =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" }
  });

const routeFetch = async (request: Request, env: Env, ctx: ExecutionContext, url: URL): Promise<Response> => {
    if (isAdminHost(url)) {
      return handleAdminDashboard(request, env, url);
    }
    if (isPublicPagesHost(url)) {
      return handlePublicPagesHost(request, env, url);
    }

    const parts = url.pathname.split("/").filter(Boolean);

    if (url.pathname === "/health") {
      return json({ ok: true, auth: env.AUTH_MODE === "dev" ? "dev" : "workos" });
    }

    if (url.pathname === "/install.sh" && (request.method === "GET" || request.method === "HEAD")) {
      return new Response(request.method === "HEAD" ? null : installSh, {
        headers: {
          "content-type": "application/x-sh",
          "cache-control": "public, max-age=0, must-revalidate"
        }
      });
    }
    const openThread = openThreadRoute(request, url);
    if (openThread) return openThread;
    const release = await releaseRoute(request, env, url);
    if (release) return release;
    const modelList = await modelListRoute(request, env, url);
    if (modelList) return modelList;

    const errorIngest = await handleErrorIngest(request, env, url);
    if (errorIngest) return errorIngest;

    const authRouted = await handleAuthRoute(request, env, url, ctx);
    if (authRouted) return authRouted;

    const adminRouted = await handleAdminRoute(request, env, url);
    if (adminRouted) return adminRouted;
    const billingRouted = await handleBillingPublicRoute(request, env, url);
    if (billingRouted) return billingRouted;
    const boatWebhookRouted = await handleBoatWebhookRoute(request, env, url);
    if (boatWebhookRouted) return boatWebhookRouted;
    const runnerRouted = await handleRunnerPublicRoute(request, env, url);
    if (runnerRouted) return runnerRouted;
    const usersRouted = await handleUserDirectoryRoute(request, env, url);
    if (usersRouted) return usersRouted;
    const cardRouted = await publicCardGate(request, env, url, () => handlePublicCardRoute(request, env, ctx, url));
    if (cardRouted) return cardRouted;

    if (url.pathname.startsWith("/webhooks/automations/")) return automationWebhook(request, env, url);
    const auth = await authenticate(env, request);
    if (!auth) return json({ error: "unauthenticated" }, 401);

    const refused = runnerRefusal(auth, request.method, url);
    if (refused) return json({ error: "forbidden", message: refused }, 403);
    if (parts[0] === "automations") return automationRoute(request, env, auth, url);

    if (url.pathname === "/dev/cloud/fake-sandboxes" && request.method === "GET") {
      const fake = env.AUTH_MODE === "dev" ? sandboxProvider(env, "fake") : undefined;
      return fake instanceof FakeProvider ? json({ sandboxes: fake.snapshot() }) : json({ error: "not_found" }, 404);
    }

    const usernameRouted = await handleUsernameRoute(request, env, auth, url);
    if (usernameRouted) return usernameRouted;
    const onboardingRouted = await handleOnboardingRoute(request, env, auth, url);
    if (onboardingRouted) return onboardingRouted;
    const pluginKeysRouted = await handlePluginKeyRoute(request, env, auth, url);
    if (pluginKeysRouted) return pluginKeysRouted;

    const cloudRouted = await handleCloudRoute(request, env, auth, url);
    if (cloudRouted) return cloudRouted;
    const handoffRouted = await handleHandoffRoute(request, env, auth, url);
    if (handoffRouted) return handoffRouted;
    const vaultRouted = await handleVaultRoute(request, env, auth, url);
    if (vaultRouted) return vaultRouted;

    if (url.pathname.startsWith("/drive/")) return driveRoute(request, env, auth, url);
    const preview = previewRoute(request, env, auth);
    if (preview) return preview;

    if (parts[0] === "session" && parts[1] && ID_RE.test(parts[1]) && parts[2] === "ws") {
      if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
        return json({ error: "expected websocket" }, 426);
      }
      return forward(
        env.SESSION_ROOMS,
        `s2/${parts[1]}`,
        request,
        auth,
        "/ws",
        `?chatId=${parts[1]}${deviceParam(url)}`
      );
    }
    if (parts[0] === "tail" && parts[1] && ID_RE.test(parts[1]) && request.method === "GET") {
      return forward(env.SESSION_ROOMS, `s2/${parts[1]}`, request, auth, "/tail", "");
    }
    if (parts[0] === "stats" && parts[1] && ID_RE.test(parts[1]) && request.method === "GET") {
      return forward(env.SESSION_ROOMS, `s2/${parts[1]}`, request, auth, "/stats", "");
    }
    if (parts[0] === "diff" && parts[1] && ID_RE.test(parts[1])) {
      return forward(env.SESSION_ROOMS, `s2/${parts[1]}`, request, auth, "/diff", "");
    }
    if (parts[0] === "snapshot" && parts[1] && ID_RE.test(parts[1]) && request.method === "GET") {
      return forward(env.SESSION_ROOMS, `s2/${parts[1]}`, request, auth, "/snapshot", "");
    }
    if (parts[0] === "append" && parts[1] && ID_RE.test(parts[1]) && request.method === "POST") {
      return forward(env.SESSION_ROOMS, `s2/${parts[1]}`, request, auth, "/append", "");
    }

    let threadRunner: RunnerDrop | undefined;
    if (parts[0] === "chat2" && parts[1] && ID_RE.test(parts[1])) {
      const admission = await runnerThreadGate(env, auth, parts[1]);
      if (admission.refused) return admission.refused;
      if (admission.epoch !== undefined && auth.deviceId) threadRunner = { device: auth.deviceId, epoch: admission.epoch };
    }
    const threadResponse = threadRoute(
      request,
      env,
      auth.userId,
      auth.orgId,
      threadRunner,
      auth.kind === "runner" ? auth.deviceId : undefined
    );
    if (threadResponse) return threadResponse;

    if (parts[0] === "workspace" && parts[1] && ID_RE.test(parts[1])) {
      const orgId = parts[1];
      if (auth.orgId !== orgId) return json({ error: "forbidden" }, 403);
      const room = `ws4/${orgId}/${auth.userId}`;
      if (parts[2] === "ws") {
        if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
          return json({ error: "expected websocket" }, 426);
        }
        return forward(
          env.SESSION_ROOMS,
          room,
          request,
          auth,
          "/ws",
          `?chatId=${encodeURIComponent(room)}${deviceParam(url)}`,
          "workspace"
        );
      }
      if (parts[2] === "tail" && request.method === "GET") {
        return forward(env.SESSION_ROOMS, room, request, auth, "/tail", "", "workspace");
      }
      if (parts[2] === "stats" && request.method === "GET") {
        return forward(env.SESSION_ROOMS, room, request, auth, "/stats", "", "workspace");
      }
      if (parts[2] === "snapshot" && request.method === "GET") {
        return forward(env.SESSION_ROOMS, room, request, auth, "/snapshot", "", "workspace");
      }
      if (parts[2] === "reset-log" && request.method === "POST") {
        return forward(env.SESSION_ROOMS, room, request, auth, "/reset-log", "", "workspace");
      }
      if (parts[2] === "append" && request.method === "POST") {
        return forward(env.SESSION_ROOMS, room, request, auth, "/append", "", "workspace");
      }
    }

    if (parts[0] === "registry" && parts[1] && ID_RE.test(parts[1])) {
      const orgId = parts[1];
      if (auth.orgId !== orgId) return json({ error: "forbidden" }, 403);
      const room = `reg1/${orgId}/${auth.userId}`;
      if (parts[2] === "ws") {
        if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
          return json({ error: "expected websocket" }, 426);
        }
        return forward(
          env.REGISTRY_ROOMS,
          room,
          request,
          auth,
          "/ws",
          `?${deviceParam(url).replace(/^&/, "")}`
        );
      }
      if (parts[2] === "stats" && request.method === "GET") {
        return forward(env.REGISTRY_ROOMS, room, request, auth, "/stats", "");
      }
      if (parts[2] === "rows" && request.method === "GET") {
        // `beat=1` mutates device presence and runner polls increment persisted
        // full-view recovery attempts inside RegistryRoom, so neither may retry
        // automatically or advertise client-side replay on a lost response.
        return forward(env.REGISTRY_ROOMS, room, request, auth, "/rows", url.search, undefined, undefined, undefined, {
          safeToRetry: isRegistryRowsSafeToRetry(url, auth)
        });
      }
      if (parts[2] === "push" && request.method === "POST") {
        return forward(env.REGISTRY_ROOMS, room, request, auth, "/push", url.search);
      }
      if (parts[2] === "move-host" && request.method === "POST") {
        const res = await forward(env.REGISTRY_ROOMS, room, request, auth, "/move-host", url.search);
        if (res.ok) {
          const moved = (await res.clone().json().catch(() => null)) as
            | { chatId?: unknown; fromDeviceId?: unknown; toDeviceId?: unknown }
            | null;
          if (
            typeof moved?.chatId === "string" &&
            typeof moved.fromDeviceId === "string" &&
            moved.fromDeviceId.startsWith(CLOUD_DEVICE_PREFIX) &&
            moved.fromDeviceId !== moved.toDeviceId
          ) {
            invalidateRunnerChatCache(orgId, auth.userId, moved.fromDeviceId, moved.chatId);
          }
        }
        return res;
      }
      if (parts[2] === "push-target" && (request.method === "POST" || request.method === "DELETE")) {
        return forward(env.REGISTRY_ROOMS, room, request, auth, "/push-target", url.search);
      }
      if (parts[2] === "reset" && request.method === "POST") {
        return forward(env.REGISTRY_ROOMS, room, request, auth, "/reset", "");
      }
    }

    if (parts[0] === "device" && parts[1] && ID_RE.test(parts[1])) {
      const deviceId = parts[1];
      let runnerEpoch: number | undefined;
      if (parts[2] === "ws" || parts[2] === "nudge") {
        const admission = await runnerDeviceGate(env, auth, deviceId);
        if (admission.refused) return admission.refused;
        runnerEpoch = admission.epoch;
      }
      if (parts[2] === "ws") {
        if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
          return json({ error: "expected websocket" }, 426);
        }
        return dialDeviceRoom(env, auth, request, url, deviceId, runnerEpoch);
      }
      if (parts[2] === "sidecar" && parts[3] && /^[a-z0-9-]{1,64}$/.test(parts[3])) {
        return forward(env.DEVICE_ROOMS, `d2/${deviceId}`, request, auth, `/sidecar/${parts[3]}`, "");
      }
      if (parts[2] === "status") {
        return forward(env.DEVICE_ROOMS, `d2/${deviceId}`, request, auth, "/status", "");
      }
      if (parts[2] === "nudge" && request.method === "POST") {
        autoWakeCloudDevice(env, ctx, auth, deviceId, env.CLOUD_EDGE_URL ?? url.origin);
        return forward(env.DEVICE_ROOMS, `d2/${deviceId}`, request, auth, "/nudge", "");
      }
    }

    if (parts[0] === "blob" && parts.length === 4 && parts[2] === "attachments" && ID_RE.test(parts[1]) && ID_RE.test(parts[3])) {
      return handleAttachmentBlob(request, env, auth, parts[1], parts[3]);
    }

    if (parts[0] === "blob" && parts.length === 3 && ID_RE.test(parts[1])) {
      const partId = safeDecode(parts[2]);
      if (partId === undefined || !PART_RE.test(partId)) {
        return json({ error: "bad part id" }, 400);
      }
      return handleToolSidecarBlob(request, env, auth, parts[1], partId, MAX_TOOL_BLOB_BYTES);
    }

    if (parts[0] === "attachments" && parts[1] && request.method === "PUT") {
      return json({ ok: true });
    }

    return json({ error: "not_found" }, 404);
};

export default {
  async fetch(request: Request, env: Env, ctx: ExecutionContext): Promise<Response> {
    const url = new URL(request.url);
    return withEdgeFetchErrorHandling(request, env, ctx, url, () => routeFetch(request, env, ctx, url));
  },

  scheduled(controller: ScheduledController, env: Env, ctx: ExecutionContext): void {
    ctx.waitUntil(
      Promise.all([
        runCloudCron(env, controller.scheduledTime).catch((err) => {
          console.error("edge: cloud cron failed", String(err));
          return captureWorkerError(env, err, { handler: "scheduled", path: "cron:cloud" });
        }),
        runErrorRetentionCron(env, controller.scheduledTime).catch((err) => {
          console.error("edge: error retention cron failed", String(err));
          return captureWorkerError(env, err, { handler: "scheduled", path: "cron:error-retention" });
        }),
        cleanupExpiredMcpLoginStates(env, controller.scheduledTime).catch((err) => {
          console.error("edge: mcp login state cleanup failed", String(err));
          return captureWorkerError(env, err, { handler: "scheduled", path: "cron:mcp-login-state-cleanup" });
        })
      ])
    );
  }
} satisfies ExportedHandler<Env>;
