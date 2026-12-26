//! Local SQLite FTS5 + file-touch reverse index and space discovery for Pacific threads.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, OnceLock};

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use pacific_doc::{MessagePart, SessionMessageEntry};
use pacific_proto::{
    Device, HarnessId, Session, Space, SpaceDiscoveryItem, Thread, ThreadIndicator,
    ThreadIsolation, ThreadSearchHit, ToolCall, thread_indicator,
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// Filename of the SQLite search index stored under a profile's `store_root`.
pub const SEARCH_INDEX_FILENAME: &str = "search.sqlite3";

/// Git commit trailer key linking commits back to Pacific thread IDs.
pub const THREAD_COMMIT_TRAILER_KEY: &str = "Pacific-Thread-ID";

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS threads_meta (
    chat_id TEXT PRIMARY KEY,
    title TEXT,
    device_id TEXT NOT NULL,
    space_id TEXT,
    project_name TEXT,
    repo_id TEXT,
    status TEXT NOT NULL,
    harness TEXT,
    model TEXT,
    parent_chat_id TEXT,
    root_chat_id TEXT,
    depth INTEGER NOT NULL DEFAULT 0,
    tree_path TEXT,
    isolation TEXT,
    labels_json TEXT NOT NULL DEFAULT '[]',
    branch TEXT,
    commit_shas_json TEXT NOT NULL DEFAULT '[]',
    pr_numbers_json TEXT NOT NULL DEFAULT '[]',
    archived INTEGER NOT NULL DEFAULT 0,
    child_count INTEGER NOT NULL DEFAULT 0,
    last_activity_ms INTEGER,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_threads_meta_parent ON threads_meta(parent_chat_id);
CREATE INDEX IF NOT EXISTS idx_threads_meta_root ON threads_meta(root_chat_id);
CREATE INDEX IF NOT EXISTS idx_threads_meta_space ON threads_meta(space_id);
CREATE INDEX IF NOT EXISTS idx_threads_meta_repo ON threads_meta(repo_id);
CREATE INDEX IF NOT EXISTS idx_threads_meta_activity ON threads_meta(last_activity_ms DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS threads_fts USING fts5(
    chat_id UNINDEXED,
    title,
    body,
    tools_summary,
    labels,
    tokenize='porter unicode61'
);

CREATE TABLE IF NOT EXISTS thread_files (
    chat_id TEXT NOT NULL,
    repo_id TEXT,
    rel_path TEXT NOT NULL,
    op TEXT NOT NULL,
    commit_sha TEXT,
    last_touched_ms INTEGER NOT NULL,
    PRIMARY KEY (chat_id, rel_path, op)
);

CREATE INDEX IF NOT EXISTS idx_thread_files_rel_path ON thread_files(rel_path);
CREATE INDEX IF NOT EXISTS idx_thread_files_chat_id ON thread_files(chat_id);

CREATE TABLE IF NOT EXISTS space_summaries (
    space_id TEXT PRIMARY KEY,
    path TEXT NOT NULL,
    mtime_ms INTEGER NOT NULL,
    summary TEXT NOT NULL
);
"#;

/// Thread-safe local SQLite FTS5 + file-touch reverse index.
#[derive(Clone)]
pub struct SearchIndex {
    conn: Arc<Mutex<Connection>>,
}

impl SearchIndex {
    /// Opens or creates `search.sqlite3` under `store_root` with WAL mode enabled.
    pub fn open(store_root: &Path) -> Result<Self> {
        create_private_dir(store_root)
            .with_context(|| format!("create search index dir {}", store_root.display()))?;
        tighten_dir_mode_0700(store_root, "search index dir");
        let path = store_root.join(SEARCH_INDEX_FILENAME);
        precreate_private_sqlite_file(&path)
            .with_context(|| format!("precreate search index {}", path.display()))?;
        let conn = Connection::open(&path)
            .with_context(|| format!("open search index {}", path.display()))?;
        tighten_file_mode_0600(&path, "search index");
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let index = Self::init(conn)?;
        tighten_sqlite_sidecars(&path);
        Ok(index)
    }

    /// Creates an isolated in-memory index (primarily for unit tests).
    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("open in-memory search index")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        // The index only copies what threads hold, so one with an old column is built again.
        let outdated = conn
            .prepare("SELECT 1 FROM pragma_table_info('threads_fts') WHERE name = 'artifacts_summary'")?
            .exists([])?;
        if outdated {
            conn.execute_batch("DROP TABLE threads_fts;")
                .context("drop outdated search index")?;
        }
        conn.execute_batch(SCHEMA_SQL)
            .context("initialize search index schema")?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Indexes or updates a chat's metadata, full-text transcript content, file touches,
    /// referenced commit SHAs, and PR numbers.
    #[allow(clippy::too_many_arguments)]
    pub fn index_chat(
        &self,
        chat: &Thread,
        status: &str,
        project_name: Option<&str>,
        repo_id: Option<&str>,
        child_count: usize,
        entries: &[SessionMessageEntry],
    ) -> Result<()> {
        let cwd_prefix = chat.cwd.as_deref();
        let mut body_parts: Vec<String> = Vec::new();
        let mut tools_parts: Vec<String> = Vec::new();
        let mut touches: HashMap<(String, String), i64> = HashMap::new();
        let mut commit_shas: HashSet<String> = HashSet::new();
        let mut pr_numbers: HashSet<String> = HashSet::new();

        if let Some(ctx) = &chat.source_context
            && let Some(sha) = ctx.head_sha.as_deref()
        {
            let trimmed = sha.trim().to_ascii_lowercase();
            if is_hex_sha(&trimmed) {
                commit_shas.insert(trimmed);
            }
        }
        if let Some(title) = chat.title.as_deref() {
            extract_refs(title, &mut commit_shas, &mut pr_numbers);
        }
        let space = chat.is_coordinator();
        let preview = chat.last_message_preview.as_deref()
            .filter(|text| !space || !pacific_proto::agent_messages::is_internal_preview(text));
        if let Some(preview) = preview {
            extract_refs(preview, &mut commit_shas, &mut pr_numbers);
        }

        for entry in entries {
            if space && entry.is_internal_prompt() {
                continue;
            }
            let entry_ts = entry.created_at;
            for part in entry.parts.iter().filter(|p| !p.id().starts_with(pacific_proto::proposed_plan::LINK_PART)) {
                match part {
                    MessagePart::Text { id, text } => {
                        if space && entry.role == pacific_doc::MessageRole::Assistant
                            && !pacific_proto::delegation::is_space_reply(id)
                        {
                            continue;
                        }
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            let visible = if entry.role == pacific_doc::MessageRole::Assistant {
                                pacific_proto::proposed_plan::parse(text, false).visible
                            } else {
                                std::borrow::Cow::Borrowed(text.as_str())
                            };
                            body_parts.push(visible.trim().to_owned());
                            extract_refs(&visible, &mut commit_shas, &mut pr_numbers);
                        }
                    }
                    MessagePart::Error { message, .. } => {
                        let trimmed = message.trim();
                        if !trimmed.is_empty() {
                            body_parts.push(trimmed.to_owned());
                            extract_refs(trimmed, &mut commit_shas, &mut pr_numbers);
                        }
                    }
                    MessagePart::Tool {
                        call,
                        output,
                        diff,
                        is_error,
                        exit_code,
                        ..
                    } => {
                        if let Some((path, op)) = extract_tool_file_touch(call, cwd_prefix) {
                            let slot = touches.entry((path, op.to_owned())).or_insert(entry_ts);
                            if entry_ts > *slot {
                                *slot = entry_ts;
                            }
                        }
                        if let Some(diff) = diff {
                            let rel = normalize_touch_path(&diff.path, cwd_prefix);
                            if !rel.is_empty() {
                                let slot =
                                    touches.entry((rel, "edit".to_owned())).or_insert(entry_ts);
                                if entry_ts > *slot {
                                    *slot = entry_ts;
                                }
                            }
                        }
                        // Keep the file touch index for coordination, but don't expose
                        // tool calls, arguments or results through Space search.
                        if space {
                            continue;
                        }
                        tools_parts.push(format_tool_summary(call, *is_error, *exit_code));
                        if let Some(out) = output.as_deref() {
                            let trimmed = out.trim();
                            if !trimmed.is_empty() {
                                let clipped = clip_chars(trimmed, 400);
                                tools_parts.push(clipped);
                                extract_refs(trimmed, &mut commit_shas, &mut pr_numbers);
                            }
                        }
                    }
                    MessagePart::Visual { title, path, .. } => {
                        tools_parts.push(format!("visual: {title} ({path})"));
                    }
                    MessagePart::Image { name, path, .. } => {
                        tools_parts.push(format!("image: {name} ({path})"));
                    }
                    MessagePart::Reasoning { .. }
                    | MessagePart::Input { .. }
                    | MessagePart::Fork { .. }
                    | MessagePart::Switch { .. } => {}
                }
            }
        }

        if body_parts.is_empty()
            && let Some(preview) = preview
        {
            body_parts.push(pacific_proto::proposed_plan::parse(preview, false).visible.into_owned());
        }

        let mut commit_vec: Vec<String> = commit_shas.into_iter().collect();
        commit_vec.sort();
        let mut pr_vec: Vec<String> = pr_numbers.into_iter().collect();
        pr_vec.sort();

        let title = chat.title.as_deref().unwrap_or("");
        let body = body_parts.join("\n");
        let tools_summary = tools_parts.join("\n");
        let labels_text = chat.labels.join(" ");
        let labels_json = serde_json::to_string(&chat.labels).unwrap_or_else(|_| "[]".into());
        let commit_shas_json = serde_json::to_string(&commit_vec).unwrap_or_else(|_| "[]".into());
        let pr_numbers_json = serde_json::to_string(&pr_vec).unwrap_or_else(|_| "[]".into());

        let harness = chat.config.as_ref().map(|c| c.harness.as_str().to_owned());
        let model = chat.config.as_ref().and_then(|c| c.model.clone());
        let isolation = chat.isolation.map(|i| i.as_str().to_owned());
        let last_activity_ms = chat
            .last_message_at
            .map(|t| t.timestamp_millis())
            .or_else(|| entries.iter().map(|e| e.created_at).max());
        let created_at_ms = chat.created_at.timestamp_millis();

        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Merge with any previously recorded commit SHAs so external record_file_touch calls persist.
        let existing_commits: Option<String> = tx
            .query_row(
                "SELECT commit_shas_json FROM threads_meta WHERE chat_id = ?1",
                params![chat.id],
                |row| row.get(0),
            )
            .optional()?;
        let merged_commits_json = if let Some(existing_json) = existing_commits {
            let mut set: HashSet<String> = serde_json::from_str::<Vec<String>>(&existing_json)
                .unwrap_or_default()
                .into_iter()
                .collect();
            for sha in commit_vec {
                set.insert(sha);
            }
            let mut merged: Vec<String> = set.into_iter().collect();
            merged.sort();
            serde_json::to_string(&merged).unwrap_or(commit_shas_json)
        } else {
            commit_shas_json
        };

        tx.execute(
            r#"
            INSERT INTO threads_meta (
                chat_id, title, device_id, space_id, project_name, repo_id, status,
                harness, model, parent_chat_id, root_chat_id, depth, tree_path, isolation,
                labels_json, branch, commit_shas_json, pr_numbers_json, archived,
                child_count, last_activity_ms, created_at_ms
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18, ?19, ?20,
                ?21, ?22
            )
            ON CONFLICT(chat_id) DO UPDATE SET
                title = excluded.title,
                device_id = excluded.device_id,
                space_id = excluded.space_id,
                project_name = excluded.project_name,
                repo_id = excluded.repo_id,
                status = excluded.status,
                harness = excluded.harness,
                model = excluded.model,
                parent_chat_id = excluded.parent_chat_id,
                root_chat_id = excluded.root_chat_id,
                depth = excluded.depth,
                tree_path = excluded.tree_path,
                isolation = excluded.isolation,
                labels_json = excluded.labels_json,
                branch = excluded.branch,
                commit_shas_json = excluded.commit_shas_json,
                pr_numbers_json = excluded.pr_numbers_json,
                archived = excluded.archived,
                child_count = excluded.child_count,
                last_activity_ms = excluded.last_activity_ms,
                created_at_ms = excluded.created_at_ms
            "#,
            params![
                chat.id,
                chat.title,
                chat.device_id,
                chat.space_id,
                project_name,
                repo_id,
                status,
                harness,
                model,
                chat.parent_thread_id,
                chat.root_chat_id,
                chat.depth as i64,
                chat.tree_path,
                isolation,
                labels_json,
                chat.branch,
                merged_commits_json,
                pr_numbers_json,
                i64::from(chat.archived),
                child_count as i64,
                last_activity_ms,
                created_at_ms,
            ],
        )?;

        tx.execute("DELETE FROM threads_fts WHERE chat_id = ?1", params![chat.id])?;
        tx.execute(
            "INSERT INTO threads_fts (chat_id, title, body, tools_summary, labels)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                chat.id,
                title,
                body,
                tools_summary,
                labels_text,
            ],
        )?;

        for ((rel_path, op), ts) in touches {
            tx.execute(
                r#"
                INSERT INTO thread_files (chat_id, repo_id, rel_path, op, commit_sha, last_touched_ms)
                VALUES (?1, ?2, ?3, ?4, NULL, ?5)
                ON CONFLICT(chat_id, rel_path, op) DO UPDATE SET
                    repo_id = COALESCE(excluded.repo_id, thread_files.repo_id),
                    last_touched_ms = MAX(thread_files.last_touched_ms, excluded.last_touched_ms)
                "#,
                params![chat.id, repo_id, rel_path, op, ts],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    /// Records a file touch in the reverse index for a thread.
    pub fn record_file_touch(
        &self,
        chat_id: &str,
        repo_id: Option<&str>,
        rel_path: &str,
        op: &str,
        commit_sha: Option<&str>,
        touched_at: DateTime<Utc>,
    ) -> Result<()> {
        let normalized = normalize_touch_path(rel_path, None);
        if normalized.is_empty() {
            return Ok(());
        }
        let op_norm = op.trim().to_ascii_lowercase();
        let sha_norm = commit_sha
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let ts = touched_at.timestamp_millis();

        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            r#"
            INSERT INTO thread_files (chat_id, repo_id, rel_path, op, commit_sha, last_touched_ms)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(chat_id, rel_path, op) DO UPDATE SET
                repo_id = COALESCE(excluded.repo_id, thread_files.repo_id),
                commit_sha = COALESCE(excluded.commit_sha, thread_files.commit_sha),
                last_touched_ms = MAX(thread_files.last_touched_ms, excluded.last_touched_ms)
            "#,
            params![chat_id, repo_id, normalized, op_norm, sha_norm, ts],
        )?;

        if let Some(sha) = sha_norm
            && let Some(existing) = tx
                .query_row(
                    "SELECT commit_shas_json FROM threads_meta WHERE chat_id = ?1",
                    params![chat_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
        {
            let mut shas: Vec<String> = serde_json::from_str(&existing).unwrap_or_default();
            if !shas.iter().any(|s| s.eq_ignore_ascii_case(&sha)) {
                shas.push(sha);
                shas.sort();
                let updated = serde_json::to_string(&shas).unwrap_or(existing);
                tx.execute(
                    "UPDATE threads_meta SET commit_shas_json = ?2 WHERE chat_id = ?1",
                    params![chat_id, updated],
                )?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    /// Removes all indexed metadata, FTS entries, and file-touch rows for a thread.
    pub fn delete_chat(&self, chat_id: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM threads_meta WHERE chat_id = ?1", params![chat_id])?;
        tx.execute("DELETE FROM threads_fts WHERE chat_id = ?1", params![chat_id])?;
        tx.execute("DELETE FROM thread_files WHERE chat_id = ?1", params![chat_id])?;
        tx.commit()?;
        Ok(())
    }

    /// Executes an Amp-style query string against FTS5, metadata filters, and the file-touch index.
    pub fn search_threads(
        &self,
        raw_query: &str,
        default_include_archived: bool,
        limit: usize,
    ) -> Result<Vec<ThreadSearchHit>> {
        self.search_threads_where(raw_query, default_include_archived, limit, &|_| true)
    }

    /// Like [`Self::search_threads`], over only the threads `keep` accepts by id.
    ///
    /// Threads with every word come first. When there are few of those, threads with some of
    /// the words follow, and each says which words it lacks.
    pub fn search_threads_where(
        &self,
        raw_query: &str,
        default_include_archived: bool,
        limit: usize,
        keep: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<ThreadSearchHit>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let query = ThreadQuery::parse(raw_query);
        let include_archived = query.archived.unwrap_or(default_include_archived);
        let fts_query = query.to_fts5_match();
        let has_fts_terms = query.has_text();

        // If the user typed only punctuation that collapses to no searchable terms and no
        // structured filters, avoid dumping everything unexpectedly.
        if has_fts_terms && fts_query.is_none() && !query.has_structured_filters() {
            return Ok(Vec::new());
        }

        let conn = self.lock();

        // Step 1: FTS5 candidate scores & snippets joined with structured threads_meta filters
        // BEFORE LIMIT so archived/other-project hits never crowd out valid matches.
        let mut fts_hits: HashMap<String, FtsHit> = HashMap::new();
        if let Some(match_expr) = &fts_query {
            fts_hits = fts_matches(&conn, match_expr, &query, include_archived, keep)?;
            let words = query.search_words();
            if fts_hits.len() < ENOUGH_FULL_MATCHES.min(limit) && words.len() > 1 {
                add_partial_matches(&conn, &mut fts_hits, &words, &query, include_archived, keep)?;
            }
            if fts_hits.is_empty() {
                return Ok(Vec::new());
            }
        }

        // Step 2: File-touch reverse index matching.
        let mut file_hits: HashMap<String, (f64, Vec<String>)> = HashMap::new();
        if !query.files.is_empty() {
            let mut stmt = conn.prepare(
                "SELECT chat_id, rel_path, op, last_touched_ms FROM thread_files ORDER BY last_touched_ms DESC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;

            // Track per chat which requested file patterns matched, best score, and matched paths.
            struct FileAcc {
                matched_patterns: HashSet<usize>,
                boost: f64,
                paths: Vec<String>,
                seen_paths: HashSet<String>,
            }
            let mut per_chat: HashMap<String, FileAcc> = HashMap::new();
            let norm_patterns: Vec<String> = query
                .files
                .iter()
                .map(|p| normalize_touch_path(p, None).to_ascii_lowercase())
                .collect();

            for row in rows {
                let (chat_id, rel_path, op, _ts) = row?;
                let rel_lower = rel_path.to_ascii_lowercase();
                for (idx, pat) in norm_patterns.iter().enumerate() {
                    if pat.is_empty() {
                        continue;
                    }
                    let match_score = if rel_lower == *pat {
                        5.0
                    } else if rel_lower.ends_with(&format!("/{pat}")) {
                        4.0
                    } else if rel_lower.contains(pat.as_str()) {
                        2.0
                    } else {
                        0.0
                    };
                    if match_score > 0.0 {
                        let op_bonus = match op.as_str() {
                            "write" | "edit" | "patch" => 0.5,
                            _ => 0.0,
                        };
                        let acc = per_chat.entry(chat_id.clone()).or_insert_with(|| FileAcc {
                            matched_patterns: HashSet::new(),
                            boost: 0.0,
                            paths: Vec::new(),
                            seen_paths: HashSet::new(),
                        });
                        acc.matched_patterns.insert(idx);
                        acc.boost = acc.boost.max(match_score + op_bonus);
                        if acc.seen_paths.insert(rel_path.clone()) {
                            acc.paths.push(rel_path.clone());
                        }
                    }
                }
            }

            let required = norm_patterns.iter().filter(|p| !p.is_empty()).count();
            for (chat_id, acc) in per_chat {
                if acc.matched_patterns.len() == required {
                    file_hits.insert(chat_id, (acc.boost, acc.paths));
                }
            }
            if file_hits.is_empty() {
                return Ok(Vec::new());
            }
        }

        // Step 3: Load metadata candidates with structured SQL filter pushdown.
        let mut meta_sql = String::from(
            r#"
            SELECT
                m.chat_id, m.title, m.device_id, m.space_id, m.project_name, m.repo_id, m.status,
                m.harness, m.model, m.parent_chat_id, m.root_chat_id, m.depth, m.tree_path,
                m.isolation, m.labels_json, m.branch, m.commit_shas_json,
                m.pr_numbers_json, m.archived, m.child_count, m.last_activity_ms, m.created_at_ms
            FROM threads_meta m
            WHERE 1=1
            "#,
        );
        let mut meta_bind: Vec<rusqlite::types::Value> = Vec::new();
        append_meta_sql_filters(&mut meta_sql, &mut meta_bind, &query, include_archived);
        meta_sql.push_str(" ORDER BY COALESCE(m.last_activity_ms, m.created_at_ms) DESC");
        let mut stmt = conn.prepare(&meta_sql)?;

        // Optional commit_sha lookup from thread_files too (with LIKE escaping).
        let file_commit_chats: Option<HashSet<String>> = if let Some(commit) = &query.commit {
            let commit_lower = commit.to_ascii_lowercase();
            let mut cs = conn.prepare(
                "SELECT DISTINCT chat_id FROM thread_files WHERE commit_sha IS NOT NULL AND lower(commit_sha) LIKE ?1 ESCAPE '\\'",
            )?;
            let like = format!("%{}%", escape_like(&commit_lower));
            let ids = cs
                .query_map(params![like], |r| r.get::<_, String>(0))?
                .filter_map(Result::ok)
                .collect();
            Some(ids)
        } else {
            None
        };

        let mut results: Vec<ThreadSearchHit> = Vec::new();
        let rows = stmt.query_map(rusqlite::params_from_iter(meta_bind), |row| {
            Ok(MetaRow {
                chat_id: row.get(0)?,
                title: row.get(1)?,
                device_id: row.get(2)?,
                space_id: row.get(3)?,
                project_name: row.get(4)?,
                repo_id: row.get(5)?,
                status: row.get(6)?,
                harness: row.get(7)?,
                model: row.get(8)?,
                parent_chat_id: row.get(9)?,
                root_chat_id: row.get(10)?,
                depth: row.get::<_, i64>(11)?.clamp(0, u8::MAX as i64) as u8,
                tree_path: row.get(12)?,
                isolation: row.get(13)?,
                labels_json: row.get(14)?,
                branch: row.get(15)?,
                commit_shas_json: row.get(16)?,
                pr_numbers_json: row.get(17)?,
                archived: row.get::<_, i64>(18)? != 0,
                child_count: row.get::<_, i64>(19)?.max(-1) as usize,
                last_activity_ms: row.get(20)?,
                created_at_ms: row.get(21)?,
            })
        })?;

        let mut max_ts: i64 = 1;
        let mut candidates: Vec<(MetaRow, FtsHit, f64, Vec<String>)> = Vec::new();

        for row in rows {
            let meta = row?;
            if meta.archived && !include_archived {
                continue;
            }
            if query.archived == Some(true) && !meta.archived {
                continue;
            }
            if fts_query.is_some() && !fts_hits.contains_key(&meta.chat_id) {
                continue;
            }
            if !query.files.is_empty() && !file_hits.contains_key(&meta.chat_id) {
                continue;
            }
            if !keep(&meta.chat_id) {
                continue;
            }
            if !meta_matches_filters(&meta, &query, file_commit_chats.as_ref()) {
                continue;
            }

            let eff_ts = meta.last_activity_ms.unwrap_or(meta.created_at_ms);
            if eff_ts > max_ts {
                max_ts = eff_ts;
            }

            let fts = fts_hits.remove(&meta.chat_id).unwrap_or_default();
            let (file_boost, matched_files) = file_hits
                .get(&meta.chat_id)
                .cloned()
                .unwrap_or((0.0, Vec::new()));

            candidates.push((meta, fts, file_boost, matched_files));
        }

        // Recency tie-breaker bounded in [0.0, 0.99] so relevance & file boost dominate.
        let mut coverage: HashMap<String, f64> = HashMap::new();
        let one_year_ms = 365.0 * 86_400.0 * 1_000.0;
        for (meta, fts, file_boost, matched_files) in candidates {
            let eff_ts = meta.last_activity_ms.unwrap_or(meta.created_at_ms);
            let age_ms = (max_ts - eff_ts).max(0) as f64;
            let recency_bonus = 0.99 * (1.0 / (1.0 + age_ms / one_year_ms));
            let score = fts.score + file_boost + recency_bonus;

            let labels: Vec<String> = serde_json::from_str(&meta.labels_json).unwrap_or_default();
            let harness = meta.harness.as_deref().and_then(HarnessId::from_slug);
            let isolation = meta
                .isolation
                .as_deref()
                .and_then(ThreadIsolation::from_str_opt);
            let last_activity_at = meta
                .last_activity_ms
                .and_then(DateTime::<Utc>::from_timestamp_millis);

            let match_snippet = fts.snippet.or_else(|| {
                if !matched_files.is_empty() {
                    Some(format!("touched {}", matched_files.join(", ")))
                } else {
                    meta.title.clone()
                }
            });

            coverage.insert(meta.chat_id.clone(), fts.coverage);
            results.push(ThreadSearchHit {
                chat_id: meta.chat_id,
                title: meta.title,
                device_id: meta.device_id,
                space_id: meta.space_id,
                project_name: meta.project_name,
                status: meta.status,
                harness,
                model: meta.model,
                parent_chat_id: meta.parent_chat_id,
                root_chat_id: meta.root_chat_id,
                depth: meta.depth,
                tree_path: meta.tree_path,
                isolation,
                labels,
                branch: meta.branch,
                child_count: meta.child_count,
                matched_files,
                match_snippet,
                score,
                missing_words: fts.missing,
                last_activity_at,
            });
        }

        results.sort_by(|a, b| {
            coverage[&b.chat_id]
                .total_cmp(&coverage[&a.chat_id])
                .then_with(|| b.score.total_cmp(&a.score))
                .then_with(|| b.last_activity_at.cmp(&a.last_activity_at))
                .then_with(|| a.chat_id.cmp(&b.chat_id))
        });
        results.truncate(limit);
        Ok(results)
    }

    /// Discovers spaces enriched with repository grouping, worktree lists, live thread counts,
    /// fuzzy filtering, and lazily cached 1-sentence repo descriptions.
    #[allow(clippy::too_many_arguments)]
    pub fn discover_spaces(
        &self,
        spaces: &[Space],
        devices: &[Device],
        chats: &[Thread],
        sessions: &[Session],
        query: Option<&str>,
        device_filter: Option<&str>,
        include_worktrees: bool,
        has_active_threads: Option<bool>,
    ) -> Vec<SpaceDiscoveryItem> {
        let device_map: HashMap<&str, &Device> =
            devices.iter().map(|d| (d.id.as_str(), d)).collect();
        let session_map: HashMap<&str, &Session> =
            sessions.iter().map(|s| (s.thread_id.as_str(), s)).collect();

        // Compute per-space thread metrics.
        #[derive(Default)]
        struct SpaceCounts {
            active: usize,
            waiting: usize,
            total: usize,
            last_activity: Option<DateTime<Utc>>,
            branch: Option<String>,
        }
        let mut counts_by_space: HashMap<&str, SpaceCounts> = HashMap::new();
        for chat in chats {
            let Some(space_id) = chat.space_id.as_deref() else {
                continue;
            };
            let entry = counts_by_space.entry(space_id).or_default();
            entry.total += 1;
            let live = session_map.get(chat.id.as_str()).copied();
            match thread_indicator(chat, live) {
                ThreadIndicator::Working | ThreadIndicator::AwaitingInput => entry.active += 1,
                ThreadIndicator::Waiting => entry.waiting += 1,
                _ => {}
            }
            let ts = [
                chat.last_message_at,
                Some(chat.created_at),
                live.map(|s| s.updated_at),
            ]
            .into_iter()
            .flatten()
            .max();
            if ts > entry.last_activity {
                entry.last_activity = ts;
            }
            if entry.branch.is_none()
                && let Some(b) = chat.branch.as_deref()
                && !b.trim().is_empty()
            {
                entry.branch = Some(b.to_owned());
            }
        }

        // Group sibling paths sharing repository_id (clones & managed worktrees).
        let mut paths_by_repo: BTreeMap<&str, Vec<&Space>> = BTreeMap::new();
        for space in spaces {
            if let Some(repo_id) = space.repository_id.as_deref()
                && !repo_id.trim().is_empty()
            {
                paths_by_repo.entry(repo_id).or_default().push(space);
            }
        }

        let dev_filter = device_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let q_filter = query.map(str::trim).filter(|s| !s.is_empty());

        let space_passes_device = |space: &Space| -> bool {
            let Some(df) = dev_filter.as_deref() else {
                return true;
            };
            if space.device_id.to_ascii_lowercase().contains(df) {
                return true;
            }
            device_map
                .get(space.device_id.as_str())
                .is_some_and(|d| d.name.to_ascii_lowercase().contains(df))
        };

        let mut seen_repos: HashSet<&str> = HashSet::new();
        let mut items: Vec<SpaceDiscoveryItem> = Vec::new();

        for space in spaces {
            if !space_passes_device(space) {
                continue;
            }

            let (active, waiting, total, last_activity, branch, worktrees) =
                if let Some(repo_id) = space.repository_id.as_deref()
                    && let Some(group) = paths_by_repo.get(repo_id)
                {
                    if !include_worktrees {
                        if !seen_repos.insert(repo_id) {
                            continue;
                        }
                        // Pick the primary space in the group (shortest path, then earliest created).
                        let primary = group
                            .iter()
                            .filter(|s| space_passes_device(s))
                            .min_by(|a, b| {
                                a.path
                                    .len()
                                    .cmp(&b.path.len())
                                    .then_with(|| a.created_at.cmp(&b.created_at))
                            })
                            .copied()
                            .unwrap_or(space);
                        let mut a = 0usize;
                        let mut w = 0usize;
                        let mut t = 0usize;
                        let mut la: Option<DateTime<Utc>> = None;
                        let mut br: Option<String> = None;
                        let mut wt: Vec<String> = Vec::new();
                        for member in group {
                            if member.id != primary.id {
                                wt.push(member.path.clone());
                            }
                            if let Some(c) = counts_by_space.get(member.id.as_str()) {
                                a += c.active;
                                w += c.waiting;
                                t += c.total;
                                if c.last_activity > la {
                                    la = c.last_activity;
                                }
                                if br.is_none() {
                                    br = c.branch.clone();
                                }
                            }
                        }
                        wt.sort();
                        wt.dedup();
                        let item = self.build_discovery_item(
                            primary,
                            device_map.get(primary.device_id.as_str()).copied(),
                            a,
                            w,
                            t,
                            la,
                            br,
                            wt,
                        );
                        if matches_space_filters(&item, q_filter, has_active_threads) {
                            items.push(item);
                        }
                        continue;
                    }
                    let c = counts_by_space.get(space.id.as_str());
                    let mut wt: Vec<String> = group
                        .iter()
                        .filter(|m| m.id != space.id)
                        .map(|m| m.path.clone())
                        .collect();
                    wt.sort();
                    wt.dedup();
                    (
                        c.map_or(0, |x| x.active),
                        c.map_or(0, |x| x.waiting),
                        c.map_or(0, |x| x.total),
                        c.and_then(|x| x.last_activity),
                        c.and_then(|x| x.branch.clone()),
                        wt,
                    )
                } else {
                    let c = counts_by_space.get(space.id.as_str());
                    (
                        c.map_or(0, |x| x.active),
                        c.map_or(0, |x| x.waiting),
                        c.map_or(0, |x| x.total),
                        c.and_then(|x| x.last_activity),
                        c.and_then(|x| x.branch.clone()),
                        Vec::new(),
                    )
                };

            let item = self.build_discovery_item(
                space,
                device_map.get(space.device_id.as_str()).copied(),
                active,
                waiting,
                total,
                last_activity,
                branch,
                worktrees,
            );
            if matches_space_filters(&item, q_filter, has_active_threads) {
                items.push(item);
            }
        }

        items.sort_by(|a, b| {
            b.active_thread_count
                .cmp(&a.active_thread_count)
                .then_with(|| b.waiting_thread_count.cmp(&a.waiting_thread_count))
                .then_with(|| b.last_activity_at.cmp(&a.last_activity_at))
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });
        items
    }

    #[allow(clippy::too_many_arguments)]
    fn build_discovery_item(
        &self,
        space: &Space,
        device: Option<&Device>,
        active_thread_count: usize,
        waiting_thread_count: usize,
        total_thread_count: usize,
        last_activity_at: Option<DateTime<Utc>>,
        default_branch: Option<String>,
        worktrees: Vec<String>,
    ) -> SpaceDiscoveryItem {
        let repo_summary = self.cached_repo_summary(&space.id, &space.path);
        SpaceDiscoveryItem {
            id: space.id.clone(),
            name: space.display_name().to_owned(),
            path: space.path.clone(),
            device_id: space.device_id.clone(),
            device_name: device.map(|d| d.name.clone()),
            git_detected: space.git_detected,
            repository_id: space.repository_id.clone(),
            github_repo: space.github_repo.clone(),
            default_branch,
            worktrees,
            active_thread_count,
            waiting_thread_count,
            total_thread_count,
            last_activity_at,
            repo_summary,
        }
    }

    fn cached_repo_summary(&self, space_id: &str, path: &str) -> Option<String> {
        let dir = Path::new(path);
        let mtime_ms = repo_summary_mtime_ms(dir)?;
        {
            let conn = self.lock();
            if let Ok(Some((cached_path, cached_mtime, summary))) = conn
                .query_row(
                    "SELECT path, mtime_ms, summary FROM space_summaries WHERE space_id = ?1",
                    params![space_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()
                && cached_path == path
                && cached_mtime == mtime_ms
            {
                return (!summary.is_empty()).then_some(summary);
            }
        }

        let summary = summarize_repo_dir(dir).unwrap_or_default();
        {
            let conn = self.lock();
            if let Err(err) = conn.execute(
                r#"
                INSERT INTO space_summaries (space_id, path, mtime_ms, summary)
                VALUES (?1, ?2, ?3, ?4)
                ON CONFLICT(space_id) DO UPDATE SET
                    path = excluded.path,
                    mtime_ms = excluded.mtime_ms,
                    summary = excluded.summary
                "#,
                params![space_id, path, mtime_ms, summary],
            ) {
                tracing::debug!(
                    space_id,
                    path,
                    error = %err,
                    "failed to cache repo summary"
                );
            }
        }
        (!summary.is_empty()).then_some(summary)
    }
}

struct MetaRow {
    chat_id: String,
    title: Option<String>,
    device_id: String,
    space_id: Option<String>,
    project_name: Option<String>,
    repo_id: Option<String>,
    status: String,
    harness: Option<String>,
    model: Option<String>,
    parent_chat_id: Option<String>,
    root_chat_id: Option<String>,
    depth: u8,
    tree_path: Option<String>,
    isolation: Option<String>,
    labels_json: String,
    branch: Option<String>,
    commit_shas_json: String,
    pr_numbers_json: String,
    archived: bool,
    child_count: usize,
    last_activity_ms: Option<i64>,
    created_at_ms: i64,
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
                tighten_file_mode_0600(sidecar_path, "search index sidecar");
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

fn append_meta_sql_filters(
    sql: &mut String,
    bind: &mut Vec<rusqlite::types::Value>,
    query: &ThreadQuery,
    include_archived: bool,
) {
    if query.archived == Some(true) {
        sql.push_str(" AND m.archived = 1");
    } else if !include_archived {
        sql.push_str(" AND m.archived = 0");
    }
    if let Some(project) = &query.project {
        let like = format!("%{}%", escape_like(&project.to_ascii_lowercase()));
        sql.push_str(
            " AND (lower(COALESCE(m.space_id, '')) LIKE ? ESCAPE '\\' OR lower(COALESCE(m.project_name, '')) LIKE ? ESCAPE '\\')",
        );
        bind.push(like.clone().into());
        bind.push(like.into());
    }
    if let Some(repo) = &query.repo {
        let like = format!("%{}%", escape_like(&repo.to_ascii_lowercase()));
        sql.push_str(" AND lower(COALESCE(m.repo_id, '')) LIKE ? ESCAPE '\\'");
        bind.push(like.into());
    }
    if let Some(device) = &query.device {
        let like = format!("%{}%", escape_like(&device.to_ascii_lowercase()));
        sql.push_str(" AND lower(m.device_id) LIKE ? ESCAPE '\\'");
        bind.push(like.into());
    }
    if let Some(parent) = &query.parent {
        sql.push_str(" AND substr(COALESCE(m.parent_chat_id, ''), 1, length(?)) = ?");
        bind.push(parent.clone().into());
        bind.push(parent.clone().into());
    }
    if let Some(tree) = &query.tree {
        sql.push_str(" AND (m.chat_id = ? OR m.root_chat_id = ?)");
        bind.push(tree.clone().into());
        bind.push(tree.clone().into());
    }
    if let Some(depth) = query.depth {
        sql.push_str(" AND m.depth = ?");
        bind.push(i64::from(depth).into());
    }
    if let Some(status) = &query.status {
        sql.push_str(" AND lower(m.status) = ?");
        bind.push(status.to_ascii_lowercase().into());
    }
    if let Some(harness) = &query.harness {
        sql.push_str(" AND lower(COALESCE(m.harness, '')) = ?");
        bind.push(harness.to_ascii_lowercase().into());
    }
    if let Some(model) = &query.model {
        let like = format!("%{}%", escape_like(&model.to_ascii_lowercase()));
        sql.push_str(" AND lower(COALESCE(m.model, '')) LIKE ? ESCAPE '\\'");
        bind.push(like.into());
    }
    for label in &query.labels {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(m.labels_json) THEN m.labels_json ELSE '[]' END) WHERE lower(CAST(value AS TEXT)) = ?)",
        );
        bind.push(label.to_ascii_lowercase().into());
    }
    if let Some(branch) = &query.branch {
        let like = format!("%{}%", escape_like(&branch.to_ascii_lowercase()));
        sql.push_str(" AND lower(COALESCE(m.branch, '')) LIKE ? ESCAPE '\\'");
        bind.push(like.into());
    }
    if let Some(commit) = &query.commit {
        let like = format!("%{}%", escape_like(&commit.to_ascii_lowercase()));
        sql.push_str(
            " AND (EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(m.commit_shas_json) THEN m.commit_shas_json ELSE '[]' END) WHERE lower(CAST(value AS TEXT)) LIKE ? ESCAPE '\\') OR EXISTS (SELECT 1 FROM thread_files tf WHERE tf.chat_id = m.chat_id AND tf.commit_sha IS NOT NULL AND lower(tf.commit_sha) LIKE ? ESCAPE '\\'))",
        );
        bind.push(like.clone().into());
        bind.push(like.into());
    }
    if let Some(pr) = &query.pr {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(m.pr_numbers_json) THEN m.pr_numbers_json ELSE '[]' END) WHERE CAST(value AS TEXT) = ?)",
        );
        bind.push(pr.clone().into());
    }
    if let Some(after) = query.after {
        sql.push_str(" AND COALESCE(m.last_activity_ms, m.created_at_ms) >= ?");
        bind.push(after.timestamp_millis().into());
    }
    if let Some(before) = query.before {
        sql.push_str(" AND COALESCE(m.last_activity_ms, m.created_at_ms) <= ?");
        bind.push(before.timestamp_millis().into());
    }
}

fn meta_matches_filters(
    meta: &MetaRow,
    query: &ThreadQuery,
    file_commit_chats: Option<&HashSet<String>>,
) -> bool {
    if let Some(project) = &query.project {
        let p = project.to_ascii_lowercase();
        let space_match = meta
            .space_id
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains(&p));
        let name_match = meta
            .project_name
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains(&p));
        if !space_match && !name_match {
            return false;
        }
    }
    if let Some(repo) = &query.repo {
        let r = repo.to_ascii_lowercase();
        if !meta
            .repo_id
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains(&r))
        {
            return false;
        }
    }
    if let Some(device) = &query.device {
        let d = device.to_ascii_lowercase();
        if !meta.device_id.to_ascii_lowercase().contains(&d) {
            return false;
        }
    }
    if let Some(parent) = &query.parent
        && !meta
            .parent_chat_id
            .as_deref()
            .is_some_and(|s| s.starts_with(parent.as_str()))
    {
        return false;
    }
    if let Some(tree) = &query.tree {
        let in_tree = meta.chat_id == *tree
            || meta
                .root_chat_id
                .as_deref()
                .is_some_and(|r| r == tree.as_str());
        if !in_tree {
            return false;
        }
    }
    if let Some(depth) = query.depth
        && meta.depth != depth
    {
        return false;
    }
    if let Some(status) = &query.status
        && !meta.status.eq_ignore_ascii_case(status)
    {
        return false;
    }
    if let Some(harness) = &query.harness
        && !meta
            .harness
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case(harness))
    {
        return false;
    }
    if let Some(model) = &query.model {
        let m = model.to_ascii_lowercase();
        if !meta
            .model
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains(&m))
        {
            return false;
        }
    }
    if !query.labels.is_empty() {
        let labels: Vec<String> = serde_json::from_str(&meta.labels_json).unwrap_or_default();
        for wanted in &query.labels {
            if !labels.iter().any(|l| l.eq_ignore_ascii_case(wanted)) {
                return false;
            }
        }
    }
    if let Some(branch) = &query.branch {
        let b = branch.to_ascii_lowercase();
        if !meta
            .branch
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains(&b))
        {
            return false;
        }
    }
    if let Some(commit) = &query.commit {
        let c = commit.to_ascii_lowercase();
        let shas: Vec<String> = serde_json::from_str(&meta.commit_shas_json).unwrap_or_default();
        let meta_match = shas.iter().any(|s| s.to_ascii_lowercase().contains(&c));
        let file_match = file_commit_chats.is_some_and(|set| set.contains(&meta.chat_id));
        if !meta_match && !file_match {
            return false;
        }
    }
    if let Some(pr) = &query.pr {
        let prs: Vec<String> = serde_json::from_str(&meta.pr_numbers_json).unwrap_or_default();
        if !prs.iter().any(|p| p == pr) {
            return false;
        }
    }
    let eff_ms = meta.last_activity_ms.unwrap_or(meta.created_at_ms);
    if let Some(after) = query.after
        && eff_ms < after.timestamp_millis()
    {
        return false;
    }
    if let Some(before) = query.before
        && eff_ms > before.timestamp_millis()
    {
        return false;
    }
    true
}

