import { env } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { handleToolSidecarBlob } from "../../src/attachment-blobs";
import type { Env } from "../../src/env";
import { call, newUser, readySession } from "./cloud-helpers";

describe("what was made before the rename", () => {
  it("a Cloud machine's own signature still gets it a new token, and no other's does", async () => {
    const u = newUser();
    const { deviceId, key } = await readySession(u);
    const ask = async (name: string, ts: number) =>
      (await call("POST", "/runner/token", undefined, {
        ...u, deviceId, ts, sig: await key.sign(`${name}\n${u.orgId}\n${u.userId}\n${deviceId}\n${ts}`)
      })).status;
    const now = Date.now();
    expect(await ask("other-runner-token", now)).toBe(401);
    expect(await ask("zeron-runner-token", now + 1)).toBe(200);
    expect(await ask("pacific-runner-token", now + 2)).toBe(200);
  });

  it("saved tool output reads back without its marker, by either name", async () => {
    const blobs = (env as unknown as Env).BLOBS;
    for (const name of ["ZERON", "PACIFIC"]) {
      await blobs.put(`blob/old-user/old-chat/${name}`, `${name}-BLOB-V1\nrev:3\n\nwhat it printed`, {
        customMetadata: { rev: "3", framed: "1", payloadBytes: "15" }
      });
      const reply = await handleToolSidecarBlob(
        new Request(`https://edge.test/blob/old-chat/${name}`),
        env as unknown as Env,
        { userId: "old-user", orgId: "org1", kind: "user" },
        "old-chat", name, 1024
      );
      expect(await reply.text()).toBe("what it printed");
    }
  });
});
