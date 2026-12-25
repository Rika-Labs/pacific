//! Cross-harness continual memory, skills, subagent profiles (`H = (ρ, G, K, M)`),
//! deterministic frozen startup snapshots, and atomic `/refine` edits with rollback.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use pacific_proto::{MemoryEntry, MemoryKind, MemoryScope, RefinementEvent};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MEMORY_DB_FILE: &str = "memory.sqlite3";
const IMMUTABLE_BASE_PATH: &str = "system/base";
const IMMUTABLE_BASE_ID: &str = "system:base";
const DEFAULT_LIST_LIMIT: usize = 100;
const SKILL_SUMMARY_MAX_CHARS: usize = 160;

/// Request payload for creating or updating a [`MemoryEntry`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertMemoryRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub kind: MemoryKind,
    pub scope: MemoryScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    pub path: String,
    pub title: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub metadata: serde_json::Value,
    #[serde(default)]
    pub source: String,
}

/// Filter criteria for [`MemoryStore::list`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MemoryFilter {
    pub kind: Option<MemoryKind>,
    pub scope: Option<MemoryScope>,
    pub scope_id: Option<String>,
    pub path_prefix: Option<String>,
    pub limit: usize,
}

/// Deterministically rendered, byte-stable startup memory snapshot injected once
/// at session start across all wrapped harnesses to keep prompt caches warm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenMemorySnapshot {
    pub markdown: String,
    pub sha256: String,
    pub entry_count: usize,
    pub truncated: bool,
}

/// Atomic operation applied as part of a `/refine` batch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum RefinementOp {
    Create(UpsertMemoryRequest),
    Update {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    Delete {
        id: String,
    },
}

/// Thread-safe SQLite store with FTS5 BM25 search, version history, and atomic
/// refinement rollback.
#[derive(Clone)]
pub struct MemoryStore {
    conn: Arc<Mutex<Connection>>,
}

impl MemoryStore {
    /// Opens or creates `{store_root}/memory.sqlite3`.
    pub fn open(store_root: &Path) -> Result<Self> {
        create_private_dir(store_root)
            .with_context(|| format!("failed to create store root {}", store_root.display()))?;
        tighten_dir_mode_0700(store_root, "memory store dir");
        let path = store_root.join(MEMORY_DB_FILE);
        precreate_private_sqlite_file(&path)
            .with_context(|| format!("failed to precreate memory db {}", path.display()))?;
        let conn = Connection::open(&path)
            .with_context(|| format!("failed to open memory db {}", path.display()))?;
        tighten_file_mode_0600(&path, "memory db");
        configure_connection(&conn)?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.init_schema()?;
        tighten_sqlite_sidecars(&path);
        Ok(store)
    }

    /// Creates an ephemeral in-memory SQLite store for unit tests.
    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("failed to open in-memory memory db")?;
        configure_connection(&conn)?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.init_schema()?;
        Ok(store)
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.lock();
        conn.execute_batch(
            "
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS memories (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                scope TEXT NOT NULL,
                scope_id TEXT,
                path TEXT NOT NULL,
                title TEXT NOT NULL,
                content TEXT NOT NULL,
                metadata_json TEXT NOT NULL,
                source TEXT NOT NULL,
                version INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );

            CREATE UNIQUE INDEX IF NOT EXISTS idx_memories_natural_key
                ON memories (kind, scope, COALESCE(scope_id, ''), path, title);

            CREATE INDEX IF NOT EXISTS idx_memories_scope
                ON memories (scope, scope_id, kind, path);

            CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                entry_id UNINDEXED,
                title,
                content,
                path,
                kind
            );

            CREATE TABLE IF NOT EXISTS memory_versions (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                entry_id TEXT NOT NULL,
                version INTEGER NOT NULL,
                kind TEXT NOT NULL,
                scope TEXT NOT NULL,
                scope_id TEXT,
                path TEXT NOT NULL,
                title TEXT NOT NULL,
                content TEXT NOT NULL,
                metadata_json TEXT NOT NULL,
                source TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                recorded_at_ms INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_memory_versions_entry
                ON memory_versions (entry_id, version DESC);

            CREATE TABLE IF NOT EXISTS refinements (
                id TEXT PRIMARY KEY,
                trigger_text TEXT NOT NULL,
                changes_json TEXT NOT NULL,
                evidence TEXT NOT NULL,
                outcome TEXT NOT NULL,
                rolled_back INTEGER NOT NULL DEFAULT 0,
                created_at_ms INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS refinement_snapshots (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                refinement_id TEXT NOT NULL,
                entry_id TEXT NOT NULL,
                previous_exists INTEGER NOT NULL,
                previous_json TEXT,
                FOREIGN KEY (refinement_id) REFERENCES refinements(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_refinement_snapshots_ref
                ON refinement_snapshots (refinement_id, seq DESC);
            ",
        )
        .context("failed to initialize memory schema")?;
        Ok(())
    }

    /// Creates or updates a [`MemoryEntry`] by `id` or natural key
    /// `(kind, scope, scope_id, path, title)`, preserving prior versions in
    /// `memory_versions`.
    pub fn upsert(&self, req: UpsertMemoryRequest) -> Result<MemoryEntry> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("failed to begin upsert tx")?;
        let entry = upsert_in_tx(&tx, req)?;
        tx.commit().context("failed to commit upsert tx")?;
        Ok(entry)
    }

    /// Retrieves a single memory entry by `id`.
    pub fn get(&self, id: &str) -> Result<Option<MemoryEntry>> {
        let conn = self.lock();
        get_entry(&conn, id)
    }

    /// Deletes a memory entry by `id`, recording its last version in
    /// `memory_versions`. Returns `true` if a row was deleted.
    pub fn delete(&self, id: &str) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("failed to begin delete tx")?;
        let deleted = delete_in_tx(&tx, id)?;
        tx.commit().context("failed to commit delete tx")?;
        Ok(deleted.is_some())
    }