/// Parsed Amp-style query DSL for thread discovery.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadQuery {
    pub keywords: Vec<String>,
    pub phrases: Vec<String>,
    pub files: Vec<String>,
    pub project: Option<String>,
    pub repo: Option<String>,
    pub device: Option<String>,
    pub parent: Option<String>,
    pub tree: Option<String>,
    pub depth: Option<u8>,
    pub status: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub labels: Vec<String>,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub pr: Option<String>,
    pub after: Option<DateTime<Utc>>,
    pub before: Option<DateTime<Utc>>,
    pub archived: Option<bool>,
}

impl ThreadQuery {
    /// Parses a raw query string using `Utc::now()` for relative time filters.
    pub fn parse(raw: &str) -> Self {
        Self::parse_at(raw, Utc::now())
    }

    /// Parses a raw query string using an explicit reference timestamp for relative times.
    pub fn parse_at(raw: &str, now: DateTime<Utc>) -> Self {
        let mut query = Self::default();
        for token in tokenize_query(raw) {
            if let QueryToken::Phrase(phrase) = token {
                let trimmed = phrase.trim();
                if !trimmed.is_empty() {
                    query.phrases.push(trimmed.to_owned());
                }
                continue;
            }
            let QueryToken::Word(word) = token else {
                continue;
            };
            if let Some((key, value)) = word.split_once(':') {
                let val = value.trim().trim_matches('"');
                if val.is_empty() {
                    query.keywords.push(word);
                    continue;
                }
                match key.to_ascii_lowercase().as_str() {
                    "file" => query.files.push(val.to_owned()),
                    "project" => query.project = Some(val.to_owned()),
                    "repo" => query.repo = Some(val.to_owned()),
                    "device" => query.device = Some(val.to_owned()),
                    "parent" => query.parent = Some(val.to_owned()),
                    "tree" => query.tree = Some(val.to_owned()),
                    "depth" => {
                        if let Ok(d) = val.parse::<u8>() {
                            query.depth = Some(d);
                        } else {
                            query.keywords.push(word);
                        }
                    }
                    "status" => query.status = Some(val.to_owned()),
                    "harness" => query.harness = Some(val.to_owned()),
                    "model" => query.model = Some(val.to_owned()),
                    "label" => query.labels.push(val.to_owned()),
                    "branch" => query.branch = Some(val.to_owned()),
                    "commit" => query.commit = Some(val.to_owned()),
                    "pr" => query.pr = Some(val.trim_start_matches('#').to_owned()),
                    "after" => {
                        if let Some(ts) = parse_time_filter(val, now) {
                            query.after = Some(ts);
                        } else {
                            query.keywords.push(word);
                        }
                    }
                    "before" => {
                        if let Some(ts) = parse_time_filter(val, now) {
                            query.before = Some(ts);
                        } else {
                            query.keywords.push(word);
                        }
                    }
                    "archived" => match val.to_ascii_lowercase().as_str() {
                        "true" | "1" | "yes" => query.archived = Some(true),
                        "false" | "0" | "no" => query.archived = Some(false),
                        _ => query.keywords.push(word),
                    },
                    _ => query.keywords.push(word),
                }
            } else if !word.trim().is_empty() {
                query.keywords.push(word);
            }
        }
        query
    }

