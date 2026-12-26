// One SQLite database per user. Each directory operation runs in the
// workspace selected by the verified token. R2 never sees a logical path.
export type DriveRow = {
  id: string;
  path: string;
  dir: number;
  size: number;
  rev: number;
  updatedAt: number;
  blob: string | null;
  binary: number;
  mime: string | null;
  title: string | null;
  threadId: string | null;
  artifactId: string | null;
};

export const entry = (row: DriveRow) => ({
  id: row.id,
  path: row.path,
  name: row.path.slice(row.path.lastIndexOf("/") + 1),
  dir: !!row.dir,
  size: row.size,
  rev: row.rev,
  updatedAt: row.updatedAt,
  mime: row.mime ?? undefined,
  title: row.title ?? undefined,
  threadId: row.threadId ?? undefined,
  artifactId: row.artifactId ?? undefined
});

export class DriveError extends Error {
  constructor(readonly status: number, readonly code: string, message: string) {
    super(message);
  }
}

export function invalid(message: string): never {
  throw new DriveError(400, "invalid_request", message);
}

function conflict(message: string): never {
  throw new DriveError(409, "conflict", message);
}

const MAX_PATH = 1024;
export const drivePath = (value: unknown, allowRoot = false): string => {
  if (allowRoot && value === "") return "";
  if (typeof value !== "string" || /^[A-Za-z]:(?:\/|$)/.test(value) || /[\\\x00-\x1f\x7f\ud800-\udfff]/u.test(value)) {
    invalid("Invalid Drive path.");
  }
  const path = value.endsWith("/") ? value.slice(0, -1) : value;
  if (path.length > MAX_PATH * 2 || [...path].length > MAX_PATH || path.split("/").some(part =>
    !part.trim() || part === "." || part === ".." || [...part].length > 255
  )) invalid("Use a relative Drive path without empty, . or .. segments.");
  return path;
};

const parentOf = (path: string): string => path.slice(0, Math.max(0, path.lastIndexOf("/")));

export const initDrive = (sql: SqlStorage) => {
  sql.exec(`CREATE TABLE IF NOT EXISTS entries (
    org TEXT NOT NULL, path TEXT NOT NULL, parent TEXT NOT NULL, id TEXT NOT NULL,
    dir INTEGER NOT NULL, size INTEGER NOT NULL, rev INTEGER NOT NULL, updatedAt INTEGER NOT NULL,
    blob TEXT, binary INTEGER NOT NULL DEFAULT 0, mime TEXT, title TEXT, threadId TEXT, artifactId TEXT,
    PRIMARY KEY (org, path), UNIQUE (org, id)
  )`);
  sql.exec("CREATE INDEX IF NOT EXISTS children ON entries(org, parent)");
  sql.exec("CREATE TABLE IF NOT EXISTS revisions (org TEXT PRIMARY KEY, rev INTEGER NOT NULL)");
  sql.exec(`CREATE TABLE IF NOT EXISTS receipts (
    org TEXT NOT NULL, requestId TEXT NOT NULL, digest TEXT NOT NULL, result TEXT NOT NULL,
    PRIMARY KEY (org, requestId)
  )`);
  sql.exec("CREATE TABLE IF NOT EXISTS garbage (blob TEXT PRIMARY KEY)");
};

export class DriveDirectory {
  constructor(private sql: SqlStorage, private org: string) {}

  private byPath(path: string): DriveRow | undefined {
    return this.sql.exec<DriveRow>("SELECT * FROM entries WHERE org=? AND path=?", this.org, path).toArray()[0];
  }

  read(path: string | undefined, id: string | undefined): DriveRow {
    const row = id
      ? this.sql.exec<DriveRow>("SELECT * FROM entries WHERE org=? AND id=?", this.org, id).toArray()[0]
      : this.byPath(path!);
    if (!row) throw new DriveError(404, "not_found", "File not found.");
    if (row.dir) conflict("Cannot read a directory as a file.");
    return row;
  }

  list(path: string, query?: string) {
    if (path) {
      const dir = this.byPath(path);
      if (!dir) throw new DriveError(404, "not_found", "Directory not found.");
      if (!dir.dir) conflict("Expected a directory.");
    }
    const prefix = path ? path + "/" : "";
    const rows = query === undefined
      ? this.sql.exec<DriveRow>("SELECT * FROM entries WHERE org=? AND parent=? ORDER BY dir DESC,path", this.org, path)
      : path
        ? this.sql.exec<DriveRow>(
            "SELECT * FROM entries WHERE org=? AND path>=? AND path<? ORDER BY path", this.org, prefix, path + "0"
          )
        : this.sql.exec<DriveRow>("SELECT * FROM entries WHERE org=? ORDER BY path", this.org);
    const needle = query?.toLowerCase();
    const entries = [];
    for (const row of rows) {
      if (needle && !row.path.slice(prefix.length).toLowerCase().includes(needle) &&
          !row.title?.toLowerCase().includes(needle)) continue;
      entries.push(entry(row));
    }
    return { entries };
  }

