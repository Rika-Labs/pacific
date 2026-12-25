import { env, SELF, runInDurableObject, runDurableObjectAlarm } from "cloudflare:test";
import { expect, it } from "vitest";
import { decodeFrame, encodeFrame, FRAME } from "../../src/thread-frames";
import { decodeDeviceFrame } from "../../src/device-room";
import { enqueueNudge, NUDGE_CAP, pendingNudges } from "../../src/device-nudges";
import { finishThreadWake, pendingThreadWake, queueThreadWake, retryThreadWake } from "../../src/thread-wakes";
import { appendRow, getMeta, logStats, rowsAfter, setMeta } from "../../src/thread-log";

const owner = "sender-owner";
const auth = { authorization: `Bearer ${owner}@org` };
const threadRoom = (thread: string) => env.CHAT_ROOMS.get(env.CHAT_ROOMS.idFromName(`chat2/${thread}`));
const deviceRoom = (host: string) => env.DEVICE_ROOMS.get(env.DEVICE_ROOMS.idFromName(`d2/${host}`));
const post = (thread: string, host: string, batch = "prompt") => SELF.fetch(
  `https://edge/chat2/${thread}/rows?device=phone&hostDevice=${host}&batchId=${batch}&chatId=spoofed-chat`,
  { method: "POST", headers: auth, body: new Uint8Array([1, 2, 3]) }
);
async function hostSocket(host: string, user = owner) {
  const response = await deviceRoom(host).fetch("https://device/ws?role=host&nudgeAck=1", {
    headers: { "x-pacific-auth-user": user, upgrade: "websocket" }
  });
  expect(response.status).toBe(101);
  const socket = response.webSocket!;
  socket.accept(); socket.binaryType = "arraybuffer";
  const wakes: Array<{ chatId: string; token: string }> = [];
  socket.addEventListener("message", event => {
    const frame = decodeDeviceFrame(new Uint8Array(event.data as ArrayBuffer));
    wakes.push(JSON.parse(new TextDecoder().decode(frame.payload)));
  });
  return { socket, wakes };
}
async function retryNow(thread: string) {
  const room = threadRoom(thread);
  await runInDurableObject(room, (_instance, state) => { state.storage.sql.exec("UPDATE chat_wake SET next_at=0"); });
  await runDurableObjectAlarm(room);
}
const waitForRetry = (thread: string) => expect.poll(() => runInDurableObject(threadRoom(thread), (_i, state) => pendingThreadWake(state.storage.sql)?.attempts)).toBeGreaterThan(0);

it("delivers an HTTPS-accepted prompt with the phone offline and no relaunch or separate nudge", async () => {
  const thread = crypto.randomUUID(), host = crypto.randomUUID();
  const response = await post(thread, host);
  expect(response.status, await response.text()).toBe(200);
  await waitForRetry(thread);
  await runInDurableObject(threadRoom(thread), async (_i, state) => {
    const wake = pendingThreadWake(state.storage.sql)!;
    expect(wake.chat_id).toBe(thread);
    expect(wake.host_device).toBe(host);
    expect(logStats(state.storage.sql).rowCount).toBe(1);
    expect(await state.storage.getAlarm()).not.toBeNull();
    expect(await state.storage.getAlarm()).toBeLessThanOrEqual(Date.now() + 2000);
    expect(Number([...state.storage.sql.exec("SELECT value FROM meta WHERE key='backupDue'")][0].value)).toBeGreaterThan(Date.now() + 60_000);
  });
  const desktop = await hostSocket(host);
  await retryNow(thread);
  await expect.poll(() => desktop.wakes.map(w => w.chatId)).toContain(thread);
  await runInDurableObject(threadRoom(thread), (_i, state) => { expect(pendingThreadWake(state.storage.sql)).toBeUndefined(); });
  const pull = await SELF.fetch(`https://edge/chat2/${thread}/rows?device=${host}`, { headers: auth });
  expect(pull.status).toBe(200);
  const bytes = new Uint8Array(await pull.arrayBuffer());
  const frames = [];
  for (let offset = 0; offset < bytes.length;) {
    const length = new DataView(bytes.buffer).getUint32(offset, true); offset += 4;
    frames.push(decodeFrame(bytes.subarray(offset, offset + length))); offset += length;
  }
  expect(frames.find(f => f?.type === FRAME.row)?.payload).toEqual(new Uint8Array([1, 2, 3]));
  desktop.socket.close();
});