    /// Whether the query searches for words, rather than only filtering.
    pub fn has_text(&self) -> bool {
        !self.keywords.is_empty() || !self.phrases.is_empty()
    }

    fn has_structured_filters(&self) -> bool {
        !self.files.is_empty()
            || self.project.is_some()
            || self.repo.is_some()
            || self.device.is_some()
            || self.parent.is_some()
            || self.tree.is_some()
            || self.depth.is_some()
            || self.status.is_some()
            || self.harness.is_some()
            || self.model.is_some()
            || !self.labels.is_empty()
            || self.branch.is_some()
            || self.commit.is_some()
            || self.pr.is_some()
            || self.after.is_some()
            || self.before.is_some()
            || self.archived.is_some()
    }

    /// The keywords worth searching for. Filler such as "the" is dropped unless it is all there is.
    fn search_words(&self) -> Vec<&str> {
        let words: Vec<&str> = self.keywords.iter().map(String::as_str).collect();
        let telling: Vec<&str> = words
            .iter()
            .copied()
            .filter(|w| {
                let bare = w.trim_matches(|c: char| !c.is_alphanumeric()).to_ascii_lowercase();
                !FILLER_WORDS.contains(&bare.as_str())
            })
            .collect();
        if telling.is_empty() { words } else { telling }
    }

