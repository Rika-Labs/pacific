import { env, introspectWorkflow } from "cloudflare:test";
import migrationSql from "../../migrations/0001_errors.sql?raw";

export const applyErrorSchema = async (db: D1Database) => {
  const statements: string[] = [];
  let buf = "";
  let inTrigger = false;
  for (const rawLine of migrationSql.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("--")) continue;
    buf += `${rawLine}\n`;
    if (/^CREATE\s+TRIGGER\b/i.test(line)) inTrigger = true;
    if (inTrigger) {
      if (/\bEND;\s*$/i.test(line)) {
        statements.push(buf.trim());
        buf = "";
        inTrigger = false;
      }
    } else if (line.endsWith(";")) {
      statements.push(buf.trim());
      buf = "";
    }
  }
  if (buf.trim()) statements.push(buf.trim());
  for (const stmt of statements) await db.prepare(stmt).run();
};

// Profile tests start real account deletion workflows. Keep the test worker
// alive until the cleanup has finished, including the D1 report deletion.
export async function prepareAccountDeletion() {
  await applyErrorSchema(env.ERRORS_DB);
  const purges = await introspectWorkflow(env.ACCOUNT_PURGE);
  return async () => {
    try {
      await Promise.all((await purges.get()).map(run => run.waitForStatus("complete")));
    } finally {
      await purges.dispose();
    }
  };
}
