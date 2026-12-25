import { describe, expect, it } from "vitest";
import { handoffKey, MAX_HANDOFF_EPOCH, parseHandoffEpoch } from "../../src/cloud/handoff";
import { encodeHlc, type Row } from "../../src/registry-core";
import { runnerOpRefusal } from "../../src/registry-runner";

describe("handoff helpers", () => {
  it("parses valid positive integer epochs and rejects out-of-range/invalid values", () => {
    expect(parseHandoffEpoch("1")).toBe(1);
    expect(parseHandoffEpoch("42")).toBe(42);
    expect(parseHandoffEpoch(String(MAX_HANDOFF_EPOCH))).toBe(MAX_HANDOFF_EPOCH);
    expect(parseHandoffEpoch("0")).toBeUndefined();
    expect(parseHandoffEpoch("-1")).toBeUndefined();
    expect(parseHandoffEpoch("01")).toBeUndefined();
    expect(parseHandoffEpoch("1.5")).toBeUndefined();
    expect(parseHandoffEpoch("abc")).toBeUndefined();
    expect(parseHandoffEpoch(String(MAX_HANDOFF_EPOCH + 1))).toBeUndefined();
  });

  it("builds deterministic org/user/chat/epoch R2 keys", () => {
    expect(handoffKey("org1", "u1", "chat1", 7)).toBe("handoff/org1/u1/chat1/7");
  });
});

describe("runner host field protections", () => {
  const hlc = encodeHlc(Date.now(), 0, "cloud-1");
  const ownChat: Row = {
    kind: "chats",
    id: "chat-1",
    seq: 1,
    deleted: false,
    fields: { deviceId: "cloud-1", title: "hi", hostEpoch: 2 },
    clocks: { deviceId: hlc, title: hlc, hostEpoch: hlc }
  };
  const otherChat: Row = {
    kind: "chats",
    id: "chat-2",
    seq: 2,
    deleted: false,
    fields: { deviceId: "laptop-1", title: "local", hostEpoch: 1 },
    clocks: { deviceId: hlc, title: hlc, hostEpoch: hlc }
  };

  it("forbids runners from modifying hostEpoch or dormantCloudDeviceId on own or other chats", () => {
    expect(
      runnerOpRefusal("cloud-1", ownChat, { kind: "chats", id: "chat-1", op: "update", set: { hostEpoch: 99 }, hlc }, "devices")
    ).toBe("runners cannot modify hostEpoch");
    expect(
      runnerOpRefusal(
        "cloud-1",
        ownChat,
        { kind: "chats", id: "chat-1", op: "update", set: { dormantCloudDeviceId: "cloud-x" }, hlc },
        "devices"
      )
    ).toBe("runners cannot modify dormantCloudDeviceId");
    expect(
      runnerOpRefusal(
        "cloud-1",
        otherChat,
        { kind: "chats", id: "chat-2", op: "update", set: { hostEpoch: 5 }, hlc },
        "devices"
      )
    ).toBe("runners cannot modify hostEpoch");
    expect(
      runnerOpRefusal(
        "cloud-1",
        otherChat,
        { kind: "chats", id: "chat-2", op: "update", set: { dormantCloudDeviceId: null }, hlc },
        "devices"
      )
    ).toBe("runners cannot modify dormantCloudDeviceId");
    expect(
      runnerOpRefusal("cloud-1", ownChat, { kind: "chats", id: "chat-1", op: "update", set: { title: "ok" }, hlc }, "devices")
    ).toBeNull();
  });
});