    /// Builds a safe SQLite FTS5 MATCH expression combining keywords and exact phrases.
    pub fn to_fts5_match(&self) -> Option<String> {
        let mut clauses: Vec<String> = Vec::new();
        for phrase in &self.phrases {
            if let Some(escaped) = escape_fts5_phrase(phrase) {
                clauses.push(escaped);
            }
        }
        for kw in self.search_words() {
            if let Some(escaped) = escape_fts5_phrase(kw) {
                clauses.push(escaped);
            }
        }
        (!clauses.is_empty()).then(|| clauses.join(" AND "))
    }
}

/// With this many threads holding every word, threads holding only some of them are noise.
const ENOUGH_FULL_MATCHES: usize = 3;

/// The most text matches ranked for one search.
const MAX_FTS_MATCHES: usize = 500;

const FILLER_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "been", "but", "by", "can", "could", "did", "do", "does", "for",
    "from", "had", "has", "have", "how", "i", "in", "into", "is", "it", "its", "me", "my", "of", "on", "or", "our",
    "should", "so", "that", "the", "their", "them", "then", "there", "these", "they", "this", "those", "to", "too",
    "was", "we", "were", "what", "when", "where", "which", "who", "why", "will", "with", "would", "you", "your",
    "about", "thread", "threads",
];