    /// Lists memory entries matching `filter` in deterministic order.
    pub fn list(&self, filter: MemoryFilter) -> Result<Vec<MemoryEntry>> {
        let conn = self.lock();
        let limit = if filter.limit == 0 {
            DEFAULT_LIST_LIMIT
        } else {
            filter.limit
        };
        let mut sql = String::from(
            "SELECT id, kind, scope, scope_id, path, title, content, metadata_json, source, version, created_at_ms, updated_at_ms
             FROM memories WHERE 1=1",
        );
        let mut params_vec: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(kind) = filter.kind {
            sql.push_str(" AND kind = ?");
            params_vec.push(kind_slug(kind).to_owned().into());
        }
        if let Some(scope) = filter.scope {
            sql.push_str(" AND scope = ?");
            params_vec.push(scope_slug(scope).to_owned().into());
        }
        if let Some(scope_id) = filter.scope_id {
            sql.push_str(" AND COALESCE(scope_id, '') = ?");
            params_vec.push(scope_id.into());
        }
        if let Some(prefix) = filter.path_prefix {
            let escaped = escape_like(&prefix);
            sql.push_str(" AND path LIKE ? ESCAPE '\\'");
            params_vec.push(format!("{escaped}%").into());
        }
        sql.push_str(" ORDER BY CASE scope WHEN 'global' THEN 0 WHEN 'space' THEN 1 WHEN 'project' THEN 2 ELSE 3 END, kind ASC, path ASC, title ASC, id ASC LIMIT ?");
        params_vec.push((limit as i64).into());

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params_vec), row_to_entry)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Returns preserved historical versions of `entry_id` (newest first).
    pub fn list_versions(&self, entry_id: &str) -> Result<Vec<MemoryEntry>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT entry_id, kind, scope, scope_id, path, title, content, metadata_json, source, version, created_at_ms, updated_at_ms
             FROM memory_versions
             WHERE entry_id = ?1
             ORDER BY version DESC, seq DESC",
        )?;
        let rows = stmt
            .query_map(params![entry_id], row_to_entry)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Performs safely escaped FTS5 BM25-ranked search over `title`, `content`,
    /// `path`, and `kind`.
    pub fn search(
        &self,
        query: &str,
        kind: Option<MemoryKind>,
        scope: Option<MemoryScope>,
        scope_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>> {
        let Some(fts_query) = build_safe_fts_query(query) else {
            return Ok(Vec::new());
        };
        let limit = if limit == 0 { DEFAULT_LIST_LIMIT } else { limit };
        let conn = self.lock();

        let mut sql = String::from(
            "SELECT m.id, m.kind, m.scope, m.scope_id, m.path, m.title, m.content, m.metadata_json, m.source, m.version, m.created_at_ms, m.updated_at_ms
             FROM memories_fts f
             JOIN memories m ON m.id = f.entry_id
             WHERE memories_fts MATCH ?",
        );
        let mut params_vec: Vec<rusqlite::types::Value> = vec![fts_query.into()];
        if let Some(kind) = kind {
            sql.push_str(" AND m.kind = ?");
            params_vec.push(kind_slug(kind).to_owned().into());
        }
        if let Some(scope) = scope {
            sql.push_str(" AND m.scope = ?");
            params_vec.push(scope_slug(scope).to_owned().into());
        }
        if let Some(scope_id) = scope_id {
            sql.push_str(" AND COALESCE(m.scope_id, '') = ?");
            params_vec.push(scope_id.to_owned().into());
        }
        sql.push_str(" ORDER BY bm25(memories_fts) ASC, m.id ASC LIMIT ?");
        params_vec.push((limit as i64).into());

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params_vec), row_to_entry)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Builds a deterministically sorted, byte-stable Markdown snapshot combining
    /// Global → Space → Project entries for one-time startup injection across all
    /// wrapped harnesses.
    pub fn build_frozen_startup_snapshot(
        &self,
        space_id: Option<&str>,
        project_id: Option<&str>,
        max_chars: usize,
    ) -> Result<FrozenMemorySnapshot> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, kind, scope, scope_id, path, title, content, metadata_json, source, version, created_at_ms, updated_at_ms
             FROM memories
             WHERE scope = 'global'
                OR (scope = 'space' AND ?1 IS NOT NULL AND scope_id = ?1)
                OR (scope = 'project' AND ?2 IS NOT NULL AND scope_id = ?2)",
        )?;
        let mut entries = stmt
            .query_map(params![space_id, project_id], row_to_entry)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        entries.sort_by(|a, b| {
            scope_rank(a.scope)
                .cmp(&scope_rank(b.scope))
                .then_with(|| a.scope_id.cmp(&b.scope_id))
                .then_with(|| kind_rank(a.kind).cmp(&kind_rank(b.kind)))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a.id.cmp(&b.id))
        });

        const SNAPSHOT_HEADER: &str = "<!-- pacific:frozen-memory-snapshot -->\n";
        let mut scope_buckets: Vec<(String, Vec<&MemoryEntry>)> = Vec::new();
        for entry in &entries {
            let scope_key = match entry.scope {
                MemoryScope::Global => "Global".to_owned(),
                MemoryScope::Space => {
                    format!("Space: {}", entry.scope_id.as_deref().unwrap_or_default())
                }
                MemoryScope::Project => {
                    format!("Project: {}", entry.scope_id.as_deref().unwrap_or_default())
                }
                MemoryScope::Thread => continue,
            };
            if let Some((last_label, items)) = scope_buckets.last_mut()
                && *last_label == scope_key
            {
                items.push(entry);
            } else {
                scope_buckets.push((scope_key, vec![entry]));
            }
        }

        if scope_buckets.is_empty() {
            let markdown = String::new();
            let sha256 = sha256_hex(markdown.as_bytes());
            return Ok(FrozenMemorySnapshot {
                markdown,
                sha256,
                entry_count: 0,
                truncated: false,
            });
        }

        let full_parts: Vec<(String, usize)> = scope_buckets
            .iter()
            .map(|(label, items)| render_scope_bucket(label, items, None))
            .collect();
        let mut full = String::from(SNAPSHOT_HEADER);
        for (idx, (part, _)) in full_parts.iter().enumerate() {
            if idx > 0 {
                full.push('\n');
            }
            full.push_str(part);
        }

        if max_chars == 0 || full.chars().count() <= max_chars {
            let entry_count: usize = full_parts.iter().map(|(_, c)| *c).sum();
            let sha256 = sha256_hex(full.as_bytes());
            return Ok(FrozenMemorySnapshot {
                markdown: full,
                sha256,
                entry_count,
                truncated: false,
            });
        }

        let header_chars = SNAPSHOT_HEADER.chars().count();
        if max_chars <= header_chars {
            let markdown = String::new();
            let sha256 = sha256_hex(markdown.as_bytes());
            return Ok(FrozenMemorySnapshot {
                markdown,
                sha256,
                entry_count: 0,
                truncated: true,
            });
        }

        let sep_chars = scope_buckets.len().saturating_sub(1);
        let usable_budget = max_chars.saturating_sub(header_chars).saturating_sub(sep_chars);
        let demands: Vec<usize> = full_parts.iter().map(|(s, _)| s.chars().count()).collect();
        let budgets = allocate_fair_budgets(&demands, usable_budget);

        let mut rendered_buckets: Vec<String> = Vec::new();
        let mut included_count = 0usize;
        for ((label, items), budget) in scope_buckets.iter().zip(budgets.into_iter()) {
            let (bucket_md, count) = render_scope_bucket(label, items, Some(budget));
            if !bucket_md.is_empty() && count > 0 {
                rendered_buckets.push(bucket_md);
                included_count += count;
            }
        }

        let markdown = if rendered_buckets.is_empty() {
            String::new()
        } else {
            let mut out = String::from(SNAPSHOT_HEADER);
            for (idx, part) in rendered_buckets.iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                }
                out.push_str(part);
            }
            out
        };
        let sha256 = sha256_hex(markdown.as_bytes());
        Ok(FrozenMemorySnapshot {
            markdown,
            sha256,
            entry_count: included_count,
            truncated: true,
        })
    }

    /// Applies an atomic batch of `/refine` operations inside a single SQLite
    /// transaction, recording exact prior snapshots for instant rollback.
    pub fn apply_refinement(
        &self,
        trigger: &str,
        evidence: &str,
        outcome: &str,
        ops: Vec<RefinementOp>,
    ) -> Result<RefinementEvent> {
        if ops.is_empty() {
            bail!("refinement must contain at least one operation");
        }
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("failed to begin refinement tx")?;

        let refinement_id = uuid::Uuid::new_v4().to_string();
        let created_at = Utc::now();
        let created_at_ms = created_at.timestamp_millis();

        tx.execute(
            "INSERT INTO refinements (id, trigger_text, changes_json, evidence, outcome, rolled_back, created_at_ms)
             VALUES (?1, ?2, '[]', ?3, ?4, 0, ?5)",
            params![refinement_id, trigger, evidence, outcome, created_at_ms],
        )?;

        let mut changes = Vec::with_capacity(ops.len());
        for op in ops {
            match op {
                RefinementOp::Create(req) => {
                    ensure_mutable_target(req.id.as_deref(), &req.path, &req.metadata)?;
                    let previous = find_existing_for_upsert(&tx, &req)?;
                    if let Some(prev) = &previous {
                        ensure_mutable_entry(prev)?;
                    }
                    let created = upsert_in_tx(&tx, req)?;
                    record_snapshot(&tx, &refinement_id, &created.id, previous.as_ref())?;
                    changes.push(format!(
                        "create {}:{} ({}) v{}",
                        kind_slug(created.kind),
                        created.path,
                        created.id,
                        created.version
                    ));
                }
                RefinementOp::Update {
                    id,
                    path,
                    title,
                    content,
                    metadata,
                    source,
                } => {
                    let prev = get_entry(&tx, &id)?
                        .ok_or_else(|| anyhow!("refinement update target not found: {id}"))?;
                    ensure_mutable_entry(&prev)?;
                    let next_path = path.unwrap_or_else(|| prev.path.clone());
                    let next_metadata = metadata.unwrap_or_else(|| prev.metadata.clone());
                    ensure_mutable_target(Some(&id), &next_path, &next_metadata)?;
                    let req = UpsertMemoryRequest {
                        id: Some(id.clone()),
                        kind: prev.kind,
                        scope: prev.scope,
                        scope_id: prev.scope_id.clone(),
                        path: next_path,
                        title: title.unwrap_or_else(|| prev.title.clone()),
                        content: content.unwrap_or_else(|| prev.content.clone()),
                        metadata: next_metadata,
                        source: source.unwrap_or_else(|| "refine".to_owned()),
                    };
                    let updated = upsert_in_tx(&tx, req)?;
                    record_snapshot(&tx, &refinement_id, &id, Some(&prev))?;
                    changes.push(format!(
                        "update {}:{} ({}) v{}->v{}",
                        kind_slug(updated.kind),
                        updated.path,
                        updated.id,
                        prev.version,
                        updated.version
                    ));
                }
                RefinementOp::Delete { id } => {
                    let prev = get_entry(&tx, &id)?
                        .ok_or_else(|| anyhow!("refinement delete target not found: {id}"))?;
                    ensure_mutable_entry(&prev)?;
                    delete_in_tx(&tx, &id)?;
                    record_snapshot(&tx, &refinement_id, &id, Some(&prev))?;
                    changes.push(format!(
                        "delete {}:{} ({}) v{}",
                        kind_slug(prev.kind),
                        prev.path,
                        prev.id,
                        prev.version
                    ));
                }
            }
        }

        let changes_json = serde_json::to_string(&changes)?;
        tx.execute(
            "UPDATE refinements SET changes_json = ?1 WHERE id = ?2",
            params![changes_json, refinement_id],
        )?;
        tx.commit().context("failed to commit refinement tx")?;

        Ok(RefinementEvent {
            id: refinement_id,
            trigger: trigger.to_owned(),
            changes,
            evidence: evidence.to_owned(),
            outcome: outcome.to_owned(),
            rolled_back: false,
            created_at,
        })
    }

    /// Atomically restores every entry modified, created, or deleted by
    /// `refinement_id` to its exact prior state and marks `rolled_back = true`.
    pub fn rollback_refinement(&self, refinement_id: &str) -> Result<RefinementEvent> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("failed to begin rollback tx")?;

        let mut event: RefinementEvent = tx
            .query_row(
                "SELECT id, trigger_text, changes_json, evidence, outcome, rolled_back, created_at_ms
                 FROM refinements WHERE id = ?1",
                params![refinement_id],
                row_to_refinement,
            )
            .optional()?
            .ok_or_else(|| anyhow!("refinement not found: {refinement_id}"))?;

        if event.rolled_back {
            bail!("refinement {refinement_id} is already rolled back");
        }

        let snapshots = {
            let mut stmt = tx.prepare(
                "SELECT entry_id, previous_exists, previous_json
                 FROM refinement_snapshots
                 WHERE refinement_id = ?1
                 ORDER BY seq DESC",
            )?;
            stmt.query_map(params![refinement_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? != 0,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };

        for (entry_id, previous_exists, previous_json) in snapshots {
            tx.execute("DELETE FROM memories_fts WHERE entry_id = ?1", params![entry_id])?;
            if previous_exists {
                let raw = previous_json
                    .ok_or_else(|| anyhow!("missing snapshot payload for {entry_id}"))?;
                let prev: MemoryEntry = serde_json::from_str(&raw)?;
                let meta_json = serde_json::to_string(&prev.metadata)?;
                tx.execute(
                    "INSERT INTO memories (id, kind, scope, scope_id, path, title, content, metadata_json, source, version, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                     ON CONFLICT(id) DO UPDATE SET
                        kind = excluded.kind,
                        scope = excluded.scope,
                        scope_id = excluded.scope_id,
                        path = excluded.path,
                        title = excluded.title,
                        content = excluded.content,
                        metadata_json = excluded.metadata_json,
                        source = excluded.source,
                        version = excluded.version,
                        created_at_ms = excluded.created_at_ms,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        prev.id,
                        kind_slug(prev.kind),
                        scope_slug(prev.scope),
                        prev.scope_id,
                        prev.path,
                        prev.title,
                        prev.content,
                        meta_json,
                        prev.source,
                        prev.version as i64,
                        prev.created_at.timestamp_millis(),
                        prev.updated_at.timestamp_millis(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO memories_fts (entry_id, title, content, path, kind) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![prev.id, prev.title, prev.content, prev.path, kind_slug(prev.kind)],
                )?;
            } else {
                tx.execute("DELETE FROM memories WHERE id = ?1", params![entry_id])?;
            }
        }

        tx.execute(
            "UPDATE refinements SET rolled_back = 1 WHERE id = ?1",
            params![refinement_id],
        )?;
        tx.commit().context("failed to commit rollback tx")?;

        event.rolled_back = true;
        Ok(event)
    }

    /// Lists recorded `/refine` events (newest first).
    pub fn list_refinements(&self, limit: usize) -> Result<Vec<RefinementEvent>> {
        let limit = if limit == 0 { DEFAULT_LIST_LIMIT } else { limit };
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, trigger_text, changes_json, evidence, outcome, rolled_back, created_at_ms
             FROM refinements
             ORDER BY created_at_ms DESC, rowid DESC
             LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], row_to_refinement)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

fn tighten_dir_mode_0700(dir: &Path, label: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
            tracing::warn!(
                path = %dir.display(),
                error = %err,
                "failed to set 0o700 permissions on {label}"
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, label);
    }
}