it("keeps a websocket-accepted prompt's wake after the phone socket closes", async () => {
  const thread = crypto.randomUUID(), host = crypto.randomUUID();
  const response = await SELF.fetch(`https://edge/chat2/${thread}/ws?device=phone&hostDevice=${host}`, { headers: { ...auth, upgrade: "websocket" } });
  expect(response.status).toBe(101);
  const phone = response.webSocket!; phone.accept(); phone.binaryType = "arraybuffer";
  const kinds: number[] = [];
  phone.addEventListener("message", event => { kinds.push(decodeFrame(new Uint8Array(event.data as ArrayBuffer))!.type); });
  phone.send(encodeFrame(FRAME.hello, { device: "phone", cursor: 0 }));
  await expect.poll(() => kinds).toContain(FRAME.state);
  phone.send(encodeFrame(FRAME.push, { batchId: "phone-prompt" }, new Uint8Array([4, 5])));
  await expect.poll(() => kinds).toContain(FRAME.ack);
  phone.close();
  await waitForRetry(thread);
  const desktop = await hostSocket(host);
  await retryNow(thread);
  await expect.poll(() => desktop.wakes.map(w => w.chatId)).toContain(thread);
  await runInDurableObject(threadRoom(thread), (_i, state) => {
    expect([...rowsAfter(state.storage.sql, 0)][0].bytes).toEqual(new Uint8Array([4, 5]));
    expect(pendingThreadWake(state.storage.sql)).toBeUndefined();
  });
  desktop.socket.close();
});

it("retains accepted bytes through device queue saturation and hands off with both devices offline", async () => {
  const thread = crypto.randomUUID(), host = crypto.randomUUID();
  const desktop = await hostSocket(host); desktop.socket.close();
  await runInDurableObject(deviceRoom(host), (_i, state) => {
    for (let i = 0; i < NUDGE_CAP; i++) enqueueNudge(state.storage.sql, `queued-${i}`);
  });
  const response = await post(thread, host); expect(response.status, await response.text()).toBe(200);
  await waitForRetry(thread);
  await runInDurableObject(deviceRoom(host), (_i, state) => { state.storage.sql.exec("DELETE FROM pending_nudges WHERE chat_id='queued-0'"); });
  await retryNow(thread);
  await runInDurableObject(threadRoom(thread), (_i, state) => { expect(pendingThreadWake(state.storage.sql)).toBeUndefined(); });
  await runInDurableObject(deviceRoom(host), (_i, state) => {
    expect([...state.storage.sql.exec("SELECT chat_id FROM pending_nudges WHERE chat_id=?", thread)][0].chat_id).toBe(thread);
  });
});

it("coalesces wakes, fences stale forwards, and rolls back the receipt and alarm together", async () => {
  await runInDurableObject(threadRoom(crypto.randomUUID()), async (_i, state) => {
    const sql = state.storage.sql;
    queueThreadWake(sql, "chat", "host", owner); const older = pendingThreadWake(sql)!;
    queueThreadWake(sql, "chat", "host", owner); const newer = pendingThreadWake(sql)!;
    finishThreadWake(sql, older.token); retryThreadWake(sql, older);
    expect(pendingThreadWake(sql)).toEqual(newer);
    await expect(state.storage.transaction(async () => {
      appendRow(sql, "phone", "uncommitted", new Uint8Array([1]), Date.now());
      queueThreadWake(sql, "rollback", "host", owner);
      await state.storage.setAlarm(Date.now() + 1000);
      throw new Error("crash before commit");
    })).rejects.toThrow("crash before commit");
    expect(pendingThreadWake(sql)).toEqual(newer);
    expect(logStats(sql).rowCount).toBe(0);
    expect(await state.storage.getAlarm()).toBeNull();
  });
});

it("keeps nightly backups scheduled after wake delivery without backing up on every wake alarm", async () => {
  const thread = crypto.randomUUID(), host = crypto.randomUUID();
  const desktop = await hostSocket(host);
  const response = await post(thread, host); expect(response.status).toBe(200); await response.text();
  await expect.poll(() => runInDurableObject(threadRoom(thread), (_i, state) => pendingThreadWake(state.storage.sql))).toBeUndefined();
  await runDurableObjectAlarm(threadRoom(thread));
  await runInDurableObject(threadRoom(thread), async (_i, state) => {
    expect(getMeta(state.storage.sql, "backupSeq")).toBeUndefined();
    expect(await state.storage.getAlarm()).toBe(Number(getMeta(state.storage.sql, "backupDue")));
    setMeta(state.storage.sql, "backupDue", "0");
  });
  await runDurableObjectAlarm(threadRoom(thread));
  await runInDurableObject(threadRoom(thread), async (_i, state) => {
    expect(getMeta(state.storage.sql, "backupSeq")).toBe("1");
    expect(getMeta(state.storage.sql, "backupDirty")).toBe("0");
    expect(await state.storage.getAlarm()).toBeNull();
  });
  desktop.socket.close();
});