/// How one thread matched the words of a search.
#[derive(Debug, Clone)]
struct FtsHit {
    score: f64,
    snippet: Option<String>,
    /// Share of the search's words found, with rare words counting for more. 1.0 is all of them.
    coverage: f64,
    missing: Vec<String>,
}

impl Default for FtsHit {
    fn default() -> Self {
        Self { score: 0.0, snippet: None, coverage: 1.0, missing: Vec::new() }
    }
}

fn fts_matches(
    conn: &Connection,
    match_expr: &str,
    query: &ThreadQuery,
    include_archived: bool,
    keep: &dyn Fn(&str) -> bool,
) -> Result<HashMap<String, FtsHit>> {
    let mut sql = String::from(
        r#"
        SELECT
            f.chat_id,
            -bm25(threads_fts, 0.0, 4.0, 1.0, 1.5, 2.5) AS score,
            snippet(threads_fts, 2, '[', ']', '…', 18) AS body_snip,
            snippet(threads_fts, 1, '[', ']', '…', 12) AS title_snip,
            snippet(threads_fts, 3, '[', ']', '…', 14) AS tools_snip
        FROM threads_fts f
        JOIN threads_meta m ON m.chat_id = f.chat_id
        WHERE threads_fts MATCH ?
        "#,
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![match_expr.to_owned().into()];
    append_meta_sql_filters(&mut sql, &mut bind_values, query, include_archived);
    sql.push_str(" ORDER BY score DESC");

    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(bind_values))?;
    let mut hits = HashMap::new();
    while hits.len() < MAX_FTS_MATCHES
        && let Some(row) = rows.next()?
    {
        let chat_id: String = row.get(0)?;
        if !keep(&chat_id) {
            continue;
        }
        let score: f64 = row.get(1)?;
        let body: Option<String> = row.get(2)?;
        let title: Option<String> = row.get(3)?;
        let tools: Option<String> = row.get(4)?;
        let marked = [&body, &title, &tools].into_iter().flatten().find(|s| s.contains('['));
        let snippet = marked.or(body.as_ref()).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        hits.insert(chat_id, FtsHit { score: score.max(0.0), snippet, ..FtsHit::default() });
    }
    Ok(hits)
}

/// Adds threads that hold some of `words`, scored by how much of the search they cover.
fn add_partial_matches(
    conn: &Connection,
    hits: &mut HashMap<String, FtsHit>,
    words: &[&str],
    query: &ThreadQuery,
    include_archived: bool,
    keep: &dyn Fn(&str) -> bool,
) -> Result<()> {
    // Quoted phrases were asked for exactly, so they stay required.
    let phrases: Vec<String> = query.phrases.iter().filter_map(|p| escape_fts5_phrase(p)).collect();
    let total: f64 = conn.query_row("SELECT COUNT(*) FROM threads_fts", [], |r| r.get::<_, i64>(0))? as f64;

    let mut found: Vec<(&str, f64, HashSet<String>)> = Vec::new();
    let mut any: Vec<String> = Vec::new();
    for word in words {
        let Some(mut expr) = escape_fts5_phrase(word) else { continue };
        if word.chars().count() >= 4 {
            expr.push('*');
        }
        let mut stmt = conn.prepare_cached("SELECT chat_id FROM threads_fts WHERE threads_fts MATCH ?1")?;
        let ids: HashSet<String> = stmt.query_map(params![expr], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        let weight = (1.0 + total / ids.len().max(1) as f64).ln();
        found.push((*word, weight, ids));
        any.push(expr);
    }
    if any.len() < 2 {
        return Ok(());
    }

    let mut expr = format!("({})", any.join(" OR "));
    for phrase in &phrases {
        expr.push_str(" AND ");
        expr.push_str(phrase);
    }
    let whole: f64 = found.iter().map(|(_, weight, _)| weight).sum();
    for (chat_id, mut hit) in fts_matches(conn, &expr, query, include_archived, keep)? {
        if hits.contains_key(&chat_id) {
            continue;
        }
        let mut covered = 0.0;
        for (word, weight, ids) in &found {
            if ids.contains(&chat_id) {
                covered += weight;
            } else {
                hit.missing.push((*word).to_owned());
            }
        }
        hit.coverage = covered / whole;
        if hit.coverage >= 1.0 / 3.0 {
            // A prefix match is weaker than the word itself, so it never ties with a full match.
            hit.coverage *= 0.99;
            hits.insert(chat_id, hit);
        }
    }
    Ok(())
}

/// Safely quotes arbitrary text as an FTS5 phrase literal so punctuation, quotes,
/// and boolean operators never cause SQLite syntax errors.
pub fn escape_fts5_phrase(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.chars().any(char::is_alphanumeric) {
        return None;
    }
    let escaped = trimmed.replace('"', "\"\"");
    Some(format!("\"{escaped}\""))
}

enum QueryToken {
    Word(String),
    Phrase(String),
}

fn tokenize_query(raw: &str) -> Vec<QueryToken> {
    let mut tokens = Vec::new();
    let mut chars = raw.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut buf = String::new();
            while let Some(c) = chars.next() {
                if c == '"' {
                    break;
                }
                if c == '\\'
                    && let Some(&next) = chars.peek()
                    && (next == '"' || next == '\\')
                {
                    buf.push(chars.next().unwrap());
                    continue;
                }
                buf.push(c);
            }
            tokens.push(QueryToken::Phrase(buf));
        } else {
            let mut buf = String::new();
            let mut in_quotes = false;
            while let Some(&c) = chars.peek() {
                if !in_quotes && c.is_whitespace() {
                    break;
                }
                chars.next();
                if c == '"' {
                    in_quotes = !in_quotes;
                    continue;
                }
                if c == '\\'
                    && let Some(&next) = chars.peek()
                    && (next == '"' || next == '\\')
                {
                    buf.push(chars.next().unwrap());
                    continue;
                }
                buf.push(c);
            }
            tokens.push(QueryToken::Word(buf));
        }
    }
    tokens
}

fn parse_time_filter(raw: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // Relative durations: e.g. 30m, 24h, 7d, 2w.
    if let Some((num_part, unit)) = s.split_at_checked(s.len().saturating_sub(1))
        && !num_part.is_empty()
        && num_part.chars().all(|c| c.is_ascii_digit())
        && let Ok(amount) = num_part.parse::<i64>()
    {
        let dur = match unit.to_ascii_lowercase().as_str() {
            "m" => Duration::try_minutes(amount),
            "h" => Duration::try_hours(amount),
            "d" => Duration::try_days(amount),
            "w" => Duration::try_weeks(amount),
            _ => None,
        };
        if let Some(d) = dur {
            return now.checked_sub_signed(d);
        }
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return date
            .and_hms_opt(0, 0, 0)
            .map(|naive| DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc));
    }
    None
}

/// Extracts a concise 1-sentence description of a repository directory from `README.md`,
/// `Cargo.toml`, `package.json`, or `pyproject.toml`.
pub fn summarize_repo_dir(path: &Path) -> Option<String> {
    if !path.is_dir() {
        return None;
    }
    for name in ["README.md", "readme.md", "README.MD"] {
        let candidate = path.join(name);
        if let Ok(text) = std::fs::read_to_string(&candidate)
            && let Some(summary) = extract_readme_summary(&text)
        {
            return Some(summary);
        }
    }
    if let Ok(text) = std::fs::read_to_string(path.join("Cargo.toml"))
        && let Some(summary) = extract_cargo_description(&text)
    {
        return Some(summary);
    }
    if let Ok(text) = std::fs::read_to_string(path.join("package.json"))
        && let Some(summary) = extract_package_json_description(&text)
    {
        return Some(summary);
    }
    if let Ok(text) = std::fs::read_to_string(path.join("pyproject.toml"))
        && let Some(summary) = extract_pyproject_description(&text)
    {
        return Some(summary);
    }
    None
}

