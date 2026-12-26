import { cloudAccountName } from "./cloud/policy";
import type { Verified } from "./auth";
import { AUTH_USER_HEADER, type Env } from "./env";
import {
  CloudflareInternalDurableObjectError,
  isCloudflareInternalDurableObjectError,
  isOverloadedDurableObjectError,
  OverloadedDurableObjectError
} from "./errors";
import { json } from "./http";

export async function workspaceRunner(env: Env, auth: Verified): Promise<boolean> {
  const { userId, orgId, deviceId, accountDeviceId } = auth;
  const ns = env.CLOUD_ACCOUNTS;
  if (!ns || !orgId || !deviceId || !accountDeviceId) return false;
  const account = ns.get(ns.idFromName(cloudAccountName(orgId, userId)));
  return account.workspaceRunner({ orgId, userId, deviceId, accountDeviceId });
}

const OWN_TTL_MS = 5 * 60_000;
const MAX_CACHE = 10_000;
const own = new Map<string, number>();

export const gatedThread = (threadId: string): string => threadId.split("--sub--", 1)[0] || threadId;

export const invalidateRunnerChatCache = (
  orgId: string,
  userId: string,
  deviceId: string,
  chatId: string
): void => {
  own.delete(`${orgId}/${userId}/${deviceId}/chat/${gatedThread(chatId)}`);
  own.delete(`${orgId}/${userId}/${deviceId}/chat/${chatId}`);
};

export type RunnerAdmission = { readonly refused: Response } | { readonly refused?: undefined; readonly epoch?: number };

const ADMITTED: RunnerAdmission = {};

const admit = async (
  env: Pick<Env, "REGISTRY_ROOMS">,
  auth: Verified,
  ask: { chat: string } | { target: string },
  refusal: () => Response,
  now: number
): Promise<RunnerAdmission> => {
  if (!auth.orgId || !auth.deviceId) return { refused: refusal() };
  const [param, value] = "chat" in ask ? ["chat", ask.chat] : ["target", ask.target];
  const key = `${auth.orgId}/${auth.userId}/${auth.deviceId}/${param}/${value}`;
  const until = own.get(key);
  if (until !== undefined && until > now) return ADMITTED;
  own.delete(key);

  const room = env.REGISTRY_ROOMS.get(env.REGISTRY_ROOMS.idFromName(`reg1/${auth.orgId}/${auth.userId}`));
  let answer: { ok?: unknown; epoch?: unknown };
  try {
    const query = `device=${encodeURIComponent(auth.deviceId)}&${param}=${encodeURIComponent(value)}`;
    const reply = await room.fetch(`https://registry/runner-admit?${query}`, {
      headers: { [AUTH_USER_HEADER]: auth.userId }
    });
    if (!reply.ok) throw new Error(`registry ${reply.status}`);
    answer = (await reply.json()) as typeof answer;
  } catch (e) {
    if (isOverloadedDurableObjectError(e)) {
      throw new OverloadedDurableObjectError(e);
    }
    if (isCloudflareInternalDurableObjectError(e)) {
      throw new CloudflareInternalDurableObjectError(e, { safeToRetry: false, afterRetry: false });
    }
    console.warn("runner gate: registry unavailable", String(e));
    return {
      refused: json(
        {
          error: "unavailable",
          message: "Couldn't check what this Cloud thread reaches; retry."
        },
        503
      )
    };
  }
  if (answer.ok !== true) return { refused: refusal() };
  if (typeof answer.epoch === "number") return { epoch: answer.epoch };
  if (own.size >= MAX_CACHE) own.clear();
  own.set(key, now + OWN_TTL_MS);
  return ADMITTED;
};

export const runnerThreadGate = (
  env: Pick<Env, "REGISTRY_ROOMS">,
  auth: Verified,
  threadId: string,
  now = Date.now()
): Promise<RunnerAdmission> | RunnerAdmission => {
  if (auth.kind !== "runner") return ADMITTED;
  const refusal = () =>
    json(
      {
        error: "not_host",
        message: "This Cloud thread doesn't reach that thread."
      },
      403
    );
  return admit(env, auth, { chat: gatedThread(threadId) }, refusal, now);
};

export const runnerDeviceGate = (
  env: Pick<Env, "REGISTRY_ROOMS">,
  auth: Verified,
  deviceId: string,
  now = Date.now()
): Promise<RunnerAdmission> | RunnerAdmission => {
  if (auth.kind !== "runner" || deviceId === auth.deviceId) return ADMITTED;
  const refusal = () =>
    json(
      {
        error: "forbidden",
        message: "This Cloud thread doesn't reach that device."
      },
      403
    );
  return admit(env, auth, { target: deviceId }, refusal, now);
};