fn precreate_private_sqlite_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn tighten_file_mode_0600(path: &Path, label: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to set 0o600 permissions on {label}"
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, label);
    }
}

fn tighten_sqlite_sidecars(db_path: &Path) {
    #[cfg(unix)]
    {
        let base = db_path.as_os_str();
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = base.to_os_string();
            sidecar.push(suffix);
            let sidecar_path = Path::new(&sidecar);
            if sidecar_path.exists() {
                tighten_file_mode_0600(sidecar_path, "memory db sidecar");
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
}

fn configure_connection(conn: &Connection) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .context("failed to set memory db busy_timeout")?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .context("failed to set memory db journal_mode")?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .context("failed to set memory db synchronous")?;
    Ok(())
}

fn normalize_memory_path(raw: &str) -> String {
    let s = raw.trim().replace('\\', "/").to_ascii_lowercase();
    let mut parts: Vec<&str> = Vec::new();
    for seg in s.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn is_immutable_id(id: &str) -> bool {
    id.trim().eq_ignore_ascii_case(IMMUTABLE_BASE_ID)
}

fn ensure_mutable_target(
    id: Option<&str>,
    path: &str,
    metadata: &serde_json::Value,
) -> Result<()> {
    if id.is_some_and(is_immutable_id) || normalize_memory_path(path) == IMMUTABLE_BASE_PATH {
        bail!("cannot mutate immutable base system prompt ({IMMUTABLE_BASE_PATH})");
    }
    if metadata.get("immutable").and_then(|v| v.as_bool()) == Some(true) {
        bail!("cannot mutate immutable memory entry");
    }
    Ok(())
}

fn ensure_mutable_entry(entry: &MemoryEntry) -> Result<()> {
    ensure_mutable_target(Some(&entry.id), &entry.path, &entry.metadata)
}

fn format_snapshot_item(item: &MemoryEntry) -> String {
    if item.kind == MemoryKind::Skill {
        let summary = skill_summary(item);
        format!("- **{}** (`{}`): {}\n", item.title, item.path, summary)
    } else {
        format!(
            "#### {} (`{}`)\n{}\n\n",
            item.title,
            item.path,
            item.content.trim()
        )
    }
}

fn render_scope_bucket(
    scope_label: &str,
    items: &[&MemoryEntry],
    budget_chars: Option<usize>,
) -> (String, usize) {
    let mut by_kind: BTreeMap<u8, Vec<&MemoryEntry>> = BTreeMap::new();
    for item in items {
        by_kind.entry(kind_rank(item.kind)).or_default().push(item);
    }

    let scope_header = format!("## {scope_label}\n");
    let scope_header_chars = scope_header.chars().count();
    let mut out = String::new();
    let mut out_chars = 0usize;
    let mut included = 0usize;
    let mut scope_header_emitted = false;

    for (k_rank, kind_items) in by_kind {
        let kind_hdr = format!("\n### {}\n", kind_heading(k_rank));
        let kind_hdr_chars = kind_hdr.chars().count();
        let mut kind_hdr_emitted = false;

        for item in kind_items {
            let rendered = format_snapshot_item(item);
            let rendered_chars = rendered.chars().count();
            let prefix_chars = (if !scope_header_emitted {
                scope_header_chars
            } else {
                0
            }) + (if !kind_hdr_emitted {
                kind_hdr_chars
            } else {
                0
            });

            if let Some(budget) = budget_chars
                && out_chars + prefix_chars + rendered_chars > budget
            {
                if included == 0 && out_chars + prefix_chars < budget {
                    let avail = budget - out_chars - prefix_chars;
                    let clipped = clip_entry_to_chars(&rendered, avail);
                    if !clipped.is_empty() {
                        if !scope_header_emitted {
                            out.push_str(&scope_header);
                            out_chars += scope_header_chars;
                            scope_header_emitted = true;
                        }
                        if !kind_hdr_emitted {
                            out.push_str(&kind_hdr);
                            out_chars += kind_hdr_chars;
                            kind_hdr_emitted = true;
                        }
                        out_chars += clipped.chars().count();
                        out.push_str(&clipped);
                        included += 1;
                    }
                }
                continue;
            }

            if !scope_header_emitted {
                out.push_str(&scope_header);
                out_chars += scope_header_chars;
                scope_header_emitted = true;
            }
            if !kind_hdr_emitted {
                out.push_str(&kind_hdr);
                out_chars += kind_hdr_chars;
                kind_hdr_emitted = true;
            }
            out.push_str(&rendered);
            out_chars += rendered_chars;
            included += 1;
        }
    }
    (out, included)
}

fn clip_entry_to_chars(rendered: &str, max_chars: usize) -> String {
    if max_chars < 4 {
        return String::new();
    }
    let count = rendered.chars().count();
    if count <= max_chars {
        return rendered.to_owned();
    }
    let body: String = rendered.chars().take(max_chars - 2).collect();
    let trimmed = body.trim_end();
    if trimmed.is_empty() {
        return String::new();
    }
    format!("{trimmed}…\n")
}

fn allocate_fair_budgets(demands: &[usize], total_budget: usize) -> Vec<usize> {
    let n = demands.len();
    let mut alloc = vec![0usize; n];
    if n == 0 || total_budget == 0 {
        return alloc;
    }
    let mut remaining = total_budget;
    let mut unsatisfied: Vec<usize> = (0..n).collect();
    while !unsatisfied.is_empty() && remaining > 0 {
        let share = remaining / unsatisfied.len();
        if share == 0 {
            for &idx in unsatisfied.iter().take(remaining) {
                alloc[idx] += 1;
            }
            break;
        }
        let mut next_unsatisfied = Vec::new();
        let mut progressed = false;
        for &idx in &unsatisfied {
            let need = demands[idx].saturating_sub(alloc[idx]);
            if need <= share {
                alloc[idx] += need;
                remaining = remaining.saturating_sub(need);
                progressed = true;
            } else {
                alloc[idx] += share;
                remaining = remaining.saturating_sub(share);
                next_unsatisfied.push(idx);
            }
        }
        if !progressed {
            for &idx in next_unsatisfied.iter().take(remaining) {
                alloc[idx] += 1;
            }
            break;
        }
        unsatisfied = next_unsatisfied;
    }
    alloc
}

fn find_existing_for_upsert(
    tx: &rusqlite::Transaction<'_>,
    req: &UpsertMemoryRequest,
) -> Result<Option<MemoryEntry>> {
    if let Some(id) = req.id.as_deref().filter(|s| !s.is_empty())
        && let Some(entry) = get_entry(tx, id)?
    {
        return Ok(Some(entry));
    }
    let scope_id = req.scope_id.as_deref().unwrap_or("");
    tx.query_row(
        "SELECT id, kind, scope, scope_id, path, title, content, metadata_json, source, version, created_at_ms, updated_at_ms
         FROM memories
         WHERE kind = ?1 AND scope = ?2 AND COALESCE(scope_id, '') = ?3 AND path = ?4 AND title = ?5",
        params![
            kind_slug(req.kind),
            scope_slug(req.scope),
            scope_id,
            req.path,
            req.title
        ],
        row_to_entry,
    )
    .optional()
    .map_err(Into::into)
}

fn upsert_in_tx(tx: &rusqlite::Transaction<'_>, req: UpsertMemoryRequest) -> Result<MemoryEntry> {
    if req.path.trim().is_empty() {
        bail!("memory path must not be empty");
    }
    if req.title.trim().is_empty() {
        bail!("memory title must not be empty");
    }
    ensure_mutable_target(req.id.as_deref(), &req.path, &req.metadata)?;
    let existing = find_existing_for_upsert(tx, &req)?;
    if let Some(prev) = &existing {
        ensure_mutable_entry(prev)?;
    }
    let now_ms = Utc::now().timestamp_millis();
    let source = if req.source.trim().is_empty() {
        "manual".to_owned()
    } else {
        req.source
    };
    let meta_json = serde_json::to_string(&req.metadata)?;

    let (id, version, created_at_ms) = if let Some(prev) = existing {
        insert_version_row(tx, &prev, now_ms)?;
        (
            prev.id,
            prev.version.saturating_add(1),
            prev.created_at.timestamp_millis(),
        )
    } else {
        let id = req
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        (id, 1, now_ms)
    };

    tx.execute(
        "INSERT INTO memories (id, kind, scope, scope_id, path, title, content, metadata_json, source, version, created_at_ms, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(id) DO UPDATE SET
            kind = excluded.kind,
            scope = excluded.scope,
            scope_id = excluded.scope_id,
            path = excluded.path,
            title = excluded.title,
            content = excluded.content,
            metadata_json = excluded.metadata_json,
            source = excluded.source,
            version = excluded.version,
            updated_at_ms = excluded.updated_at_ms",
        params![
            id,
            kind_slug(req.kind),
            scope_slug(req.scope),
            req.scope_id,
            req.path,
            req.title,
            req.content,
            meta_json,
            source,
            version as i64,
            created_at_ms,
            now_ms,
        ],
    )?;

    tx.execute("DELETE FROM memories_fts WHERE entry_id = ?1", params![id])?;
    tx.execute(
        "INSERT INTO memories_fts (entry_id, title, content, path, kind) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, req.title, req.content, req.path, kind_slug(req.kind)],
    )?;

    Ok(MemoryEntry {
        id,
        kind: req.kind,
        scope: req.scope,
        scope_id: req.scope_id,
        path: req.path,
        title: req.title,
        content: req.content,
        metadata: req.metadata,
        source,
        version,
        created_at: ms_to_dt(created_at_ms),
        updated_at: ms_to_dt(now_ms),
    })
}

fn delete_in_tx(tx: &rusqlite::Transaction<'_>, id: &str) -> Result<Option<MemoryEntry>> {
    if is_immutable_id(id) {
        bail!("cannot mutate immutable base system prompt ({IMMUTABLE_BASE_PATH})");
    }
    let Some(prev) = get_entry(tx, id)? else {
        return Ok(None);
    };
    ensure_mutable_entry(&prev)?;
    insert_version_row(tx, &prev, Utc::now().timestamp_millis())?;
    tx.execute("DELETE FROM memories_fts WHERE entry_id = ?1", params![id])?;
    tx.execute("DELETE FROM memories WHERE id = ?1", params![id])?;
    Ok(Some(prev))
}

fn insert_version_row(
    tx: &rusqlite::Transaction<'_>,
    entry: &MemoryEntry,
    recorded_at_ms: i64,
) -> Result<()> {
    let meta_json = serde_json::to_string(&entry.metadata)?;
    tx.execute(
        "INSERT INTO memory_versions (entry_id, version, kind, scope, scope_id, path, title, content, metadata_json, source, created_at_ms, updated_at_ms, recorded_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            entry.id,
            entry.version as i64,
            kind_slug(entry.kind),
            scope_slug(entry.scope),
            entry.scope_id,
            entry.path,
            entry.title,
            entry.content,
            meta_json,
            entry.source,
            entry.created_at.timestamp_millis(),
            entry.updated_at.timestamp_millis(),
            recorded_at_ms,
        ],
    )?;
    Ok(())
}

fn record_snapshot(
    tx: &rusqlite::Transaction<'_>,
    refinement_id: &str,
    entry_id: &str,
    previous: Option<&MemoryEntry>,
) -> Result<()> {
    let (exists, json) = match previous {
        Some(prev) => (1i64, Some(serde_json::to_string(prev)?)),
        None => (0i64, None),
    };
    tx.execute(
        "INSERT INTO refinement_snapshots (refinement_id, entry_id, previous_exists, previous_json)
         VALUES (?1, ?2, ?3, ?4)",
        params![refinement_id, entry_id, exists, json],
    )?;
    Ok(())
}

fn get_entry(conn: &Connection, id: &str) -> Result<Option<MemoryEntry>> {
    conn.query_row(
        "SELECT id, kind, scope, scope_id, path, title, content, metadata_json, source, version, created_at_ms, updated_at_ms
         FROM memories WHERE id = ?1",
        params![id],
        row_to_entry,
    )
    .optional()
    .map_err(Into::into)
}

fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryEntry> {
    let kind_str: String = row.get(1)?;
    let scope_str: String = row.get(2)?;
    let meta_json: String = row.get(7)?;
    let metadata = serde_json::from_str(&meta_json).unwrap_or(serde_json::Value::Null);
    let version = row.get::<_, i64>(9)?.max(0) as u64;
    let created_ms: i64 = row.get(10)?;
    let updated_ms: i64 = row.get(11)?;
    Ok(MemoryEntry {
        id: row.get(0)?,
        kind: parse_kind(&kind_str),
        scope: parse_scope(&scope_str),
        scope_id: row.get(3)?,
        path: row.get(4)?,
        title: row.get(5)?,
        content: row.get(6)?,
        metadata,
        source: row.get(8)?,
        version,
        created_at: ms_to_dt(created_ms),
        updated_at: ms_to_dt(updated_ms),
    })
}

fn row_to_refinement(row: &rusqlite::Row<'_>) -> rusqlite::Result<RefinementEvent> {
    let changes_json: String = row.get(2)?;
    let changes = serde_json::from_str(&changes_json).unwrap_or_default();
    let created_ms: i64 = row.get(6)?;
    Ok(RefinementEvent {
        id: row.get(0)?,
        trigger: row.get(1)?,
        changes,
        evidence: row.get(3)?,
        outcome: row.get(4)?,
        rolled_back: row.get::<_, i64>(5)? != 0,
        created_at: ms_to_dt(created_ms),
    })
}

fn build_safe_fts_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

fn skill_summary(entry: &MemoryEntry) -> String {
    if let Some(s) = entry.metadata.get("summary").and_then(|v| v.as_str()) {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return truncate_chars(trimmed, SKILL_SUMMARY_MAX_CHARS);
        }
    }
    let first_line = entry
        .content
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("---"))
        .unwrap_or("Skill available on demand");
    truncate_chars(first_line, SKILL_SUMMARY_MAX_CHARS)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn ms_to_dt(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_else(Utc::now)
}