fn extract_readme_summary(text: &str) -> Option<String> {
    let mut in_fence = false;
    let mut paragraph: Vec<&str> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if trimmed.is_empty() {
            if !paragraph.is_empty() {
                break;
            }
            continue;
        }
        // Skip headings, badges/images, HTML tags, tables, blockquotes, horizontal rules.
        if trimmed.starts_with('#')
            || trimmed.starts_with('!')
            || trimmed.starts_with("[![")
            || trimmed.starts_with('<')
            || trimmed.starts_with('|')
            || trimmed.starts_with('>')
            || trimmed.starts_with("---")
            || trimmed.starts_with("===")
        {
            if !paragraph.is_empty() {
                break;
            }
            continue;
        }
        let cleaned = strip_inline_markdown(trimmed);
        if !cleaned.is_empty() {
            paragraph.push(trimmed);
        }
    }
    if paragraph.is_empty() {
        return None;
    }
    let joined = strip_inline_markdown(&paragraph.join(" "));
    let sentence = first_sentence(&joined);
    (!sentence.is_empty()).then_some(sentence)
}

fn extract_cargo_description(text: &str) -> Option<String> {
    let parsed: toml::Value = toml::from_str(text).ok()?;
    let desc = parsed
        .get("package")
        .and_then(|p| p.get("description"))
        .and_then(toml::Value::as_str)
        .or_else(|| {
            parsed
                .get("workspace")
                .and_then(|w| w.get("package"))
                .and_then(|p| p.get("description"))
                .and_then(toml::Value::as_str)
        })?;
    let sentence = first_sentence(desc.trim());
    (!sentence.is_empty()).then_some(sentence)
}

fn extract_package_json_description(text: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(text).ok()?;
    let desc = parsed.get("description").and_then(serde_json::Value::as_str)?;
    let sentence = first_sentence(desc.trim());
    (!sentence.is_empty()).then_some(sentence)
}

fn extract_pyproject_description(text: &str) -> Option<String> {
    let parsed: toml::Value = toml::from_str(text).ok()?;
    let desc = parsed
        .get("project")
        .and_then(|p| p.get("description"))
        .and_then(toml::Value::as_str)
        .or_else(|| {
            parsed
                .get("tool")
                .and_then(|t| t.get("poetry"))
                .and_then(|p| p.get("description"))
                .and_then(toml::Value::as_str)
        })?;
    let sentence = first_sentence(desc.trim());
    (!sentence.is_empty()).then_some(sentence)
}

fn strip_inline_markdown(input: &str) -> String {
    static LINK_RE: OnceLock<Regex> = OnceLock::new();
    let link_re = LINK_RE.get_or_init(|| Regex::new(r"\[([^\]]+)\]\([^)]+\)").unwrap());
    let no_links = link_re.replace_all(input, "$1");
    let cleaned = no_links.replace(['`', '*'], "");
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn first_sentence(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let bytes = trimmed.as_bytes();
    let mut end = trimmed.len();
    for (idx, ch) in trimmed.char_indices() {
        if matches!(ch, '.' | '!' | '?') {
            let next_idx = idx + ch.len_utf8();
            if next_idx >= bytes.len() || bytes[next_idx].is_ascii_whitespace() {
                end = next_idx;
                break;
            }
        }
    }
    clip_chars(trimmed[..end].trim(), 220)
}

fn repo_summary_mtime_ms(dir: &Path) -> Option<i64> {
    if !dir.is_dir() {
        return None;
    }
    let mut max_ms: Option<i64> = None;
    for name in [
        "README.md",
        "readme.md",
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
    ] {
        if let Ok(meta) = std::fs::metadata(dir.join(name))
            && let Ok(modified) = meta.modified()
            && let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH)
        {
            let ms = dur.as_millis() as i64;
            max_ms = Some(max_ms.map_or(ms, |prev| prev.max(ms)));
        }
    }
    max_ms.or_else(|| {
        std::fs::metadata(dir)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
    })
}

fn matches_space_filters(
    item: &SpaceDiscoveryItem,
    query: Option<&str>,
    has_active_threads: Option<bool>,
) -> bool {
    if let Some(want_active) = has_active_threads {
        let is_active = item.active_thread_count > 0;
        if is_active != want_active {
            return false;
        }
    }
    let Some(q) = query else {
        return true;
    };
    let haystack = [
        item.name.as_str(),
        item.path.as_str(),
        item.github_repo.as_deref().unwrap_or(""),
        item.repository_id.as_deref().unwrap_or(""),
        item.repo_summary.as_deref().unwrap_or(""),
    ]
    .join(" ")
    .to_ascii_lowercase();
    let q_lower = q.to_ascii_lowercase();
    if haystack.contains(&q_lower) {
        return true;
    }
    q_lower
        .split_whitespace()
        .all(|token| haystack.contains(token) || is_subsequence(token, &haystack))
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut n = needle.chars();
    let Some(mut cur) = n.next() else {
        return true;
    };
    for h in haystack.chars() {
        if h == cur {
            match n.next() {
                Some(next) => cur = next,
                None => return true,
            }
        }
    }
    false
}

/// Formats the `Pacific-Thread-ID: <chat_id>` git commit trailer line.
pub fn format_thread_commit_trailer(chat_id: &str) -> String {
    format!("{THREAD_COMMIT_TRAILER_KEY}: {}", chat_id.trim())
}

/// Extracts all unique `Pacific-Thread-ID` trailer values from a git commit message.
pub fn extract_thread_ids_from_commit_message(msg: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for line in msg.lines() {
        let trimmed = line.trim();
        if let Some((key, value)) = trimmed.split_once(':')
            && key.trim().eq_ignore_ascii_case(THREAD_COMMIT_TRAILER_KEY)
        {
            let id = value.trim();
            if !id.is_empty() && seen.insert(id.to_owned()) {
                ids.push(id.to_owned());
            }
        }
    }
    ids
}

fn extract_tool_file_touch(call: &ToolCall, cwd_prefix: Option<&str>) -> Option<(String, &'static str)> {
    let (raw_path, op) = match call {
        ToolCall::WriteFile { path, .. } => (path.as_str(), "write"),
        ToolCall::EditFile { path, .. } => (path.as_str(), "edit"),
        ToolCall::ApplyPatch { path: Some(path) } => (path.as_str(), "patch"),
        ToolCall::ReadFile { path } => (path.as_str(), "read"),
        _ => return None,
    };
    let normalized = normalize_touch_path(raw_path, cwd_prefix);
    (!normalized.is_empty()).then_some((normalized, op))
}

fn normalize_touch_path(raw: &str, cwd_prefix: Option<&str>) -> String {
    let mut s = raw.trim().replace('\\', "/");
    if let Some(cwd) = cwd_prefix {
        let cwd_norm = cwd.trim().replace('\\', "/");
        let cwd_trimmed = cwd_norm.trim_end_matches('/');
        if !cwd_trimmed.is_empty()
            && let Some(rest) = s.strip_prefix(cwd_trimmed)
            && let Some(stripped) = rest.strip_prefix('/')
        {
            s = stripped.to_owned();
        }
    }
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped.to_owned();
    }
    s
}

fn format_tool_summary(call: &ToolCall, is_error: bool, exit_code: Option<i32>) -> String {
    let mut line = match call {
        ToolCall::Exec { command } => format!("exec: {}", clip_chars(command, 160)),
        ToolCall::ReadFile { path } => format!("read: {path}"),
        ToolCall::WriteFile { path, .. } => format!("write: {path}"),
        ToolCall::EditFile { path, .. } => format!("edit: {path}"),
        ToolCall::ApplyPatch { path: Some(path) } => format!("patch: {path}"),
        ToolCall::ApplyPatch { path: None } => "patch".into(),
        ToolCall::Search { pattern, path: Some(path) } => format!("search: {pattern} in {path}"),
        ToolCall::Search { pattern, path: None } => format!("search: {pattern}"),
        ToolCall::Glob { pattern } => format!("glob: {pattern}"),
        ToolCall::WebFetch { url, .. } => format!("fetch: {url}"),
        ToolCall::WebSearch { query } => format!("web search: {query}"),
        ToolCall::Todo { items } => {
            let done = items.iter().filter(|i| i.done).count();
            format!("todo: {done}/{} done", items.len())
        }
        ToolCall::Mcp { server, tool, .. } => format!("mcp: {server}/{tool}"),
        ToolCall::Unknown { name, .. } => name.clone(),
    };
    if let Some(code) = exit_code {
        line.push_str(&format!(" [exit {code}]"));
    }
    if is_error {
        line.push_str(" (error)");
    }
    line
}

fn extract_refs(text: &str, commit_shas: &mut HashSet<String>, pr_numbers: &mut HashSet<String>) {
    static SHA_CONTEXT_RE: OnceLock<Regex> = OnceLock::new();
    static FULL_SHA_RE: OnceLock<Regex> = OnceLock::new();
    static PR_RE: OnceLock<Regex> = OnceLock::new();

    let sha_ctx = SHA_CONTEXT_RE
        .get_or_init(|| Regex::new(r"(?i)\b(?:commit|sha|rev)\s*[:=]?\s*([0-9a-f]{7,40})\b").unwrap());
    let full_sha = FULL_SHA_RE.get_or_init(|| Regex::new(r"\b([0-9a-f]{40})\b").unwrap());
    let pr_re = PR_RE.get_or_init(|| Regex::new(r"(?i)(?:\bPR\s*#|/pull/|#)(\d{1,7})\b").unwrap());

    for cap in sha_ctx.captures_iter(text) {
        if let Some(m) = cap.get(1) {
            commit_shas.insert(m.as_str().to_ascii_lowercase());
        }
    }
    for cap in full_sha.captures_iter(text) {
        if let Some(m) = cap.get(1) {
            commit_shas.insert(m.as_str().to_ascii_lowercase());
        }
    }
    for cap in pr_re.captures_iter(text) {
        if let Some(m) = cap.get(1) {
            pr_numbers.insert(m.as_str().to_owned());
        }
    }
}

