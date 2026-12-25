import { env } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { handleToolSidecarBlob } from "../../src/attachment-blobs";
import type { Env } from "../../src/env";

describe("what was made before the rename", () => {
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
