import { execFileSync } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { QUIESCE_ENGINE_COMMAND, RESTART_ENGINE_COMMAND, START_ENGINE_COMMAND, STOP_ENGINE_COMMAND } from "../../src/cloud/install-script";
import { previewCatalog } from "../../src/preview-room";
import { exportJWK, generateKeyPair, SignJWT } from "jose";
import { verifyRunnerJwt } from "../../src/runner-token";
import { withTodaysHeaders } from "../../src/upstream-names";

describe("Cloud machines made before the rename", () => {
  it("are started, restarted, stopped and quiesced by their own service", () => {
    const dir = mkdtempSync(join(tmpdir(), "old-machine-"));
    writeFileSync(join(dir, "zeron-cloud.service"), "");
    const bin = join(dir, "sudo");
    writeFileSync(bin, '#!/bin/sh\necho "$@"\n', { mode: 0o755 });
    const run = (command: string) =>
      execFileSync("sh", ["-c", command], { env: { HOME: dir, PATH: `${dir}:/usr/bin:/bin`, PACIFIC_CLOUD_UNIT_DIR: dir } }).toString().trim();
    expect(run(START_ENGINE_COMMAND)).toBe("systemctl start --no-block zeron-cloud.service");
    expect(run(RESTART_ENGINE_COMMAND)).toBe("systemctl restart zeron-cloud.service");
    expect(run(STOP_ENGINE_COMMAND)).toBe("systemctl stop zeron-cloud.service");
    execFileSync("sh", ["-c", `mkdir -p "$HOME/.zeron/app/current" && printf '#!/bin/sh\\necho old "$1"\\n' >"$HOME/.zeron/app/current/zeron" && chmod 755 "$HOME/.zeron/app/current/zeron"`], { env: { HOME: dir, PATH: "/usr/bin:/bin" } });
    expect(run(QUIESCE_ENGINE_COMMAND)).toBe("old quiesce");
  });

  it("are heard by their old headers, and only today's name is passed on", () => {
    const heard = withTodaysHeaders(new Request("https://edge.test/", { headers: { "x-zeron-blob-rev": "4", other: "1" } }));
    expect([...heard.headers]).toEqual([["other", "1"], ["x-pacific-blob-rev", "4"]]);
    const plain = new Request("https://edge.test/");
    expect(withTodaysHeaders(plain)).toBe(plain);
  });

  it("are let in by the tokens they already hold", async () => {
    const { privateKey, publicKey } = await generateKeyPair("ES256", { extractable: true });
    const token = (issuer: string) =>
      new SignJWT({ org_id: "org_1", dev: "cloud-1", kind: "runner" })
        .setProtectedHeader({ alg: "ES256" }).setIssuer(issuer).setSubject("user_1").setExpirationTime("1h").sign(privateKey);
    const jwk = JSON.stringify(await exportJWK(publicKey));
    const runner = { userId: "user_1", orgId: "org_1", deviceId: "cloud-1" };
    expect(await verifyRunnerJwt(jwk, await token("zeron-edge"))).toEqual(runner);
    expect(await verifyRunnerJwt(jwk, await token("pacific-edge"))).toEqual(runner);
    expect(await verifyRunnerJwt(jwk, await token("someone-else"))).toBeUndefined();
  });

  it("still publish their previews", () => {
    const service = { id: "s1", projectId: "p", projectName: "p", projectCwd: "/p", deviceId: "d", deviceName: "d", hostname: "laptop.app.localhost", name: "app", cwd: "/p", port: 3000, pid: 9, startedAt: 1 };
    const today = previewCatalog([{ ...service, pacificOwned: true }], "d");
    expect(today).toHaveLength(1);
    expect(previewCatalog([{ ...service, zeronOwned: true }], "d")).toEqual(today);
  });
});
