import { describe, expect, it } from "vitest";
import { apnsPayload, threadForNotification, heardBySpace, notificationFor, parsePrefs, SESSION_STALE_MS } from "./push-notify";
import type { Row } from "./registry-core";

const NOW = 1_800_000_000_000;

const session = (status: string, turn: string | null, updatedAt = NOW): Row => ({
  kind: "sessions",
  id: "c1",
  seq: 1,
  deleted: false,
  fields: { chatId: "c1", status, updatedAt, ...(turn === null ? {} : { lastCompletedTurn: turn }) },
  clocks: {}
});

describe("notificationFor (desktop parity)", () => {
  it("a completed turn notifies once", () => {
    const working = session("working", null);
    const done = session("idle", "t1");
    expect(notificationFor(working, done, NOW)).toBe("done");
    expect(notificationFor(done, done, NOW)).toBeNull();
  });

  it("interrupted and expired activity never notifies", () => {
    expect(notificationFor(session("working", "old"), session("idle", "old"), NOW)).toBeNull();
    expect(notificationFor(session("working", null), session("idle", null), NOW)).toBeNull();
  });

  it("a run error notifies once and never masquerades as completion", () => {
    const errored = session("errored", "failed");
    expect(notificationFor(session("working", "old"), errored, NOW)).toBe("failed");
    expect(notificationFor(errored, errored, NOW)).toBeNull();
  });

  it("a question notifies once", () => {
    const asking = session("awaitingInput", "t1");
    expect(notificationFor(session("working", "t1"), asking, NOW)).toBe("input");
    expect(notificationFor(asking, asking, NOW)).toBeNull();
  });

  it("queued completions survive coalesced working states", () => {
    const first = session("working", null);
    const second = session("working", "first");
    expect(notificationFor(first, second, NOW)).toBe("done");
    expect(notificationFor(second, second, NOW)).toBeNull();
    const last = session("idle", "second");
    expect(notificationFor(second, last, NOW)).toBe("done");
  });

  it("a stale completion (old heartbeat replayed) is silent", () => {
    const stale = session("idle", "old", NOW - SESSION_STALE_MS - 1);
    expect(notificationFor(session("working", null), stale, NOW)).toBeNull();
  });

  it("first sight of a row only sets the baseline", () => {
    expect(notificationFor(undefined, session("errored", "t"), NOW)).toBeNull();
    expect(notificationFor({ ...session("idle", null), deleted: true }, session("idle", "t"), NOW)).toBeNull();
  });

  it("a question on a dead (stale) session is not news", () => {
    expect(notificationFor(session("working", null), session("awaitingInput", null, NOW - 60_000), NOW)).toBeNull();
  });
});

describe("chatForNotification", () => {
  const thread = (fields: Row["fields"]): Row => ({ kind: "chats", id: "c1", seq: 1, deleted: false, fields, clocks: {} });
  it("titles by the thread, falling back like desktop", () => {
    expect(threadForNotification(thread({ title: "Fix login" }))).toEqual({ title: "Fix login" });
    expect(threadForNotification(thread({}))).toEqual({ title: "New session" });
    expect(threadForNotification(undefined)).toEqual({ title: "New session" });
  });
  it("skips side threads and archived threads", () => {
    expect(threadForNotification(thread({ parentChatId: "p" }))).toBeNull();
    expect(threadForNotification(thread({ archived: true }))).toBeNull();
  });
});

describe("heardBySpace", () => {
  const row = (fields: Row["fields"], deleted = false): Row => ({ kind: "chats", id: "c1", seq: 1, deleted, fields, clocks: {} });
  const thread = row({ coordinatorId: "space" });
  const space = row({ role: "coordinator" });
  it("leaves a thread's end to its space, but never its question", () => {
    expect(heardBySpace(thread, space, "done")).toBe(true);
    expect(heardBySpace(thread, space, "failed")).toBe(true);
    expect(heardBySpace(thread, space, "input")).toBe(false);
  });
  it("lets the thread of a space that's gone speak for itself", () => {
    expect(heardBySpace(thread, undefined, "done")).toBe(false);
    expect(heardBySpace(thread, row({ role: "coordinator" }, true), "done")).toBe(false);
    expect(heardBySpace(thread, row({ role: "coordinator", archived: true }), "done")).toBe(false);
    expect(heardBySpace(row({}), space, "done")).toBe(false);
  });
});

describe("prefs and payload", () => {
  it("defaults every category on", () => {
    expect(parsePrefs(undefined)).toEqual({ done: true, input: true, failed: true });
    expect(parsePrefs({ done: false })).toEqual({ done: false, input: true, failed: true });
  });
  it("carries the desktop's words and the thread to open", () => {
    const p = apnsPayload("c1", "Fix login", "input");
    expect(p.aps.alert).toEqual({ title: "Fix login", body: "Waiting on your input" });
    expect(p.chatId).toBe("c1");
    expect(p.aps["thread-id"]).toBe("c1");
  });
});
