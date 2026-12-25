import { describe, expect, it } from "vitest";
import { openThreadRoute } from "./open-thread";

const open = (path: string, method = "GET") => {
  const url = new URL(path, "https://pacific.rikalabs.sh");
  return openThreadRoute(new Request(url, { method }), url);
};

describe("a commit's conversation link", () => {
  it("hands the conversation to the app", async () => {
    const response = open("/open/chat/0a1b-c2?workspace=9a37c6ea679064d8")!;
    expect(response.status).toBe(200);
    expect(await response.text()).toContain('href="pacific://open/chat/0a1b-c2?workspace=9a37c6ea679064d8"');
  });

  it("refuses anything that isn't one", () => {
    for (const bad of [
      "/open/chat/a",
      "/open/chat/a?workspace=nope",
      "/open/chat/%22%3E%3Cscript%3E?workspace=9a37c6ea679064d8",
      "/open/chat/a?workspace=%22%3E%3Cscript%3E"
    ]) {
      expect(open(bad)?.status).toBe(404);
    }
    expect(open("/open/other")).toBeUndefined();
    expect(open("/open/chat/a?workspace=9a37c6ea679064d8", "POST")).toBeUndefined();
  });
});