fn kind_slug(kind: MemoryKind) -> &'static str {
    match kind {
        MemoryKind::Prompt => "prompt",
        MemoryKind::Memory => "memory",
        MemoryKind::Skill => "skill",
        MemoryKind::Subagent => "subagent",
    }
}

fn parse_kind(s: &str) -> MemoryKind {
    match s {
        "prompt" => MemoryKind::Prompt,
        "memory" => MemoryKind::Memory,
        "skill" => MemoryKind::Skill,
        "subagent" => MemoryKind::Subagent,
        _ => MemoryKind::Memory,
    }
}

fn scope_slug(scope: MemoryScope) -> &'static str {
    match scope {
        MemoryScope::Global => "global",
        MemoryScope::Space => "space",
        MemoryScope::Project => "project",
        MemoryScope::Thread => "thread",
    }
}

fn parse_scope(s: &str) -> MemoryScope {
    match s {
        "global" => MemoryScope::Global,
        "space" => MemoryScope::Space,
        "project" => MemoryScope::Project,
        "thread" => MemoryScope::Thread,
        _ => MemoryScope::Thread,
    }
}

fn scope_rank(scope: MemoryScope) -> u8 {
    match scope {
        MemoryScope::Global => 0,
        MemoryScope::Space => 1,
        MemoryScope::Project => 2,
        MemoryScope::Thread => 3,
    }
}