fn is_hex_sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{out}…")
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pacific_doc::{MessageRole, MessageStatus};
    use pacific_proto::{AccessMode, SandboxLevel, SessionStatus, ThreadConfig};

    fn make_chat(id: &str, title: &str, space_id: Option<&str>, ts: DateTime<Utc>) -> Thread {
        Thread {
            id: id.into(),
            device_id: "dev-mac".into(),
            title: Some(title.into()),
            archived: false,
            cwd: Some("/work/pacific".into()),
            branch: Some("feat/meta".into()),
            checkout_id: None,
            source_context: None,
            config: Some(ThreadConfig {
                harness: HarnessId::ClaudeCode,
                model: Some("claude-opus-4".into()),
                reasoning: None,
                unrecognized_reasoning: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::DangerFullAccess,
                unrecognized_sandbox: None,
                access: AccessMode::FullAccess,
                plan: false,
            }),
            last_message_preview: None,
            last_message_at: Some(ts),
            created_at: ts - Duration::minutes(10),
            harness_session_id: None,
            harness_session_cwd: None,
            harness_session_harness: None,
            space_id: space_id.map(str::to_owned),
            last_seen_at: Some(ts),
            room_gen: Some(2),
            parent_thread_id: None,
            child_kind: None,
            sleep: None,
            host_epoch: 0,
            dormant_cloud_device_id: None,
            role: None,
            goal: None,
            coordinator_id: None,
            archived_at: None,
            artifacts: Vec::new(),
            opening: false,
            root_chat_id: Some(id.into()),
            depth: 0,
            tree_path: None,
            isolation: Some(ThreadIsolation::Worktree),
            stacked_on: None,
            labels: vec!["wave-2a".into()],
        }
    }

    fn text_entry(id: &str, role: MessageRole, text: &str, ts_ms: i64) -> SessionMessageEntry {
        SessionMessageEntry {
            id: id.into(),
            role,
            parts: vec![MessagePart::Text {
                id: format!("{id}-t"),
                text: text.into(),
            }],
            created_at: ts_ms,
            device_id: "dev-mac".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        }
    }

    fn tool_entry(
        id: &str,
        call: ToolCall,
        output: Option<&str>,
        is_error: bool,
        ts_ms: i64,
    ) -> SessionMessageEntry {
        SessionMessageEntry {
            id: id.into(),
            role: MessageRole::Assistant,
            parts: vec![MessagePart::Tool {
                id: format!("{id}-tool"),
                call,
                is_error,
                resolved: true,
                output: output.map(str::to_owned),
                diff: None,
                output_ref: None,
                output_bytes: None,
                diff_ref: None,
                diff_stats: None,
                subagent_ref: None,
                subagent_status: None,
                subagent_tail: None,
                preview_paths: Vec::new(),
                exit_code: if is_error { Some(1) } else { Some(0) },
                output_truncated: false,
                output_lines: None,
                review: None,
                threads: Vec::new(),
                privacy_suppressed: false,
                execution_key: None,
            }],
            created_at: ts_ms,
            device_id: "dev-mac".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        }
    }

    #[test]
    fn space_search_indexes_only_visible_messages() {
        use pacific_proto::agent_messages::{agent_message, delegated_message, quote_headers};
        let index = SearchIndex::in_memory().unwrap();
        let mut chat = make_chat("lead", "Space", None, Utc::now());
        chat.role = Some(pacific_proto::ThreadRole::Coordinator);
        let report = agent_message("secretlead", "a", "internalreport");
        chat.last_message_preview = Some(report.chars().take(120).collect());
        let entries = [
            text_entry("a", MessageRole::User, &report, 1),
            text_entry("b", MessageRole::User, &delegated_message("b", "b", "handover"), 2),
            text_entry("c", MessageRole::User, &pacific_proto::delegation::opening_message(Some("privatewake"), None, None), 3),
            text_entry("d", MessageRole::Assistant, "scratchpad", 4),
            tool_entry("e", ToolCall::Exec { command: "privatecommand".into() }, Some("privateresult"), false, 5),
            text_entry("f", MessageRole::User, &quote_headers(&agent_message("c", "c", "userquote")), 6),
            text_entry("reply:g", MessageRole::Assistant, "published", 7),
        ];
        let hits = |q: &str| index.search_threads(q, false, 10).unwrap().len();
        index.index_chat(&chat, "idle", None, None, 0, &entries[..5]).unwrap();
        assert_eq!(hits("secretlead"), 0, "no preview fallback");
        index.index_chat(&chat, "idle", None, None, 0, &entries).unwrap();
        for q in ["internalreport", "handover", "privatewake", "scratchpad", "privatecommand", "privateresult"] {
            assert_eq!(hits(q), 0, "{q}");
        }
        assert_eq!(hits("userquote"), 1);
        assert_eq!(hits("published"), 1);
        chat.role = None;
        index.index_chat(&chat, "idle", None, None, 0, &entries).unwrap();
        assert_eq!(hits("internalreport"), 1);
        assert_eq!(hits("privateresult"), 1);
    }

    #[test]
    fn fts5_keyword_phrase_punctuation_escaping_and_bm25_ranking() {
        let index = SearchIndex::in_memory().unwrap();
        let now = Utc::now();

        let c1 = make_chat("c-strong", "Rate limit backoff design", Some("sp-1"), now);
        let c2 = make_chat("c-weak", "General cleanup", Some("sp-1"), now - Duration::hours(1));
        let c3 = make_chat("c-other", "Database migration", Some("sp-1"), now);

        index
            .index_chat(
                &c1,
                "completed",
                Some("pacific"),
                Some("repo-pacific"),
                1,
                &[text_entry(
                    "m1",
                    MessageRole::Assistant,
                    "Implemented token bucket rate limit with exponential backoff in PR #42 and commit abc1234deadbeef.",
                    now.timestamp_millis(),
                )],
            )
            .unwrap();
        index
            .index_chat(
                &c2,
                "completed",
                Some("pacific"),
                Some("repo-pacific"),
                0,
                &[text_entry(
                    "m2",
                    MessageRole::Assistant,
                    "Cleaned up docs; briefly mentioned rate limit once at the end.",
                    now.timestamp_millis(),
                )],
            )
            .unwrap();
        index
            .index_chat(
                &c3,
                "completed",
                Some("pacific"),
                Some("repo-pacific"),
                0,
                &[text_entry(
                    "m3",
                    MessageRole::Assistant,
                    "Added SQLite migration for users table (no throttling here).",
                    now.timestamp_millis(),
                )],
            )
            .unwrap();

        // Exact phrase + BM25 ranking: title + repeated mention should beat single body mention.
        let hits = index.search_threads("\"rate limit\"", false, 10).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].chat_id, "c-strong");
        assert!(hits[0].score > hits[1].score);
        assert!(hits[0].match_snippet.as_deref().unwrap_or("").contains("rate limit"));

        // Punctuation, quotes, and FTS5 operators must never cause syntax errors.
        for gnarly in [
            "rate\"limit",
            "foo AND (bar OR NOT baz)*:^",
            "!!! ??? --- ()",
            "NEAR/3 \"unclosed quote",
            "commit:abc1234 pr:#42",
        ] {
            let res = index.search_threads(gnarly, false, 10);
            assert!(res.is_ok(), "query `{gnarly}` failed: {res:?}");
        }

        // PR and commit filters work on extracted refs.
        let pr_hits = index.search_threads("pr:42 commit:abc1234", false, 10).unwrap();
        assert_eq!(pr_hits.len(), 1);
        assert_eq!(pr_hits[0].chat_id, "c-strong");
    }

    #[test]
    fn file_touch_reverse_index_exact_suffix_and_multi_thread() {
        let index = SearchIndex::in_memory().unwrap();
        let now = Utc::now();

        let c1 = make_chat("c-write", "Refactor delegation", Some("sp-1"), now);
        let c2 = make_chat(
            "c-read",
            "Audit delegation",
            Some("sp-1"),
            now - Duration::minutes(30),
        );
        let c3 = make_chat("c-unrelated", "Touch UI", Some("sp-1"), now);

        index
            .index_chat(
                &c1,
                "completed",
                Some("pacific"),
                Some("repo-pacific"),
                0,
                &[tool_entry(
                    "t1",
                    ToolCall::EditFile {
                        path: "/work/pacific/crates/engine/src/delegation.rs".into(),
                        old_string: None,
                        new_string: None,
                    },
                    Some("edited"),
                    false,
                    now.timestamp_millis(),
                )],
            )
            .unwrap();
        index
            .index_chat(
                &c2,
                "completed",
                Some("pacific"),
                Some("repo-pacific"),
                0,
                &[tool_entry(
                    "t2",
                    ToolCall::ReadFile {
                        path: "crates/engine/src/delegation.rs".into(),
                    },
                    Some("ok"),
                    false,
                    (now - Duration::minutes(30)).timestamp_millis(),
                )],
            )
            .unwrap();
        index
            .index_chat(
                &c3,
                "completed",
                Some("pacific"),
                Some("repo-pacific"),
                0,
                &[tool_entry(
                    "t3",
                    ToolCall::WriteFile {
                        path: "src/app.tsx".into(),
                        content: None,
                    },
                    Some("ok"),
                    false,
                    now.timestamp_millis(),
                )],
            )
            .unwrap();

        // Suffix match returns both threads, ranking write/edit ahead of read.
        let suffix_hits = index.search_threads("file:delegation.rs", false, 10).unwrap();
        assert_eq!(suffix_hits.len(), 2);
        assert_eq!(suffix_hits[0].chat_id, "c-write");
        assert_eq!(
            suffix_hits[0].matched_files,
            vec!["crates/engine/src/delegation.rs"]
        );

        // Exact path match.
        let exact_hits = index
            .search_threads("file:crates/engine/src/delegation.rs", false, 10)
            .unwrap();
        assert_eq!(exact_hits.len(), 2);

        // Explicit record_file_touch with commit SHA + delete_chat cleanup.
        index
            .record_file_touch(
                "c-unrelated",
                Some("repo-pacific"),
                "crates/engine/src/delegation.rs",
                "patch",
                Some("deadbeef1234"),
                now + Duration::minutes(5),
            )
            .unwrap();
        let after_touch = index
            .search_threads("file:delegation.rs commit:deadbeef", false, 10)
            .unwrap();
        assert_eq!(after_touch.len(), 1);
        assert_eq!(after_touch[0].chat_id, "c-unrelated");

        index.delete_chat("c-unrelated").unwrap();
        let after_delete = index
            .search_threads("file:delegation.rs commit:deadbeef", false, 10)
            .unwrap();
        assert!(after_delete.is_empty());
    }

    #[test]
    fn query_dsl_parses_structured_filters_and_relative_dates() {
        let now = DateTime::parse_from_rfc3339("2026-12-24T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let q = ThreadQuery::parse_at(
            r#"file:delegation.rs after:7d before:24h status:completed harness:codex model:gpt-5 label:urgent branch:feat/meta depth:2 parent:root-1 tree:root-1 repo:org/pacific project:pacific device:dev-mac commit:abcd123 pr:#99 archived:true "rate limit" retry"#,
            now,
        );
        assert_eq!(q.files, vec!["delegation.rs"]);
        assert_eq!(q.status.as_deref(), Some("completed"));
        assert_eq!(q.harness.as_deref(), Some("codex"));
        assert_eq!(q.model.as_deref(), Some("gpt-5"));
        assert_eq!(q.labels, vec!["urgent"]);
        assert_eq!(q.branch.as_deref(), Some("feat/meta"));
        assert_eq!(q.depth, Some(2));
        assert_eq!(q.parent.as_deref(), Some("root-1"));
        assert_eq!(q.tree.as_deref(), Some("root-1"));
        assert_eq!(q.repo.as_deref(), Some("org/pacific"));
        assert_eq!(q.project.as_deref(), Some("pacific"));
        assert_eq!(q.device.as_deref(), Some("dev-mac"));
        assert_eq!(q.commit.as_deref(), Some("abcd123"));
        assert_eq!(q.pr.as_deref(), Some("99"));
        assert_eq!(q.archived, Some(true));
        assert_eq!(q.after, Some(now - Duration::days(7)));
        assert_eq!(q.before, Some(now - Duration::hours(24)));
        assert_eq!(q.phrases, vec!["rate limit"]);
        assert_eq!(q.keywords, vec!["retry"]);
    }

    #[test]
    fn space_discovery_groups_repos_counts_threads_and_caches_summaries() {
        let readme_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            readme_dir.path().join("README.md"),
            "# Pacific\n\n[![CI](https://example.com/ci.svg)](https://example.com)\n\nLocal-first meta-harness for orchestrating coding agents. Second sentence ignored.\n",
        )
        .unwrap();

        let cargo_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            cargo_dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\ndescription = \"Fast SQLite search index crate.\"\n",
        )
        .unwrap();

        assert_eq!(
            summarize_repo_dir(readme_dir.path()).as_deref(),
            Some("Local-first meta-harness for orchestrating coding agents.")
        );
        assert_eq!(
            summarize_repo_dir(cargo_dir.path()).as_deref(),
            Some("Fast SQLite search index crate.")
        );

        let now = Utc::now();
        let spaces = vec![
            Space {
                id: "sp-main".into(),
                device_id: "dev-mac".into(),
                path: readme_dir.path().to_string_lossy().into_owned(),
                name: Some("pacific".into()),
                git_detected: true,
                git_checked_at: None,
                checkout_id: Some("chk-1".into()),
                repository_id: Some("github.com/org/pacific".into()),
                github_repo: Some("org/pacific".into()),
                icon: None,
                created_at: now - Duration::days(10),
            },
            Space {
                id: "sp-wt".into(),
                device_id: "dev-mac".into(),
                path: format!("{}-wt", readme_dir.path().to_string_lossy()),
                name: Some("pacific-wt".into()),
                git_detected: true,
                git_checked_at: None,
                checkout_id: Some("chk-2".into()),
                repository_id: Some("github.com/org/pacific".into()),
                github_repo: Some("org/pacific".into()),
                icon: None,
                created_at: now - Duration::days(2),
            },
            Space {
                id: "sp-cargo".into(),
                device_id: "dev-linux".into(),
                path: cargo_dir.path().to_string_lossy().into_owned(),
                name: Some("demo".into()),
                git_detected: true,
                git_checked_at: None,
                checkout_id: None,
                repository_id: Some("github.com/org/demo".into()),
                github_repo: Some("org/demo".into()),
                icon: None,
                created_at: now - Duration::days(5),
            },
        ];
        let devices = vec![
            Device {
                id: "dev-mac".into(),
                name: "MacBook Pro".into(),
                platform: "macos".into(),
                last_seen_at: Some(now),
                created_at: None,
                version: None,
                cursor_sdk_version: None,
                capabilities: vec![],
            },
            Device {
                id: "dev-linux".into(),
                name: "Build Box".into(),
                platform: "linux".into(),
                last_seen_at: Some(now),
                created_at: None,
                version: None,
                cursor_sdk_version: None,
                capabilities: vec![],
            },
        ];
        let c1 = make_chat("c1", "Active work", Some("sp-main"), now);
        let c2 = make_chat("c2", "Waiting work", Some("sp-wt"), now - Duration::minutes(5));
        let sessions = vec![
            Session {
                last_turn_outcome: None,
                terminal_activity: None,
                last_completed_turn: None,
                thread_id: "c1".into(),
                device_id: "dev-mac".into(),
                status: SessionStatus::Working,
                started_at: Some(now),
                updated_at: now,
                running_subagents: 0,
                background_tasks: vec![],
                waiting: None,
                blocked_on_wait: false,
            },
            Session {
                last_turn_outcome: None,
                terminal_activity: None,
                last_completed_turn: None,
                thread_id: "c2".into(),
                device_id: "dev-mac".into(),
                status: SessionStatus::Working,
                started_at: Some(now),
                updated_at: now,
                running_subagents: 0,
                background_tasks: vec![],
                waiting: None,
                blocked_on_wait: true,
            },
        ];

        let index = SearchIndex::in_memory().unwrap();
        let grouped = index.discover_spaces(
            &spaces,
            &devices,
            &[c1.clone(), c2.clone()],
            &sessions,
            Some("meta-harness"),
            None,
            false,
            Some(true),
        );
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].id, "sp-main");
        assert_eq!(grouped[0].device_name.as_deref(), Some("MacBook Pro"));
        assert_eq!(grouped[0].active_thread_count, 1);
        assert_eq!(grouped[0].waiting_thread_count, 1);
        assert_eq!(grouped[0].total_thread_count, 2);
        assert_eq!(grouped[0].worktrees.len(), 1);
        assert_eq!(
            grouped[0].repo_summary.as_deref(),
            Some("Local-first meta-harness for orchestrating coding agents.")
        );

        let all_with_wt = index.discover_spaces(
            &spaces,
            &devices,
            &[c1, c2],
            &sessions,
            None,
            None,
            true,
            None,
        );
        assert_eq!(all_with_wt.len(), 3);
        let demo = all_with_wt.iter().find(|s| s.id == "sp-cargo").unwrap();
        assert_eq!(
            demo.repo_summary.as_deref(),
            Some("Fast SQLite search index crate.")
        );

        let by_device = index.discover_spaces(
            &spaces,
            &devices,
            &[],
            &[],
            None,
            Some("build box"),
            true,
            None,
        );
        assert_eq!(by_device.len(), 1);
        assert_eq!(by_device[0].id, "sp-cargo");
    }

    #[test]
    fn commit_trailer_round_trips() {
        let trailer = format_thread_commit_trailer("chat-abc-123");
        assert_eq!(trailer, "Pacific-Thread-ID: chat-abc-123");
        let msg = format!(
            "feat: add search index\n\nBody text.\n\n{trailer}\npacific-thread-id: chat-xyz-789\n{trailer}\n"
        );
        assert_eq!(
            extract_thread_ids_from_commit_message(&msg),
            vec!["chat-abc-123", "chat-xyz-789"]
        );
    }

    #[test]
    fn open_persists_wal_sqlite_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        {
            let idx = SearchIndex::open(dir.path()).unwrap();
            let c = make_chat("persist-1", "Persistent thread", Some("sp-1"), now);
            idx.index_chat(
                &c,
                "completed",
                Some("pacific"),
                None,
                0,
                &[text_entry("m1", MessageRole::User, "hello sqlite wal", now.timestamp_millis())],
            )
            .unwrap();
        }
        assert!(dir.path().join(SEARCH_INDEX_FILENAME).exists());
        let reopened = SearchIndex::open(dir.path()).unwrap();
        let hits = reopened.search_threads("sqlite", false, 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].chat_id, "persist-1");
    }

    #[test]
    fn parse_time_filter_overflow_returns_none_without_panicking() {
        let now = Utc::now();
        assert!(parse_time_filter("9999999999999999d", now).is_none());
        assert!(parse_time_filter("9999999999999999w", now).is_none());
        assert!(parse_time_filter("9999999999999999h", now).is_none());
        assert!(parse_time_filter("9999999999999999m", now).is_none());
        // Should also never panic through ThreadQuery::parse_at.
        let q = ThreadQuery::parse_at("after:9999999999999999d status:completed", now);
        assert!(q.after.is_none());
        assert_eq!(q.status.as_deref(), Some("completed"));
    }

    #[test]
    fn fts_filter_pushdown_ignores_archived_noise_and_punctuation_tokens() {
        let index = SearchIndex::in_memory().unwrap();
        let now = Utc::now();

        // Insert 520 archived threads matching the token so naive FTS LIMIT 500 would hide target.
        for i in 0..520 {
            let mut archived = make_chat(
                &format!("arch-{i:04}"),
                &format!("needle {i}"),
                Some("sp-other"),
                now,
            );
            archived.archived = true;
            index
                .index_chat(
                    &archived,
                    "completed",
                    Some("other"),
                    None,
                    0,
                    &[text_entry(
                        &format!("am-{i}"),
                        MessageRole::Assistant,
                        "needle needle needle archived hit",
                        now.timestamp_millis(),
                    )],
                )
                .unwrap();
        }

        let live = make_chat("live-target", "Live match", Some("sp-live"), now);
        index
            .index_chat(
                &live,
                "completed",
                Some("live"),
                None,
                0,
                &[text_entry(
                    "lm-1",
                    MessageRole::Assistant,
                    "needle single live hit",
                    now.timestamp_millis(),
                )],
            )
            .unwrap();

        let hits = index
            .search_threads("needle project:sp-live", false, 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].chat_id, "live-target");

        // Punctuation-only bare tokens alongside valid structured filters must not return empty.
        let filtered = index
            .search_threads("project:sp-live status:completed !!!", false, 10)
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].chat_id, "live-target");
    }

    #[test]
    fn commit_filter_escapes_like_wildcards() {
        let index = SearchIndex::in_memory().unwrap();
        let now = Utc::now();
        let c = make_chat("c-hex", "Commit chat", Some("sp-1"), now);
        index
            .index_chat(&c, "completed", Some("pacific"), None, 0, &[])
            .unwrap();
        index
            .record_file_touch("c-hex", None, "src/lib.rs", "edit", Some("abcdef123456"), now)
            .unwrap();

        assert!(
            index
                .search_threads("commit:abc%123", false, 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            index
                .search_threads("commit:abc_ef1", false, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            index
                .search_threads("commit:abcdef1", false, 10)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn fts_filter_pushdown_finds_label_commit_and_pr_behind_500_noise_hits() {
        let index = SearchIndex::in_memory().unwrap();
        let now = Utc::now();

        for i in 0..520 {
            let mut noise = make_chat(
                &format!("noise-{i:04}"),
                &format!("needle noise {i}"),
                Some("sp-1"),
                now,
            );
            noise.labels = vec!["other-label".into()];
            index
                .index_chat(
                    &noise,
                    "completed",
                    Some("pacific"),
                    None,
                    0,
                    &[text_entry(
                        &format!("nm-{i}"),
                        MessageRole::Assistant,
                        "needle needle needle unrelated noise",
                        now.timestamp_millis(),
                    )],
                )
                .unwrap();
        }

        let mut target = make_chat("target-rare", "Rare target", Some("sp-1"), now);
        target.labels = vec!["SpecialTag".into()];
        index
            .index_chat(
                &target,
                "completed",
                Some("pacific"),
                None,
                0,
                &[text_entry(
                    "tm-1",
                    MessageRole::Assistant,
                    "needle once in commit cafebabe1234 PR #777",
                    now.timestamp_millis(),
                )],
            )
            .unwrap();

        let by_label = index
            .search_threads("needle label:specialtag", false, 10)
            .unwrap();
        assert_eq!(by_label.len(), 1);
        assert_eq!(by_label[0].chat_id, "target-rare");

        let by_commit = index
            .search_threads("needle commit:cafebabe", false, 10)
            .unwrap();
        assert_eq!(by_commit.len(), 1);
        assert_eq!(by_commit[0].chat_id, "target-rare");

        let by_pr = index.search_threads("needle pr:777", false, 10).unwrap();
        assert_eq!(by_pr.len(), 1);
        assert_eq!(by_pr[0].chat_id, "target-rare");
    }

    #[cfg(unix)]
    #[test]
    fn open_sets_private_dir_db_and_sidecar_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let store_dir = tmp.path().join("private-search");
        std::fs::create_dir_all(&store_dir).unwrap();
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _idx = SearchIndex::open(&store_dir).unwrap();
        assert_eq!(
            std::fs::metadata(&store_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let db_path = store_dir.join(SEARCH_INDEX_FILENAME);
        assert_eq!(
            std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        for suffix in ["-wal", "-shm"] {
            let sidecar = store_dir.join(format!("{SEARCH_INDEX_FILENAME}{suffix}"));
            if sidecar.exists() {
                assert_eq!(
                    std::fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
    }

    #[test]
    fn proposed_plan_search_indexes_the_body_without_protocol_or_actions() {
        let index = SearchIndex::in_memory().unwrap();
        let chat = make_chat("plan", "Release", None, Utc::now());
        let mut entry = text_entry("m", MessageRole::Assistant, "<proposed_plan>shipit</proposed_plan>", 1);
        entry.parts.push(MessagePart::Text { id: "reply:drive-plan:abc".into(), text: "Open in Drive".into() });
        index.index_chat(&chat, "completed", None, None, 0, &[entry]).unwrap();
        assert_eq!(index.search_threads("shipit", false, 10).unwrap().len(), 1);
        for noise in ["proposed", "Drive"] {
            assert!(index.search_threads(noise, false, 10).unwrap().is_empty());
        }
    }
}