it("deduplicates replays, avoids host-output wake loops, and preserves legacy pushes", async () => {
  const thread = crypto.randomUUID(), host = crypto.randomUUID();
  for (let i = 0; i < 2; i++) { const response = await post(thread, host); expect(response.status).toBe(200); await response.text(); }
  await runInDurableObject(threadRoom(thread), (_i, state) => { expect(logStats(state.storage.sql).rowCount).toBe(1); });
  for (const own of [true, false]) {
    const ownThread = crypto.randomUUID();
    const response = await SELF.fetch(`https://edge/chat2/${ownThread}/rows?device=${host}&batchId=output${own ? `&hostDevice=${host}` : ""}`, {
      method: "POST", headers: auth, body: new Uint8Array([1])
    });
    expect(response.status).toBe(200); await response.text();
    await runInDurableObject(threadRoom(ownThread), (_i, state) => { expect(pendingThreadWake(state.storage.sql)).toBeUndefined(); });
  }
});

it("accepts rows with an unroutable wake, rejects unauthorized pushes, and drops a wake another owner's device refuses", async () => {
  const thread = crypto.randomUUID();
  const bad = await SELF.fetch(`https://edge/chat2/${thread}/rows?device=phone&hostDevice=invalid/host&batchId=bad`, {
    method: "POST", headers: auth, body: new Uint8Array([1])
  });
  expect(bad.status, await bad.text()).toBe(200);
  await runInDurableObject(threadRoom(thread), (_i, state) => {
    expect(logStats(state.storage.sql).rowCount).toBe(1); expect(pendingThreadWake(state.storage.sql)).toBeUndefined();
  });
  const forbidden = await SELF.fetch(`https://edge/chat2/${thread}/rows?batchId=bad&hostDevice=host`, {
    method: "POST", headers: { authorization: "Bearer stranger@org" }
  });
  expect(forbidden.status).toBe(403); await forbidden.text();
  const host = crypto.randomUUID(); const other = await hostSocket(host, "stranger");
  const accepted = await post(thread, host, "foreign"); expect(accepted.status).toBe(200); await accepted.text();
  await retryNow(thread);
  await expect.poll(() => runInDurableObject(threadRoom(thread), (_i, state) => pendingThreadWake(state.storage.sql))).toBeUndefined();
  await runInDurableObject(deviceRoom(host), (_i, state) => { expect(pendingNudges(state.storage.sql)).toEqual([]); });
  other.socket.close();
});

it("moves the backup deadline a day on when rows land during the upload", async () => {
  const thread = crypto.randomUUID();
  const room = threadRoom(thread);
  const response = await post(thread, crypto.randomUUID(), "first"); expect(response.status).toBe(200); await response.text();
  await runInDurableObject(room, async (instance, state) => {
    const sql = state.storage.sql;
    sql.exec("DELETE FROM chat_wake");
    setMeta(sql, "backupDue", "0");
    await state.storage.setAlarm(Date.now());
    const target = instance as unknown as { env: { BLOBS: { put: (...args: unknown[]) => Promise<unknown> } } };
    const real = target.env.BLOBS;
    target.env = { ...target.env, BLOBS: { ...real, put: async (...args: unknown[]) => {
      appendRow(sql, "host", `during-${crypto.randomUUID()}`, new Uint8Array([9]), Date.now());
      return real.put.apply(real, args);
    } } };
  });
  await runDurableObjectAlarm(room);
  await expect.poll(() => runInDurableObject(room, (_i, state) => getMeta(state.storage.sql, "backupSeq"))).toBe("1");
  await runInDurableObject(room, async (_instance, state) => {
    const sql = state.storage.sql;
    expect(getMeta(sql, "backupSeq")).toBe("1");
    expect(getMeta(sql, "backupDirty")).toBe("1");
    const due = Number(getMeta(sql, "backupDue"));
    expect(due).toBeGreaterThan(Date.now() + 23 * 60 * 60 * 1000);
    expect(await state.storage.getAlarm()).toBe(due);
  });
});