fn kind_rank(kind: MemoryKind) -> u8 {
    match kind {
        MemoryKind::Prompt => 0,
        MemoryKind::Memory => 1,
        MemoryKind::Skill => 2,
        MemoryKind::Subagent => 3,
    }
}

fn kind_heading(rank: u8) -> &'static str {
    match rank {
        0 => "Prompt Notes",
        1 => "Memories",
        2 => "Skills",
        _ => "Subagent Profiles",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(
        kind: MemoryKind,
        scope: MemoryScope,
        scope_id: Option<&str>,
        path: &str,
        title: &str,
        content: &str,
    ) -> UpsertMemoryRequest {
        UpsertMemoryRequest {
            id: None,
            kind,
            scope,
            scope_id: scope_id.map(str::to_owned),
            path: path.into(),
            title: title.into(),
            content: content.into(),
            metadata: serde_json::Value::Null,
            source: "test".into(),
        }
    }

    #[test]
    fn memory_crud_versioning_and_fts5_search() {
        let store = MemoryStore::in_memory().unwrap();

        let created = store
            .upsert(req(
                MemoryKind::Memory,
                MemoryScope::Project,
                Some("proj-1"),
                "notes/cargo.md",
                "Cargo PATH tip",
                "Always prepend HOME cargo bin before running cargo test.",
            ))
            .unwrap();
        assert_eq!(created.version, 1);

        let updated = store
            .upsert(req(
                MemoryKind::Memory,
                MemoryScope::Project,
                Some("proj-1"),
                "notes/cargo.md",
                "Cargo PATH tip",
                "Prepend $HOME/.cargo/bin to PATH and prefer targeted cargo test -p runs.",
            ))
            .unwrap();
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.version, 2);

        let versions = store.list_versions(&created.id).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].version, 1);
        assert!(versions[0].content.contains("cargo test."));

        // Add unrelated skill to test FTS5 ranking + filtering.
        store
            .upsert(req(
                MemoryKind::Skill,
                MemoryScope::Global,
                None,
                "skills/debug.md",
                "Debugger",
                "Use tracing logs and minimal reproducers for async bugs.",
            ))
            .unwrap();

        let hits = store
            .search("cargo targeted", Some(MemoryKind::Memory), None, None, 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, created.id);

        // Special FTS5 syntax chars must not throw errors.
        let safe = store.search("NOT OR (\"unterminated", None, None, None, 10).unwrap();
        assert!(safe.is_empty());

        let listed = store
            .list(MemoryFilter {
                path_prefix: Some("notes/".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(listed.len(), 1);

        assert!(store.delete(&created.id).unwrap());
        assert!(store.get(&created.id).unwrap().is_none());
        assert!(!store.delete(&created.id).unwrap());
    }

    #[test]
    fn frozen_startup_snapshot_is_deterministic_and_progressive() {
        let store_a = MemoryStore::in_memory().unwrap();
        let store_b = MemoryStore::in_memory().unwrap();

        let mut skill = req(
            MemoryKind::Skill,
            MemoryScope::Global,
            None,
            "skills/rust-check.md",
            "Rust Check",
            "Run targeted clippy and tests.\n\nVERY_LONG_SKILL_BODY_SHOULD_NOT_LEAK",
        );
        skill.id = Some("skill-1".into());
        skill.metadata = serde_json::json!({ "summary": "Targeted clippy and test recipe." });

        let mut global_prompt = req(
            MemoryKind::Prompt,
            MemoryScope::Global,
            None,
            "prompts/prefix.md",
            "Prefix Discipline",
            "Keep system prompts frozen for cache hit rate.",
        );
        global_prompt.id = Some("prompt-1".into());

        let mut space_mem = req(
            MemoryKind::Memory,
            MemoryScope::Space,
            Some("space-1"),
            "mem/arch.md",
            "Architecture",
            "CRDT docs live in docs.sqlite3.",
        );
        space_mem.id = Some("mem-space-1".into());

        let mut proj_agent = req(
            MemoryKind::Subagent,
            MemoryScope::Project,
            Some("proj-1"),
            "agents/reviewer.md",
            "Blind Reviewer",
            "Review diffs without author reasoning.",
        );
        proj_agent.id = Some("agent-1".into());

        let mut thread_only = req(
            MemoryKind::Memory,
            MemoryScope::Thread,
            Some("chat-9"),
            "mem/ephemeral.md",
            "Ephemeral",
            "Should never appear in startup snapshot.",
        );
        thread_only.id = Some("thread-1".into());

        // Insert in opposite orders into two independent stores.
        for e in [&skill, &global_prompt, &space_mem, &proj_agent, &thread_only] {
            store_a.upsert(e.clone()).unwrap();
        }
        for e in [&thread_only, &proj_agent, &space_mem, &global_prompt, &skill] {
            store_b.upsert(e.clone()).unwrap();
        }

        let snap_a = store_a
            .build_frozen_startup_snapshot(Some("space-1"), Some("proj-1"), 0)
            .unwrap();
        let snap_b = store_b
            .build_frozen_startup_snapshot(Some("space-1"), Some("proj-1"), 0)
            .unwrap();

        assert_eq!(snap_a.markdown, snap_b.markdown);
        assert_eq!(snap_a.sha256, snap_b.sha256);
        assert_eq!(snap_a.entry_count, 4);
        assert!(!snap_a.truncated);
        assert!(snap_a.markdown.contains("Targeted clippy and test recipe."));
        assert!(!snap_a.markdown.contains("VERY_LONG_SKILL_BODY_SHOULD_NOT_LEAK"));
        assert!(!snap_a.markdown.contains("Should never appear"));

        // Verify scope ordering: Global < Space < Project.
        let g_pos = snap_a.markdown.find("## Global").unwrap();
        let s_pos = snap_a.markdown.find("## Space: space-1").unwrap();
        let p_pos = snap_a.markdown.find("## Project: proj-1").unwrap();
        assert!(g_pos < s_pos && s_pos < p_pos);
    }

    #[test]
    fn refine_apply_and_exact_rollback_restores_created_updated_and_deleted() {
        let store = MemoryStore::in_memory().unwrap();
        let e_update = store
            .upsert(req(
                MemoryKind::Memory,
                MemoryScope::Global,
                None,
                "mem/a.md",
                "Entry A",
                "original A",
            ))
            .unwrap();
        let e_delete = store
            .upsert(req(
                MemoryKind::Prompt,
                MemoryScope::Global,
                None,
                "prompts/b.md",
                "Entry B",
                "original B",
            ))
            .unwrap();

        // Immutable base system prompt must be rejected atomically.
        assert!(
            store
                .apply_refinement(
                    "bad",
                    "test",
                    "reject",
                    vec![RefinementOp::Create(req(
                        MemoryKind::Prompt,
                        MemoryScope::Global,
                        None,
                        IMMUTABLE_BASE_PATH,
                        "Base",
                        "tamper",
                    ))],
                )
                .is_err()
        );

        let mut new_req = req(
            MemoryKind::Skill,
            MemoryScope::Global,
            None,
            "skills/c.md",
            "Entry C",
            "created by refine",
        );
        new_req.id = Some("refined-c".into());

        let refined = store
            .apply_refinement(
                "doom-loop-pattern",
                "3 retries in run-9",
                "accepted",
                vec![
                    RefinementOp::Update {
                        id: e_update.id.clone(),
                        path: None,
                        title: None,
                        content: Some("refined A".into()),
                        metadata: None,
                        source: None,
                    },
                    RefinementOp::Delete {
                        id: e_delete.id.clone(),
                    },
                    RefinementOp::Create(new_req),
                ],
            )
            .unwrap();
        assert!(!refined.rolled_back);
        assert_eq!(refined.changes.len(), 3);
        assert_eq!(store.get(&e_update.id).unwrap().unwrap().content, "refined A");
        assert_eq!(store.get(&e_update.id).unwrap().unwrap().version, 2);
        assert!(store.get(&e_delete.id).unwrap().is_none());
        assert!(store.get("refined-c").unwrap().is_some());

        let rolled = store.rollback_refinement(&refined.id).unwrap();
        assert!(rolled.rolled_back);

        // Exact prior versions and content restored; created entry removed.
        let restored_a = store.get(&e_update.id).unwrap().unwrap();
        assert_eq!(restored_a.content, "original A");
        assert_eq!(restored_a.version, 1);

        let restored_b = store.get(&e_delete.id).unwrap().unwrap();
        assert_eq!(restored_b.content, "original B");
        assert_eq!(restored_b.version, 1);

        assert!(store.get("refined-c").unwrap().is_none());

        // FTS5 index stays consistent after rollback.
        assert_eq!(
            store.search("original B", None, None, None, 5).unwrap().len(),
            1
        );
        assert!(store.search("created by refine", None, None, None, 5).unwrap().is_empty());

        // Double rollback is rejected.
        assert!(store.rollback_refinement(&refined.id).is_err());
        assert_eq!(store.list_refinements(10).unwrap().len(), 1);
    }

    #[test]
    fn disk_persistence_reopens_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let id = {
            let store = MemoryStore::open(dir.path()).unwrap();
            store
                .upsert(req(
                    MemoryKind::Memory,
                    MemoryScope::Global,
                    None,
                    "mem/persist.md",
                    "Persisted",
                    "survives reopen",
                ))
                .unwrap()
                .id
        };
        let reopened = MemoryStore::open(dir.path()).unwrap();
        assert_eq!(reopened.get(&id).unwrap().unwrap().content, "survives reopen");
    }

    #[test]
    fn direct_upsert_and_delete_block_normalized_immutable_targets() {
        let store = MemoryStore::in_memory().unwrap();
        for bad_path in [
            "system/base",
            "./system/base",
            "/system/base",
            "SYSTEM/BASE",
            "  ./System/Base  ",
            "system/foo/../base",
        ] {
            assert!(
                store
                    .upsert(req(
                        MemoryKind::Prompt,
                        MemoryScope::Global,
                        None,
                        bad_path,
                        "Base",
                        "tamper",
                    ))
                    .is_err(),
                "expected path `{bad_path}` to be rejected"
            );
        }

        let mut bad_id = req(
            MemoryKind::Prompt,
            MemoryScope::Global,
            None,
            "prompts/ok.md",
            "Ok",
            "tamper",
        );
        bad_id.id = Some("SYSTEM:BASE".into());
        assert!(store.upsert(bad_id).is_err());
        assert!(store.delete("system:base").is_err());
        assert!(store.delete("SYSTEM:BASE").is_err());

        let mut bad_meta = req(
            MemoryKind::Memory,
            MemoryScope::Global,
            None,
            "mem/locked.md",
            "Locked",
            "cannot stamp immutable",
        );
        bad_meta.metadata = serde_json::json!({ "immutable": true });
        assert!(store.upsert(bad_meta).is_err());

        // Pre-existing immutable entry inserted directly in DB cannot be overwritten or deleted.
        {
            let conn = store.lock();
            conn.execute(
                "INSERT INTO memories (id, kind, scope, scope_id, path, title, content, metadata_json, source, version, created_at_ms, updated_at_ms)
                 VALUES ('imm-1', 'memory', 'global', NULL, 'mem/prelocked.md', 'Prelocked', 'original', '{\"immutable\":true}', 'system', 1, 0, 0)",
                [],
            )
            .unwrap();
        }
        let mut overwrite = req(
            MemoryKind::Memory,
            MemoryScope::Global,
            None,
            "mem/prelocked.md",
            "Prelocked",
            "overwritten",
        );
        overwrite.id = Some("imm-1".into());
        assert!(store.upsert(overwrite).is_err());
        assert!(store.delete("imm-1").is_err());
    }

    #[test]
    fn truncated_frozen_snapshot_preserves_space_and_project_and_counts_accurately() {
        let store = MemoryStore::in_memory().unwrap();
        store
            .upsert(req(
                MemoryKind::Memory,
                MemoryScope::Global,
                None,
                "mem/giant.md",
                "Giant Global",
                &"G".repeat(5_000),
            ))
            .unwrap();
        store
            .upsert(req(
                MemoryKind::Memory,
                MemoryScope::Space,
                Some("sp-1"),
                "mem/space.md",
                "Space Rule",
                "SPACE_SENTINEL",
            ))
            .unwrap();
        store
            .upsert(req(
                MemoryKind::Memory,
                MemoryScope::Project,
                Some("proj-1"),
                "mem/proj.md",
                "Project Rule",
                "PROJECT_SENTINEL",
            ))
            .unwrap();

        let snap = store
            .build_frozen_startup_snapshot(Some("sp-1"), Some("proj-1"), 400)
            .unwrap();
        assert!(snap.truncated);
        assert!(snap.markdown.chars().count() <= 400);
        assert!(snap.markdown.contains("SPACE_SENTINEL"));
        assert!(snap.markdown.contains("PROJECT_SENTINEL"));
        assert_eq!(snap.entry_count, 3);
    }

    #[cfg(unix)]
    #[test]
    fn open_sets_private_dir_db_and_sidecar_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let store_dir = tmp.path().join("private-memory");
        std::fs::create_dir_all(&store_dir).unwrap();
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _store = MemoryStore::open(&store_dir).unwrap();
        assert_eq!(
            std::fs::metadata(&store_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let db_path = store_dir.join(MEMORY_DB_FILE);
        assert_eq!(
            std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        for suffix in ["-wal", "-shm"] {
            let sidecar = store_dir.join(format!("{MEMORY_DB_FILE}{suffix}"));
            if sidecar.exists() {
                assert_eq!(
                    std::fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
    }
}