  check(path: string, rev: number | undefined): DriveRow;
  check(path: string, rev: number | undefined, write: true): DriveRow | undefined;
  check(path: string, rev: number | undefined, write = false): DriveRow | undefined {
    const row = this.byPath(path);
    if (rev !== undefined && row?.rev !== rev) conflict("Revision changed. Refresh before retrying.");
    if (write && row) {
      if (row.dir) conflict("A directory exists here.");
      if (rev === undefined) conflict("Supply the current revision to replace this file.");
    }
    if (write && !row) {
      // Check the nearest existing ancestor before uploading any bytes.
      for (let parent = parentOf(path); parent; parent = parentOf(parent)) {
        const ancestor = this.byPath(parent);
        if (ancestor?.dir) break;
        if (ancestor) conflict("A file blocks this directory.");
      }
    }
    if (!write && !row) throw new DriveError(404, "not_found", "Entry not found.");
    return row;
  }

  replay(requestId: string, digest: string) {
    const [receipt] = this.sql.exec<{ digest: string; result: string }>(
      "SELECT digest,result FROM receipts WHERE org=? AND requestId=?", this.org, requestId
    );
    if (!receipt) return;
    if (receipt.digest !== digest) conflict("This requestId was used for a different write.");
    return JSON.parse(receipt.result) as ReturnType<typeof entry>;
  }

  // Workspace-wide counter avoids reusing an old guard after delete/recreate.
  private stamp() {
    const { rev } = this.sql.exec<{ rev: number }>(
      "INSERT INTO revisions VALUES (?,1) ON CONFLICT(org) DO UPDATE SET rev=rev+1 RETURNING rev", this.org
    ).one();
    return { rev, now: Date.now() };
  }

  mkdir(path: string) {
    let parent = "";
    for (const part of path.split("/")) {
      const next = parent ? parent + "/" + part : part;
      const existing = this.byPath(next);
      if (existing && !existing.dir) conflict("A file blocks this directory.");
      if (!existing) {
        const { rev, now } = this.stamp();
        this.sql.exec(
          "INSERT INTO entries (org,path,parent,id,dir,size,rev,updatedAt) VALUES (?,?,?,?,1,0,?,?)",
          this.org, next, parent, crypto.randomUUID(), rev, now
        );
      }
      parent = next;
    }
    return entry(this.byPath(path)!);
  }

  save(path: string, previous: DriveRow | undefined, blob: string, file: {
    size: number; binary: boolean; mime?: string; title?: string; threadId?: string; artifactId?: string;
    requestId?: string; digest?: string;
  }) {
    const parent = parentOf(path);
    if (parent) this.mkdir(parent);
    const { rev, now } = this.stamp();
    this.sql.exec(
      `INSERT OR REPLACE INTO entries
       (org,path,parent,id,dir,size,rev,updatedAt,blob,binary,mime,title,threadId,artifactId)
       VALUES (?,?,?,?,0,?,?,?,?,?,?,?,?,?)`,
      this.org, path, parent, previous?.id ?? crypto.randomUUID(), file.size, rev, now, blob, +file.binary,
      file.mime ?? previous?.mime ?? null, file.title ?? previous?.title ?? null,
      file.threadId ?? previous?.threadId ?? null, file.artifactId ?? previous?.artifactId ?? null
    );
    this.sql.exec("DELETE FROM garbage WHERE blob=?", blob);
    if (previous?.blob) this.sql.exec("INSERT INTO garbage VALUES (?)", previous.blob);
    const result = entry(this.byPath(path)!);
    if (file.requestId) {
      this.sql.exec("INSERT INTO receipts VALUES (?,?,?,?)", this.org, file.requestId, file.digest, JSON.stringify(result));
    }
    return result;
  }

  move(path: string, to: string, rev?: number) {
    const row = this.check(path, rev);
    if (path === to) return entry(row);
    if (to.startsWith(path + "/")) conflict("Cannot move into a descendant.");
    if (this.byPath(to)) conflict("Destination already exists.");
    const parent = parentOf(to);
    if (parent) this.mkdir(parent);
    const stamp = this.stamp();
    if (row.dir) {
      // SQLite binary order puts all descendants in [path+"/", path+"0").
      // length/substr both count code points, including for non-ASCII names.
      const bounds = [this.org, path + "/", path + "0"];
      const { longest } = this.sql.exec<{ longest: number | null }>(
        "SELECT max(length(path)) AS longest FROM entries WHERE org=? AND path>=? AND path<?", ...bounds
      ).one();
      if (longest && longest + [...to].length - [...path].length > MAX_PATH) conflict("A moved path would be too long.");
      this.sql.exec(
        `UPDATE entries SET path=? || substr(path,length(?)+1), parent=? || substr(parent,length(?)+1),
          rev=?, updatedAt=? WHERE org=? AND path>=? AND path<?`,
        to, path, to, path, stamp.rev, stamp.now, ...bounds
      );
    }
    this.sql.exec("UPDATE entries SET path=?,parent=?,rev=?,updatedAt=? WHERE org=? AND path=?",
      to, parent, stamp.rev, stamp.now, this.org, path);
    return entry(this.byPath(to)!);
  }

  remove(row: DriveRow) {
    if (row.dir && this.sql.exec("SELECT 1 FROM entries WHERE org=? AND parent=? LIMIT 1", this.org, row.path).toArray().length) {
      conflict("Directory is not empty.");
    }
    this.sql.exec("DELETE FROM entries WHERE org=? AND path=?", this.org, row.path);
    if (row.blob) this.sql.exec("INSERT INTO garbage VALUES (?)", row.blob);
    return { ok: true };
  }
}
