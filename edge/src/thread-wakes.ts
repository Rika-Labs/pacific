export interface ThreadWake extends Record<string, SqlStorageValue> {
  chat_id: string;
  host_device: string;
  user_id: string;
  token: string;
  attempts: number;
  next_at: number;
}

export const validWakeRoute = (thread: string, host: string): boolean =>
  /^[A-Za-z0-9_-]{1,64}$/.test(thread) && /^[A-Za-z0-9_-]{1,128}$/.test(host);

export const PERMANENT_WAKE_REJECTIONS = new Set([400, 403]);

export const MAX_WAKE_ATTEMPTS = 1440;

export function ensureThreadWakes(sql: SqlStorage): void {
  sql.exec("CREATE TABLE IF NOT EXISTS chat_wake (id INTEGER PRIMARY KEY CHECK(id=1), chat_id TEXT NOT NULL, host_device TEXT NOT NULL, user_id TEXT NOT NULL, token TEXT NOT NULL, attempts INTEGER NOT NULL, next_at INTEGER NOT NULL)");
}

export function queueThreadWake(sql: SqlStorage, thread: string, host: string, user: string, now = Date.now()): number {
  const nextAt = now + 1000;
  sql.exec("INSERT INTO chat_wake VALUES (1,?,?,?,?,0,?) ON CONFLICT(id) DO UPDATE SET chat_id=excluded.chat_id,host_device=excluded.host_device,user_id=excluded.user_id,token=excluded.token,attempts=0,next_at=excluded.next_at",
    thread, host, user, crypto.randomUUID(), nextAt);
  return nextAt;
}

export function pendingThreadWake(sql: SqlStorage): ThreadWake | undefined {
  return [...sql.exec("SELECT * FROM chat_wake WHERE id=1")][0] as ThreadWake | undefined;
}

export function finishThreadWake(sql: SqlStorage, token: string): void {
  sql.exec("DELETE FROM chat_wake WHERE id=1 AND token=?", token);
}

export function retryThreadWake(sql: SqlStorage, wake: ThreadWake): void {
  const delay = Math.min(60_000, 1000 * 2 ** Math.min(wake.attempts, 6));
  sql.exec("UPDATE chat_wake SET attempts=attempts+1,next_at=? WHERE id=1 AND token=?",
    Date.now() + delay, wake.token);
}
