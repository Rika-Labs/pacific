//! Tree-scoped, atomic, **non-waking** coordination board backed by SQLite.
//!
//! Provides:
//! 1. Monotonic `seq` posts with key-based in-place upsert (`since_seq` pollers
//!    observe updates with a fresh `seq`, and omitted `metadata` preserves prior
//!    metadata).
//! 2. Atomic lease claims with CAS `revision`, TTL expiry, owner-only release,
//!    acyclic `blocked_by` DAG enforcement, and component-boundary `write_scopes`
//!    conflict detection.
//! 3. Bounded per-proposal voting with re-vote updates, quorum checks, and tie
//!    detection.
//!
//! Every write is strictly non-waking: mutations return structured results only
//! and never trigger wake notifications or message storms.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use pacific_proto::{BoardClaim, BoardPost, BoardVoteTally};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

const DB_FILENAME: &str = "tree-board.sqlite3";

/// Maximum number of posts returned by a single [`TreeBoard::read`] call.
pub const MAX_READ_LIMIT: usize = 500;
/// Maximum UTF-8 byte length of a single board post body (128 KiB).
pub const MAX_POST_BODY_BYTES: usize = 128 * 1024;
/// Maximum serialized JSON byte length of a single board post's metadata (32 KiB).
pub const MAX_POST_METADATA_BYTES: usize = 32 * 1024;
/// Maximum unkeyed posts retained per tree root (oldest unkeyed posts pruned automatically).
pub const MAX_POSTS_PER_TREE: usize = 2_000;
/// Maximum keyed posts retained per tree root (oldest keyed posts pruned automatically).
pub const MAX_KEYED_POSTS_PER_TREE: usize = 2_000;
/// Maximum distinct voters permitted on a single proposal.
pub const MAX_VOTERS_PER_PROPOSAL: usize = 256;
/// Maximum proposals retained per tree root (least-recently-voted pruned automatically).
pub const MAX_PROPOSALS_PER_TREE: usize = 128;
/// Default lease TTL in seconds when a claim specifies `ttl_secs == 0`.
pub const DEFAULT_CLAIM_TTL_SECS: u64 = 300;
/// Maximum claim lease TTL in seconds (24 hours).
pub const MAX_CLAIM_TTL_SECS: u64 = 86_400;
/// Maximum UTF-8 byte length of a normalized vote choice.
pub const MAX_VOTE_CHOICE_BYTES: usize = 128;

/// Errors returned by [`TreeBoard`] operations.
#[derive(Debug, Error)]
pub enum BoardError {
    #[error("invalid board input: {0}")]
    InvalidInput(String),
    #[error("dependency cycle detected for claim '{key}': {cycle:?}")]
    DependencyCycle { key: String, cycle: Vec<String> },
    #[error("proposal '{proposal_id}' reached maximum of {max} voters")]
    VoterLimitReached { proposal_id: String, max: usize },
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Paginated slice of posts returned by [`TreeBoard::read`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardReadResult {
    pub posts: Vec<BoardPost>,
    pub latest_seq: u64,
}

/// Overlap between a requested write scope and an active claim held by another owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteScopeConflict {
    pub requested_scope: String,
    pub conflicting_scope: String,
    pub held_by_key: String,
    pub held_by_owner: String,
}

/// Request payload for [`TreeBoard::claim`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimRequest {
    pub root_id: String,
    pub key: String,
    pub owner_chat_id: String,
    pub ttl_secs: u64,
    #[serde(default)]
    pub write_scopes: Vec<String>,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub expected_revision: Option<u64>,
    #[serde(default)]
    pub strict_write_scopes: bool,
}

/// Result of attempting an atomic [`TreeBoard::claim`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum ClaimOutcome {
    Acquired {
        claim: BoardClaim,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scope_conflicts: Vec<WriteScopeConflict>,
    },
    AlreadyHeld {
        current: BoardClaim,
    },
    Blocked {
        unresolved_blockers: Vec<String>,
    },
    ScopeConflict {
        conflicts: Vec<WriteScopeConflict>,
    },
    RevisionConflict {
        expected: u64,
        actual: u64,
        current: Option<BoardClaim>,
    },
}

/// Result of calling [`TreeBoard::release`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum ReleaseOutcome {
    Released {
        key: String,
        completed: bool,
        unblocked_keys: Vec<String>,
    },
    NotFound,
    NotOwner {
        owner_chat_id: String,
    },
}

/// Thread-safe SQLite-backed coordination board strictly scoped by `root_chat_id`.
#[derive(Clone)]
pub struct TreeBoard {
    conn: Arc<Mutex<Connection>>,
}

impl std::fmt::Debug for TreeBoard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TreeBoard").finish_non_exhaustive()
    }
}

impl TreeBoard {
    /// Opens (or creates) `{store_root}/tree-board.sqlite3` in WAL mode.
    pub fn open(store_root: &Path) -> Result<Self, BoardError> {
        create_private_dir(store_root)
            .map_err(|e| BoardError::InvalidInput(format!("failed to create store_root: {e}")))?;
        tighten_dir_mode_0700(store_root, "tree board dir");
        let db_path = store_root.join(DB_FILENAME);
        precreate_private_sqlite_file(&db_path)
            .map_err(|e| BoardError::InvalidInput(format!("failed to precreate db: {e}")))?;
        let conn = Connection::open(&db_path)?;
        tighten_file_mode_0600(&db_path, "tree board db");
        configure_connection(&conn)?;
        init_schema(&conn)?;
        tighten_sqlite_sidecars(&db_path);
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Creates an ephemeral in-memory board for tests.
    pub fn in_memory() -> Result<Self, BoardError> {
        let conn = Connection::open_in_memory()?;
        configure_connection(&conn)?;
        init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Posts a message to `(root_id, topic)` with a monotonic per-tree `seq`.
    ///
    /// When `key` matches an existing post in the same `(root_id, topic)`, the
    /// post is updated in place with a **fresh `seq`** so `since_seq` pollers
    /// observe the revision. Omitting `metadata` preserves the existing metadata.
    pub fn post(
        &self,
        root_id: &str,
        topic: &str,
        author_chat_id: &str,
        body: &str,
        key: Option<&str>,
        metadata: Option<Value>,
    ) -> Result<BoardPost, BoardError> {
        require_non_empty(root_id, "root_id")?;
        require_non_empty(topic, "topic")?;
        require_non_empty(author_chat_id, "author_chat_id")?;
        if body.len() > MAX_POST_BODY_BYTES {
            return Err(BoardError::InvalidInput(format!(
                "post body exceeds maximum size of {MAX_POST_BODY_BYTES} bytes"
            )));
        }
        let norm_key = match key {
            Some(k) => {
                let trimmed = k.trim();
                if trimmed.is_empty() {
                    return Err(BoardError::InvalidInput("key must not be blank".to_string()));
                }
                Some(trimmed.to_string())
            }
            None => None,
        };
        let now_ms = Utc::now().timestamp_millis();

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq = allocate_next_seq(&tx, root_id)?;

        let (final_meta, created_at_ms) = if let Some(ref k) = norm_key {
            let existing: Option<(String, i64)> = tx
                .query_row(
                    "SELECT metadata_json, created_at_ms
                     FROM board_posts
                     WHERE root_id = ?1 AND topic = ?2 AND post_key = ?3",
                    params![root_id, topic, k],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((existing_meta_json, existing_created_ms)) = existing {
                let merged_meta = match metadata {
                    Some(v) => v,
                    None => serde_json::from_str(&existing_meta_json)?,
                };
                let meta_json = serde_json::to_string(&merged_meta)?;
                if meta_json.len() > MAX_POST_METADATA_BYTES {
                    return Err(BoardError::InvalidInput(format!(
                        "post metadata exceeds maximum size of {MAX_POST_METADATA_BYTES} bytes"
                    )));
                }
                tx.execute(
                    "UPDATE board_posts
                     SET seq = ?1, author_chat_id = ?2, body = ?3,
                         metadata_json = ?4, updated_at_ms = ?5
                     WHERE root_id = ?6 AND topic = ?7 AND post_key = ?8",
                    params![
                        i64::try_from(seq).unwrap_or(i64::MAX),
                        author_chat_id,
                        body,
                        meta_json,
                        now_ms,
                        root_id,
                        topic,
                        k,
                    ],
                )?;
                (merged_meta, existing_created_ms)
            } else {
                let final_meta = metadata.unwrap_or(Value::Null);
                let meta_json = serde_json::to_string(&final_meta)?;
                if meta_json.len() > MAX_POST_METADATA_BYTES {
                    return Err(BoardError::InvalidInput(format!(
                        "post metadata exceeds maximum size of {MAX_POST_METADATA_BYTES} bytes"
                    )));
                }
                tx.execute(
                    "INSERT INTO board_posts
                         (root_id, seq, topic, post_key, author_chat_id, body, metadata_json, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        root_id,
                        i64::try_from(seq).unwrap_or(i64::MAX),
                        topic,
                        k,
                        author_chat_id,
                        body,
                        meta_json,
                        now_ms,
                        now_ms,
                    ],
                )?;
                prune_old_posts(&tx, root_id, seq)?;
                (final_meta, now_ms)
            }
        } else {
            let final_meta = metadata.unwrap_or(Value::Null);
            let meta_json = serde_json::to_string(&final_meta)?;
            if meta_json.len() > MAX_POST_METADATA_BYTES {
                return Err(BoardError::InvalidInput(format!(
                    "post metadata exceeds maximum size of {MAX_POST_METADATA_BYTES} bytes"
                )));
            }
            tx.execute(
                "INSERT INTO board_posts
                     (root_id, seq, topic, post_key, author_chat_id, body, metadata_json, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8)",
                params![
                    root_id,
                    i64::try_from(seq).unwrap_or(i64::MAX),
                    topic,
                    author_chat_id,
                    body,
                    meta_json,
                    now_ms,
                    now_ms,
                ],
            )?;
            prune_old_posts(&tx, root_id, seq)?;
            (final_meta, now_ms)
        };

        tx.commit()?;
        Ok(BoardPost {
            seq,
            topic: topic.to_string(),
            key: norm_key,
            author_chat_id: author_chat_id.to_string(),
            body: body.to_string(),
            metadata: final_meta,
            created_at: ms_to_utc(created_at_ms),
            updated_at: ms_to_utc(now_ms),
        })
    }

    /// Reads posts strictly after `since_seq` (exclusive), optionally filtered by
    /// `topic`, with `limit` clamped to `1..=500`.
    pub fn read(
        &self,
        root_id: &str,
        topic: Option<&str>,
        since_seq: u64,
        limit: usize,
    ) -> Result<BoardReadResult, BoardError> {
        require_non_empty(root_id, "root_id")?;
        let clamped_limit = limit.clamp(1, MAX_READ_LIMIT) as i64;
        let since_i64 = i64::try_from(since_seq).unwrap_or(i64::MAX);

        let conn = self.lock_conn();
        let latest_seq: u64 = conn
            .query_row(
                "SELECT next_seq - 1 FROM board_sequences WHERE root_id = ?1",
                params![root_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(0);

        let mut posts = Vec::new();
        match topic {
            None => {
                let mut stmt = conn.prepare(
                    "SELECT seq, topic, post_key, author_chat_id, body, metadata_json,
                            created_at_ms, updated_at_ms
                     FROM board_posts
                     WHERE root_id = ?1 AND seq > ?2
                     ORDER BY seq ASC
                     LIMIT ?3",
                )?;
                let rows = stmt.query_map(params![root_id, since_i64, clamped_limit], row_to_post)?;
                for row in rows {
                    posts.push(row??);
                }
            }
            Some(topic_filter) => {
                require_non_empty(topic_filter, "topic")?;
                let mut stmt = conn.prepare(
                    "SELECT seq, topic, post_key, author_chat_id, body, metadata_json,
                            created_at_ms, updated_at_ms
                     FROM board_posts
                     WHERE root_id = ?1 AND topic = ?2 AND seq > ?3
                     ORDER BY seq ASC
                     LIMIT ?4",
                )?;
                let rows = stmt.query_map(
                    params![root_id, topic_filter, since_i64, clamped_limit],
                    row_to_post,
                )?;
                for row in rows {
                    posts.push(row??);
                }
            }
        }

        Ok(BoardReadResult { posts, latest_seq })
    }

    /// Atomically acquires or renews a lease claim on `(req.root_id, req.key)`.
    ///
    /// Enforces acyclic `blocked_by` dependencies, unresolved blocker checks,
    /// component-boundary `write_scopes` conflict detection, CAS `expected_revision`,
    /// and TTL-based lease expiration inside a single `BEGIN IMMEDIATE` transaction.
    pub fn claim(&self, req: ClaimRequest) -> Result<ClaimOutcome, BoardError> {
        self.claim_at(req, Utc::now().timestamp_millis())
    }

    fn claim_at(&self, req: ClaimRequest, now_ms: i64) -> Result<ClaimOutcome, BoardError> {
        require_non_empty(&req.root_id, "root_id")?;
        require_non_empty(&req.key, "key")?;
        require_non_empty(&req.owner_chat_id, "owner_chat_id")?;

        let write_scopes = normalize_unique_scopes(&req.write_scopes)?;
        let blocked_by = normalize_unique_keys(&req.blocked_by)?;
        let ttl_secs = if req.ttl_secs == 0 {
            DEFAULT_CLAIM_TTL_SECS
        } else {
            req.ttl_secs.clamp(1, MAX_CLAIM_TTL_SECS)
        };

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // 1. Cycle check on blocked_by DAG (including self-dependency).
        detect_cycle(&tx, &req.root_id, &req.key, &blocked_by)?;

        let existing = load_claim(&tx, &req.root_id, &req.key)?;
        let current_rev = existing.as_ref().map_or(0, |(_, c)| c.revision);

        // 2. CAS check when requested.
        if let Some(expected) = req.expected_revision
            && expected != current_rev
        {
            return Ok(ClaimOutcome::RevisionConflict {
                expected,
                actual: current_rev,
                current: existing.map(|(_, c)| c),
            });
        }

        // 3. Ownership / completion / TTL lease check.
        if let Some((expires_at_ms, ref current)) = existing {
            if current.completed {
                return Ok(ClaimOutcome::AlreadyHeld {
                    current: current.clone(),
                });
            }
            let owned_by_caller = current.owner_chat_id == req.owner_chat_id;
            let lease_active = expires_at_ms > now_ms;
            if lease_active && !owned_by_caller {
                return Ok(ClaimOutcome::AlreadyHeld {
                    current: current.clone(),
                });
            }
        }

        // 4. Unmet dependency check (every blocked_by key must exist with completed = true).
        let mut unresolved_blockers = Vec::new();
        for dep in &blocked_by {
            let completed: Option<i64> = tx
                .query_row(
                    "SELECT completed FROM board_claims WHERE root_id = ?1 AND claim_key = ?2",
                    params![req.root_id, dep],
                    |row| row.get(0),
                )
                .optional()?;
            if completed != Some(1) {
                unresolved_blockers.push(dep.clone());
            }
        }
        if !unresolved_blockers.is_empty() {
            return Ok(ClaimOutcome::Blocked {
                unresolved_blockers,
            });
        }

        // 5. Write-scope conflict detection against active claims held by other owners.
        let scope_conflicts =
            find_scope_conflicts(&tx, &req.root_id, &req.key, &req.owner_chat_id, &write_scopes, now_ms)?;
        if req.strict_write_scopes && !scope_conflicts.is_empty() {
            return Ok(ClaimOutcome::ScopeConflict {
                conflicts: scope_conflicts,
            });
        }

        // 6. Acquire or renew claim atomically.
        let new_rev = current_rev + 1;
        let new_expires_at_ms = now_ms.saturating_add((ttl_secs as i64).saturating_mul(1000));
        let completed_flag = false;
        let scopes_json = serde_json::to_string(&write_scopes)?;
        let blockers_json = serde_json::to_string(&blocked_by)?;

        tx.execute(
            "INSERT INTO board_claims
                 (root_id, claim_key, owner_chat_id, note, write_scopes_json, blocked_by_json,
                  revision, expires_at_ms, completed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(root_id, claim_key) DO UPDATE SET
                 owner_chat_id = excluded.owner_chat_id,
                 note = excluded.note,
                 write_scopes_json = excluded.write_scopes_json,
                 blocked_by_json = excluded.blocked_by_json,
                 revision = excluded.revision,
                 expires_at_ms = excluded.expires_at_ms,
                 completed = excluded.completed",
            params![
                req.root_id,
                req.key,
                req.owner_chat_id,
                req.note,
                scopes_json,
                blockers_json,
                i64::try_from(new_rev).unwrap_or(i64::MAX),
                new_expires_at_ms,
                if completed_flag { 1i64 } else { 0i64 },
            ],
        )?;
        tx.commit()?;

        Ok(ClaimOutcome::Acquired {
            claim: BoardClaim {
                key: req.key,
                owner_chat_id: req.owner_chat_id,
                note: req.note,
                write_scopes,
                blocked_by,
                revision: new_rev,
                expires_at: ms_to_utc(new_expires_at_ms),
                completed: completed_flag,
            },
            scope_conflicts,
        })
    }

    /// Releases or completes a claim. Only the owning session may perform this action.
    ///
    /// When `mark_completed` is `true`, returns downstream claim keys whose
    /// `blocked_by` dependencies are now fully satisfied.
    pub fn release(
        &self,
        root_id: &str,
        key: &str,
        owner_chat_id: &str,
        mark_completed: bool,
    ) -> Result<ReleaseOutcome, BoardError> {
        require_non_empty(root_id, "root_id")?;
        require_non_empty(key, "key")?;
        require_non_empty(owner_chat_id, "owner_chat_id")?;

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((_, existing)) = load_claim(&tx, root_id, key)? else {
            return Ok(ReleaseOutcome::NotFound);
        };
        if existing.owner_chat_id != owner_chat_id {
            return Ok(ReleaseOutcome::NotOwner {
                owner_chat_id: existing.owner_chat_id,
            });
        }
        if existing.completed {
            return Err(BoardError::InvalidInput(format!(
                "claim '{key}' is already completed and immutable"
            )));
        }

        let unblocked_keys = if mark_completed {
            tx.execute(
                "UPDATE board_claims
                 SET completed = 1, revision = revision + 1
                 WHERE root_id = ?1 AND claim_key = ?2",
                params![root_id, key],
            )?;
            compute_newly_unblocked(&tx, root_id, key)?
        } else {
            tx.execute(
                "DELETE FROM board_claims WHERE root_id = ?1 AND claim_key = ?2",
                params![root_id, key],
            )?;
            Vec::new()
        };
        tx.commit()?;

        Ok(ReleaseOutcome::Released {
            key: key.to_string(),
            completed: mark_completed,
            unblocked_keys,
        })
    }

    /// Convenience helper marking an owned claim as completed.
    pub fn complete_claim(
        &self,
        root_id: &str,
        key: &str,
        owner_chat_id: &str,
    ) -> Result<ReleaseOutcome, BoardError> {
        self.release(root_id, key, owner_chat_id, true)
    }

    /// Lists claims for `root_id`, optionally including expired incomplete leases.
    pub fn list_claims(
        &self,
        root_id: &str,
        include_expired: bool,
    ) -> Result<Vec<BoardClaim>, BoardError> {
        self.list_claims_at(root_id, include_expired, Utc::now().timestamp_millis())
    }

    fn list_claims_at(
        &self,
        root_id: &str,
        include_expired: bool,
        now_ms: i64,
    ) -> Result<Vec<BoardClaim>, BoardError> {
        require_non_empty(root_id, "root_id")?;
        let conn = self.lock_conn();
        let mut claims = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT claim_key, owner_chat_id, note, write_scopes_json, blocked_by_json,
                    revision, expires_at_ms, completed
             FROM board_claims
             WHERE root_id = ?1
             ORDER BY claim_key ASC",
        )?;
        let rows = stmt.query_map(params![root_id], row_to_claim)?;
        for row in rows {
            let (expires_at_ms, claim) = row??;
            if include_expired || claim.completed || expires_at_ms > now_ms {
                claims.push(claim);
            }
        }
        Ok(claims)
    }

    /// Records or updates a voter's ballot on `(root_id, proposal_id)`.
    ///
    /// One vote is kept per voter per proposal (re-voting updates in place).
    /// Enforces [`MAX_VOTERS_PER_PROPOSAL`] and prunes oldest proposals beyond
    /// [`MAX_PROPOSALS_PER_TREE`].
    pub fn vote(
        &self,
        root_id: &str,
        proposal_id: &str,
        voter_chat_id: &str,
        choice: &str,
        rationale: &str,
    ) -> Result<BoardVoteTally, BoardError> {
        require_non_empty(root_id, "root_id")?;
        require_non_empty(proposal_id, "proposal_id")?;
        require_non_empty(voter_chat_id, "voter_chat_id")?;
        let norm_choice = choice.trim().to_ascii_lowercase();
        if norm_choice.is_empty() {
            return Err(BoardError::InvalidInput(
                "choice must not be empty".to_string(),
            ));
        }
        if norm_choice.len() > MAX_VOTE_CHOICE_BYTES {
            return Err(BoardError::InvalidInput(format!(
                "choice exceeds maximum length of {MAX_VOTE_CHOICE_BYTES} bytes"
            )));
        }
        let now_ms = Utc::now().timestamp_millis();

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let already_voted: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM board_votes
                 WHERE root_id = ?1 AND proposal_id = ?2 AND voter_chat_id = ?3",
                params![root_id, proposal_id, voter_chat_id],
                |row| row.get(0),
            )
            .optional()?;

        if already_voted.is_none() {
            let voter_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM board_votes WHERE root_id = ?1 AND proposal_id = ?2",
                params![root_id, proposal_id],
                |row| row.get(0),
            )?;
            if voter_count as usize >= MAX_VOTERS_PER_PROPOSAL {
                return Err(BoardError::VoterLimitReached {
                    proposal_id: proposal_id.to_string(),
                    max: MAX_VOTERS_PER_PROPOSAL,
                });
            }
        }

        let proposal_exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM board_proposals WHERE root_id = ?1 AND proposal_id = ?2",
                params![root_id, proposal_id],
                |row| row.get(0),
            )
            .optional()?;

        if proposal_exists.is_some() {
            tx.execute(
                "UPDATE board_proposals
                 SET last_vote_at_ms = ?1
                 WHERE root_id = ?2 AND proposal_id = ?3",
                params![now_ms, root_id, proposal_id],
            )?;
        } else {
            let next_created_seq: i64 = tx.query_row(
                "SELECT COALESCE(MAX(created_seq), 0) + 1 FROM board_proposals WHERE root_id = ?1",
                params![root_id],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT INTO board_proposals (root_id, proposal_id, last_vote_at_ms, created_seq)
                 VALUES (?1, ?2, ?3, ?4)",
                params![root_id, proposal_id, now_ms, next_created_seq],
            )?;
            prune_old_proposals(&tx, root_id)?;
        }

        tx.execute(
            "INSERT INTO board_votes
                 (root_id, proposal_id, voter_chat_id, choice, rationale, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(root_id, proposal_id, voter_chat_id) DO UPDATE SET
                 choice = excluded.choice,
                 rationale = excluded.rationale,
                 updated_at_ms = excluded.updated_at_ms",
            params![root_id, proposal_id, voter_chat_id, norm_choice, rationale, now_ms],
        )?;

        let tally = compute_tally(&tx, root_id, proposal_id, None)?;
        tx.commit()?;
        Ok(tally)
    }

    /// Computes the current vote tally for `(root_id, proposal_id)`.
    pub fn tally(
        &self,
        root_id: &str,
        proposal_id: &str,
        quorum: Option<usize>,
    ) -> Result<BoardVoteTally, BoardError> {
        require_non_empty(root_id, "root_id")?;
        require_non_empty(proposal_id, "proposal_id")?;
        let conn = self.lock_conn();
        compute_tally(&conn, root_id, proposal_id, quorum)
    }

    fn lock_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Normalizes a write-scope path prefix for path-component-boundary overlap checks.
///
/// Root references (`"/"`, `"."`, `"./"`) normalize to `""` and overlap with all paths.
pub fn normalize_write_scope(raw: &str) -> Result<String, BoardError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BoardError::InvalidInput(
            "write scope must not be empty".to_string(),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(BoardError::InvalidInput(
            "write scope must not contain control characters".to_string(),
        ));
    }
    let slash_norm = trimmed.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in slash_norm.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                return Err(BoardError::InvalidInput(format!(
                    "write scope '{raw}' must not contain '..'"
                )));
            }
            other => parts.push(other),
        }
    }
    Ok(parts.join("/"))
}

/// Returns `true` if two normalized write scopes overlap on a path-component boundary.
///
/// For example, `"src/auth"` overlaps `"src/auth/jwt.rs"`, while `"src/auth"`
/// and `"src/auth2"` do **not** overlap.
pub fn write_scopes_overlap(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() || a == b {
        return true;
    }
    (a.starts_with(b) && a.as_bytes().get(b.len()) == Some(&b'/'))
        || (b.starts_with(a) && b.as_bytes().get(a.len()) == Some(&b'/'))
}

fn normalize_unique_scopes(scopes: &[String]) -> Result<Vec<String>, BoardError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for s in scopes {
        let norm = normalize_write_scope(s)?;
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    Ok(out)
}

fn normalize_unique_keys(keys: &[String]) -> Result<Vec<String>, BoardError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for k in keys {
        let trimmed = k.trim();
        if trimmed.is_empty() {
            return Err(BoardError::InvalidInput(
                "blocked_by key must not be empty".to_string(),
            ));
        }
        if seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

fn detect_cycle(
    conn: &Connection,
    root_id: &str,
    target_key: &str,
    proposed_deps: &[String],
) -> Result<(), BoardError> {
    if proposed_deps.is_empty() {
        return Ok(());
    }
    if proposed_deps.iter().any(|d| d == target_key) {
        return Err(BoardError::DependencyCycle {
            key: target_key.to_string(),
            cycle: vec![target_key.to_string(), target_key.to_string()],
        });
    }

    let mut graph: HashMap<String, Vec<String>> = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT claim_key, blocked_by_json FROM board_claims WHERE root_id = ?1",
    )?;
    let rows = stmt.query_map(params![root_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (k, deps_json) = row?;
        let deps: Vec<String> = serde_json::from_str(&deps_json)?;
        graph.insert(k, deps);
    }
    graph.insert(target_key.to_string(), proposed_deps.to_vec());

    // BFS/DFS from proposed_deps checking if we can reach target_key.
    let mut parent: HashMap<String, String> = HashMap::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for dep in proposed_deps {
        if visited.insert(dep.clone()) {
            parent.insert(dep.clone(), target_key.to_string());
            queue.push_back(dep.clone());
        }
    }
    while let Some(node) = queue.pop_front() {
        if let Some(deps) = graph.get(&node) {
            for next in deps {
                if next == target_key {
                    let mut cycle = vec![target_key.to_string()];
                    let mut cur = node.clone();
                    cycle.push(cur.clone());
                    while let Some(prev) = parent.get(&cur) {
                        cycle.push(prev.clone());
                        if prev == target_key {
                            break;
                        }
                        cur = prev.clone();
                    }
                    cycle.reverse();
                    return Err(BoardError::DependencyCycle {
                        key: target_key.to_string(),
                        cycle,
                    });
                }
                if visited.insert(next.clone()) {
                    parent.insert(next.clone(), node.clone());
                    queue.push_back(next.clone());
                }
            }
        }
    }
    Ok(())
}

fn find_scope_conflicts(
    conn: &Connection,
    root_id: &str,
    claim_key: &str,
    owner_chat_id: &str,
    requested_scopes: &[String],
    now_ms: i64,
) -> Result<Vec<WriteScopeConflict>, BoardError> {
    if requested_scopes.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT claim_key, owner_chat_id, write_scopes_json
         FROM board_claims
         WHERE root_id = ?1
           AND claim_key != ?2
           AND owner_chat_id != ?3
           AND completed = 0
           AND expires_at_ms > ?4",
    )?;
    let rows = stmt.query_map(params![root_id, claim_key, owner_chat_id, now_ms], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;

    let mut conflicts = Vec::new();
    for row in rows {
        let (other_key, other_owner, scopes_json) = row?;
        let other_scopes: Vec<String> = serde_json::from_str(&scopes_json)?;
        for req_scope in requested_scopes {
            for other_scope in &other_scopes {
                if write_scopes_overlap(req_scope, other_scope) {
                    conflicts.push(WriteScopeConflict {
                        requested_scope: req_scope.clone(),
                        conflicting_scope: other_scope.clone(),
                        held_by_key: other_key.clone(),
                        held_by_owner: other_owner.clone(),
                    });
                }
            }
        }
    }
    Ok(conflicts)
}

fn compute_newly_unblocked(
    conn: &Connection,
    root_id: &str,
    completed_key: &str,
) -> Result<Vec<String>, BoardError> {
    let mut completed_keys = BTreeSet::new();
    let mut incomplete: Vec<(String, Vec<String>)> = Vec::new();

    let mut stmt = conn.prepare(
        "SELECT claim_key, blocked_by_json, completed FROM board_claims WHERE root_id = ?1",
    )?;
    let rows = stmt.query_map(params![root_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        let (key, blockers_json, completed) = row?;
        if completed == 1 {
            completed_keys.insert(key);
        } else {
            let blockers: Vec<String> = serde_json::from_str(&blockers_json)?;
            incomplete.push((key, blockers));
        }
    }

    let mut unblocked = Vec::new();
    for (key, blockers) in incomplete {
        if blockers.iter().any(|b| b == completed_key)
            && blockers.iter().all(|b| completed_keys.contains(b))
        {
            unblocked.push(key);
        }
    }
    unblocked.sort();
    Ok(unblocked)
}

fn prune_old_posts(conn: &Connection, root_id: &str, new_seq: u64) -> Result<(), BoardError> {
    let new_seq_i64 = i64::try_from(new_seq).unwrap_or(i64::MAX);

    let unkeyed_total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM board_posts WHERE root_id = ?1 AND post_key IS NULL",
        params![root_id],
        |row| row.get(0),
    )?;
    let unkeyed_excess = unkeyed_total - MAX_POSTS_PER_TREE as i64;
    if unkeyed_excess > 0 {
        conn.execute(
            "DELETE FROM board_posts
             WHERE root_id = ?1 AND seq IN (
                 SELECT seq FROM board_posts
                 WHERE root_id = ?1 AND post_key IS NULL AND seq != ?2
                 ORDER BY seq ASC
                 LIMIT ?3
             )",
            params![root_id, new_seq_i64, unkeyed_excess],
        )?;
    }

    let keyed_total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM board_posts WHERE root_id = ?1 AND post_key IS NOT NULL",
        params![root_id],
        |row| row.get(0),
    )?;
    let keyed_excess = keyed_total - MAX_KEYED_POSTS_PER_TREE as i64;
    if keyed_excess > 0 {
        conn.execute(
            "DELETE FROM board_posts
             WHERE root_id = ?1 AND seq IN (
                 SELECT seq FROM board_posts
                 WHERE root_id = ?1 AND post_key IS NOT NULL AND seq != ?2
                 ORDER BY seq ASC
                 LIMIT ?3
             )",
            params![root_id, new_seq_i64, keyed_excess],
        )?;
    }
    Ok(())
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
                tighten_file_mode_0600(sidecar_path, "tree board sidecar");
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
}

fn prune_old_proposals(conn: &Connection, root_id: &str) -> Result<(), BoardError> {
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM board_proposals WHERE root_id = ?1",
        params![root_id],
        |row| row.get(0),
    )?;
    let excess = total - MAX_PROPOSALS_PER_TREE as i64;
    if excess <= 0 {
        return Ok(());
    }
    let mut stmt = conn.prepare(
        "SELECT proposal_id FROM board_proposals
         WHERE root_id = ?1
         ORDER BY last_vote_at_ms ASC, created_seq ASC
         LIMIT ?2",
    )?;
    let old_ids: Vec<String> = stmt
        .query_map(params![root_id, excess], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in old_ids {
        conn.execute(
            "DELETE FROM board_votes WHERE root_id = ?1 AND proposal_id = ?2",
            params![root_id, id],
        )?;
        conn.execute(
            "DELETE FROM board_proposals WHERE root_id = ?1 AND proposal_id = ?2",
            params![root_id, id],
        )?;
    }
    Ok(())
}

fn compute_tally(
    conn: &Connection,
    root_id: &str,
    proposal_id: &str,
    quorum: Option<usize>,
) -> Result<BoardVoteTally, BoardError> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut stmt = conn.prepare(
        "SELECT choice FROM board_votes WHERE root_id = ?1 AND proposal_id = ?2",
    )?;
    let rows = stmt.query_map(params![root_id, proposal_id], |row| row.get::<_, String>(0))?;
    let mut total_votes = 0usize;
    for row in rows {
        let choice = row?;
        *counts.entry(choice).or_insert(0) += 1;
        total_votes += 1;
    }

    let quorum_met = match quorum {
        Some(q) => total_votes >= q,
        None => total_votes > 0,
    };

    let (leader, tied) = if let Some(max_votes) = counts.values().copied().max() {
        let leaders: Vec<&String> = counts
            .iter()
            .filter_map(|(k, v)| (*v == max_votes).then_some(k))
            .collect();
        if leaders.len() == 1 {
            (Some(leaders[0].clone()), false)
        } else {
            (None, true)
        }
    } else {
        (None, false)
    };

    Ok(BoardVoteTally {
        proposal_id: proposal_id.to_string(),
        counts,
        total_votes,
        quorum,
        quorum_met,
        leader,
        tied,
    })
}

fn allocate_next_seq(conn: &Connection, root_id: &str) -> rusqlite::Result<u64> {
    let current: Option<i64> = conn
        .query_row(
            "SELECT next_seq FROM board_sequences WHERE root_id = ?1",
            params![root_id],
            |row| row.get(0),
        )
        .optional()?;
    let seq = current.unwrap_or(1);
    conn.execute(
        "INSERT INTO board_sequences (root_id, next_seq)
         VALUES (?1, ?2)
         ON CONFLICT(root_id) DO UPDATE SET next_seq = excluded.next_seq",
        params![root_id, seq + 1],
    )?;
    Ok(u64::try_from(seq).unwrap_or(1))
}

fn load_claim(
    conn: &Connection,
    root_id: &str,
    key: &str,
) -> Result<Option<(i64, BoardClaim)>, BoardError> {
    let row = conn
        .query_row(
            "SELECT claim_key, owner_chat_id, note, write_scopes_json, blocked_by_json,
                    revision, expires_at_ms, completed
             FROM board_claims
             WHERE root_id = ?1 AND claim_key = ?2",
            params![root_id, key],
            row_to_claim,
        )
        .optional()?;
    match row {
        Some(res) => Ok(Some(res?)),
        None => Ok(None),
    }
}

fn row_to_post(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<BoardPost, BoardError>> {
    let seq: i64 = row.get(0)?;
    let topic: String = row.get(1)?;
    let key: Option<String> = row.get(2)?;
    let author_chat_id: String = row.get(3)?;
    let body: String = row.get(4)?;
    let metadata_json: String = row.get(5)?;
    let created_at_ms: i64 = row.get(6)?;
    let updated_at_ms: i64 = row.get(7)?;
    Ok(serde_json::from_str::<Value>(&metadata_json)
        .map(|metadata| BoardPost {
            seq: u64::try_from(seq).unwrap_or(0),
            topic,
            key,
            author_chat_id,
            body,
            metadata,
            created_at: ms_to_utc(created_at_ms),
            updated_at: ms_to_utc(updated_at_ms),
        })
        .map_err(BoardError::from))
}

fn row_to_claim(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<(i64, BoardClaim), BoardError>> {
    let key: String = row.get(0)?;
    let owner_chat_id: String = row.get(1)?;
    let note: String = row.get(2)?;
    let write_scopes_json: String = row.get(3)?;
    let blocked_by_json: String = row.get(4)?;
    let revision: i64 = row.get(5)?;
    let expires_at_ms: i64 = row.get(6)?;
    let completed: i64 = row.get(7)?;
    let parsed = (|| -> Result<(i64, BoardClaim), BoardError> {
        let write_scopes: Vec<String> = serde_json::from_str(&write_scopes_json)?;
        let blocked_by: Vec<String> = serde_json::from_str(&blocked_by_json)?;
        Ok((
            expires_at_ms,
            BoardClaim {
                key,
                owner_chat_id,
                note,
                write_scopes,
                blocked_by,
                revision: u64::try_from(revision).unwrap_or(0),
                expires_at: ms_to_utc(expires_at_ms),
                completed: completed != 0,
            },
        ))
    })();
    Ok(parsed)
}

fn configure_connection(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(())
}

fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS board_sequences (
             root_id TEXT PRIMARY KEY,
             next_seq INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS board_posts (
             root_id TEXT NOT NULL,
             seq INTEGER NOT NULL,
             topic TEXT NOT NULL,
             post_key TEXT,
             author_chat_id TEXT NOT NULL,
             body TEXT NOT NULL,
             metadata_json TEXT NOT NULL,
             created_at_ms INTEGER NOT NULL,
             updated_at_ms INTEGER NOT NULL,
             PRIMARY KEY (root_id, seq)
         );
         CREATE UNIQUE INDEX IF NOT EXISTS idx_board_posts_upsert
             ON board_posts (root_id, topic, post_key)
             WHERE post_key IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_board_posts_topic_seq
             ON board_posts (root_id, topic, seq);
         CREATE TABLE IF NOT EXISTS board_claims (
             root_id TEXT NOT NULL,
             claim_key TEXT NOT NULL,
             owner_chat_id TEXT NOT NULL,
             note TEXT NOT NULL,
             write_scopes_json TEXT NOT NULL,
             blocked_by_json TEXT NOT NULL,
             revision INTEGER NOT NULL,
             expires_at_ms INTEGER NOT NULL,
             completed INTEGER NOT NULL DEFAULT 0,
             PRIMARY KEY (root_id, claim_key)
         );
         CREATE TABLE IF NOT EXISTS board_proposals (
             root_id TEXT NOT NULL,
             proposal_id TEXT NOT NULL,
             last_vote_at_ms INTEGER NOT NULL,
             created_seq INTEGER NOT NULL,
             PRIMARY KEY (root_id, proposal_id)
         );
         CREATE TABLE IF NOT EXISTS board_votes (
             root_id TEXT NOT NULL,
             proposal_id TEXT NOT NULL,
             voter_chat_id TEXT NOT NULL,
             choice TEXT NOT NULL,
             rationale TEXT NOT NULL,
             updated_at_ms INTEGER NOT NULL,
             PRIMARY KEY (root_id, proposal_id, voter_chat_id)
         );",
    )
}

fn require_non_empty(value: &str, name: &str) -> Result<(), BoardError> {
    if value.trim().is_empty() {
        return Err(BoardError::InvalidInput(format!("{name} must not be empty")));
    }
    Ok(())
}

fn ms_to_utc(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_else(Utc::now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use tempfile::TempDir;

    fn base_claim(root_id: &str, key: &str, owner: &str) -> ClaimRequest {
        ClaimRequest {
            root_id: root_id.to_string(),
            key: key.to_string(),
            owner_chat_id: owner.to_string(),
            ttl_secs: 60,
            write_scopes: Vec::new(),
            blocked_by: Vec::new(),
            note: String::new(),
            expected_revision: None,
            strict_write_scopes: false,
        }
    }

    #[test]
    fn post_upsert_assigns_fresh_seq_preserves_metadata_and_paginates() {
        let board = TreeBoard::in_memory().unwrap();
        let p1 = board
            .post(
                "root-a",
                "status",
                "c1",
                "starting",
                Some("worker-1"),
                Some(serde_json::json!({ "phase": 1 })),
            )
            .unwrap();
        let p2 = board
            .post("root-a", "notes", "c2", "unrelated", None, None)
            .unwrap();
        // Upsert with metadata = None preserves existing metadata and issues fresh seq!
        let p3 = board
            .post("root-a", "status", "c1", "finished", Some("worker-1"), None)
            .unwrap();
        // Scoped to another root_id -> independent seq starting at 1.
        let other = board
            .post("root-b", "status", "cx", "isolated", None, None)
            .unwrap();

        assert_eq!(p1.seq, 1);
        assert_eq!(p2.seq, 2);
        assert_eq!(p3.seq, 3);
        assert_eq!(p3.body, "finished");
        assert_eq!(p3.metadata, serde_json::json!({ "phase": 1 }));
        assert_eq!(other.seq, 1);

        // Poller after seq 1 sees p2 and updated p3 (since_seq exclusive).
        let read = board.read("root-a", None, 1, 10).unwrap();
        assert_eq!(read.latest_seq, 3);
        assert_eq!(read.posts.len(), 2);
        assert_eq!(read.posts[0].seq, 2);
        assert_eq!(read.posts[1].seq, 3);
        assert_eq!(read.posts[1].body, "finished");

        // Topic filter + limit clamping.
        let status_only = board.read("root-a", Some("status"), 0, 1).unwrap();
        assert_eq!(status_only.posts.len(), 1);
        assert_eq!(status_only.posts[0].key.as_deref(), Some("worker-1"));
        assert_eq!(status_only.latest_seq, 3);
    }

    #[test]
    fn open_persists_board_state_on_disk() {
        let dir = TempDir::new().unwrap();
        let board = TreeBoard::open(dir.path()).unwrap();
        board
            .post("r1", "status", "c1", "hello", Some("k1"), None)
            .unwrap();
        drop(board);

        let reopened = TreeBoard::open(dir.path()).unwrap();
        let res = reopened.read("r1", None, 0, 10).unwrap();
        assert_eq!(res.posts.len(), 1);
        assert_eq!(res.posts[0].body, "hello");
    }

    #[test]
    fn atomic_claim_contention_allows_exactly_one_winner() {
        let board = TreeBoard::in_memory().unwrap();
        let mut handles = Vec::new();
        for i in 0..16 {
            let board = board.clone();
            handles.push(thread::spawn(move || {
                board
                    .claim(base_claim("root", "hot-task", &format!("worker-{i}")))
                    .unwrap()
            }));
        }
        let outcomes: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let winners = outcomes
            .iter()
            .filter(|o| matches!(o, ClaimOutcome::Acquired { .. }))
            .count();
        let losers = outcomes
            .iter()
            .filter(|o| matches!(o, ClaimOutcome::AlreadyHeld { .. }))
            .count();
        assert_eq!(winners, 1);
        assert_eq!(losers, 15);
    }

    #[test]
    fn claim_ttl_expiry_renewal_cas_and_owner_only_release() {
        let board = TreeBoard::in_memory().unwrap();
        let t0 = 1_766_600_000_000i64;

        let ClaimOutcome::Acquired { claim, .. } = board
            .claim_at(
                ClaimRequest {
                    ttl_secs: 10,
                    ..base_claim("root", "task-1", "owner-a")
                },
                t0,
            )
            .unwrap()
        else {
            panic!("expected initial acquire");
        };
        assert_eq!(claim.revision, 1);

        // Non-owner cannot claim before expiry.
        assert!(matches!(
            board
                .claim_at(base_claim("root", "task-1", "owner-b"), t0 + 5_000)
                .unwrap(),
            ClaimOutcome::AlreadyHeld { .. }
        ));

        // Non-owner cannot release.
        assert!(matches!(
            board.release("root", "task-1", "owner-b", false).unwrap(),
            ReleaseOutcome::NotOwner { ref owner_chat_id } if owner_chat_id == "owner-a"
        ));

        // Owner renewal bumps revision.
        let ClaimOutcome::Acquired { claim: renewed, .. } = board
            .claim_at(
                ClaimRequest {
                    expected_revision: Some(1),
                    ttl_secs: 10,
                    ..base_claim("root", "task-1", "owner-a")
                },
                t0 + 5_000,
            )
            .unwrap()
        else {
            panic!("expected owner renewal");
        };
        assert_eq!(renewed.revision, 2);

        // Stale CAS fails.
        assert!(matches!(
            board
                .claim_at(
                    ClaimRequest {
                        expected_revision: Some(1),
                        ..base_claim("root", "task-1", "owner-a")
                    },
                    t0 + 6_000,
                )
                .unwrap(),
            ClaimOutcome::RevisionConflict {
                expected: 1,
                actual: 2,
                ..
            }
        ));

        // Hidden from list_claims(include_expired = false) after expiry.
        assert!(board.list_claims_at("root", false, t0 + 16_000).unwrap().is_empty());
        assert_eq!(board.list_claims_at("root", true, t0 + 16_000).unwrap().len(), 1);

        // Another owner takes over after TTL expires.
        let ClaimOutcome::Acquired { claim: taken, .. } = board
            .claim_at(base_claim("root", "task-1", "owner-b"), t0 + 16_000)
            .unwrap()
        else {
            panic!("expected TTL takeover");
        };
        assert_eq!(taken.owner_chat_id, "owner-b");
        assert_eq!(taken.revision, 3);

        // Owner releases cleanly.
        assert!(matches!(
            board.release("root", "task-1", "owner-b", false).unwrap(),
            ReleaseOutcome::Released { completed: false, .. }
        ));
        assert!(matches!(
            board.release("root", "task-1", "owner-b", false).unwrap(),
            ReleaseOutcome::NotFound
        ));
    }

    #[test]
    fn blocked_by_dag_enforces_order_and_rejects_cycles() {
        let board = TreeBoard::in_memory().unwrap();

        // Self-dependency rejected.
        let err = board
            .claim(ClaimRequest {
                blocked_by: vec!["a".into()],
                ..base_claim("root", "a", "w1")
            })
            .unwrap_err();
        assert!(matches!(err, BoardError::DependencyCycle { .. }));

        // Acquire upstream task A.
        assert!(matches!(
            board.claim(base_claim("root", "a", "w1")).unwrap(),
            ClaimOutcome::Acquired { .. }
        ));

        // Task B blocked by A cannot be acquired until A is completed.
        let blocked = board
            .claim(ClaimRequest {
                blocked_by: vec!["a".into()],
                ..base_claim("root", "b", "w2")
            })
            .unwrap();
        assert_eq!(
            blocked,
            ClaimOutcome::Blocked {
                unresolved_blockers: vec!["a".into()]
            }
        );

        // Completing A unblocks B.
        assert!(matches!(
            board.complete_claim("root", "a", "w1").unwrap(),
            ReleaseOutcome::Released {
                completed: true,
                ..
            }
        ));
        assert!(matches!(
            board
                .claim(ClaimRequest {
                    blocked_by: vec!["a".into()],
                    ..base_claim("root", "b", "w2")
                })
                .unwrap(),
            ClaimOutcome::Acquired { .. }
        ));

        // Task C depends on B; trying to make A depend on C forms cycle A -> C -> B -> A.
        board.complete_claim("root", "b", "w2").unwrap();
        assert!(matches!(
            board
                .claim(ClaimRequest {
                    blocked_by: vec!["b".into()],
                    ..base_claim("root", "c", "w3")
                })
                .unwrap(),
            ClaimOutcome::Acquired { .. }
        ));
        let err = board
            .claim(ClaimRequest {
                blocked_by: vec!["c".into()],
                ..base_claim("root", "a", "w1")
            })
            .unwrap_err();
        assert!(matches!(err, BoardError::DependencyCycle { .. }));
    }

    #[test]
    fn write_scopes_detect_component_overlap_without_false_prefix_collision() {
        assert!(write_scopes_overlap("src/auth", "src/auth/jwt.rs"));
        assert!(write_scopes_overlap("src/auth/jwt.rs", "src/auth"));
        assert!(!write_scopes_overlap("src/auth", "src/auth2"));
        assert!(!write_scopes_overlap("src/auth", "src/auth_v2/mod.rs"));
        assert_eq!(normalize_write_scope("/src/auth/").unwrap(), "src/auth");
        assert_eq!(normalize_write_scope("./crates\\proto/").unwrap(), "crates/proto");
        assert!(normalize_write_scope("../escape").is_err());

        let board = TreeBoard::in_memory().unwrap();
        assert!(matches!(
            board
                .claim(ClaimRequest {
                    write_scopes: vec!["/src/auth".into()],
                    ..base_claim("root", "t1", "w1")
                })
                .unwrap(),
            ClaimOutcome::Acquired { .. }
        ));

        // /src/auth2 MUST NOT collide with /src/auth!
        let ClaimOutcome::Acquired {
            scope_conflicts, ..
        } = board
            .claim(ClaimRequest {
                write_scopes: vec!["/src/auth2".into()],
                strict_write_scopes: true,
                ..base_claim("root", "t2", "w2")
            })
            .unwrap()
        else {
            panic!("expected /src/auth2 not to collide with /src/auth");
        };
        assert!(scope_conflicts.is_empty());

        // Advisory mode returns conflicts but acquires.
        let ClaimOutcome::Acquired {
            scope_conflicts, ..
        } = board
            .claim(ClaimRequest {
                write_scopes: vec!["src/auth/login.rs".into()],
                strict_write_scopes: false,
                ..base_claim("root", "t3", "w3")
            })
            .unwrap()
        else {
            panic!("expected advisory acquire");
        };
        assert_eq!(scope_conflicts.len(), 1);
        assert_eq!(scope_conflicts[0].held_by_owner, "w1");

        // Strict mode refuses overlapping claim.
        assert!(matches!(
            board
                .claim(ClaimRequest {
                    write_scopes: vec!["src/auth/jwt.rs".into()],
                    strict_write_scopes: true,
                    ..base_claim("root", "t4", "w4")
                })
                .unwrap(),
            ClaimOutcome::ScopeConflict { .. }
        ));
    }

    #[test]
    fn voting_handles_revote_quorum_ties_and_bounds() {
        let board = TreeBoard::in_memory().unwrap();

        board.vote("r", "p1", "c1", "yes", "looks solid").unwrap();
        board.vote("r", "p1", "c2", "no", "needs tests").unwrap();
        let tied = board.tally("r", "p1", Some(3)).unwrap();
        assert_eq!(tied.total_votes, 2);
        assert!(!tied.quorum_met);
        assert!(tied.tied);
        assert_eq!(tied.leader, None);

        // c2 re-votes to "yes" -> updates in place (still 2 total votes!).
        board.vote("r", "p1", "c2", "yes", "tests added").unwrap();
        let updated = board.tally("r", "p1", Some(2)).unwrap();
        assert_eq!(updated.total_votes, 2);
        assert!(updated.quorum_met);
        assert!(!updated.tied);
        assert_eq!(updated.leader.as_deref(), Some("yes"));
        assert_eq!(updated.counts.get("yes"), Some(&2));
        assert_eq!(updated.counts.get("no"), None);

        // Max voter cap enforced.
        for i in 0..MAX_VOTERS_PER_PROPOSAL {
            board
                .vote("r", "cap", &format!("v-{i}"), "approve", "")
                .unwrap();
        }
        assert!(matches!(
            board.vote("r", "cap", "overflow", "approve", ""),
            Err(BoardError::VoterLimitReached { .. })
        ));

        // Max retained proposals pruning drops oldest proposals.
        for i in 0..(MAX_PROPOSALS_PER_TREE + 5) {
            board
                .vote("prune", &format!("prop-{i:03}"), "v1", "ok", "")
                .unwrap();
        }
        assert_eq!(board.tally("prune", "prop-000", None).unwrap().total_votes, 0);
        assert_eq!(board.tally("prune", "prop-004", None).unwrap().total_votes, 0);
        assert_eq!(board.tally("prune", "prop-005", None).unwrap().total_votes, 1);
    }

    #[test]
    fn bounds_completed_claim_immutability_and_vote_normalization() {
        let board = TreeBoard::in_memory().unwrap();

        // Post body and metadata caps.
        let huge_body = "x".repeat(MAX_POST_BODY_BYTES + 1);
        assert!(board.post("r", "t", "c1", &huge_body, None, None).is_err());
        let huge_meta = serde_json::json!({ "blob": "y".repeat(MAX_POST_METADATA_BYTES) });
        assert!(board.post("r", "t", "c1", "ok", None, Some(huge_meta)).is_err());

        // Per-tree post cap prunes oldest unkeyed posts while preserving keyed posts.
        board
            .post("cap-posts", "t", "c1", "keyed", Some("keep-me"), None)
            .unwrap();
        for i in 0..(MAX_POSTS_PER_TREE + 5) {
            board
                .post("cap-posts", "t", "c1", &format!("p-{i}"), None, None)
                .unwrap();
        }
        let mut unkeyed_count = 0usize;
        let mut keyed_count = 0usize;
        let mut cursor = 0u64;
        let mut kept = false;
        loop {
            let page = board.read("cap-posts", None, cursor, MAX_READ_LIMIT).unwrap();
            if page.posts.is_empty() {
                break;
            }
            for p in &page.posts {
                if p.key.is_some() {
                    keyed_count += 1;
                } else {
                    unkeyed_count += 1;
                }
                if p.key.as_deref() == Some("keep-me") {
                    kept = true;
                }
                cursor = p.seq;
            }
        }
        assert!(kept);
        assert_eq!(keyed_count, 1);
        assert!(unkeyed_count <= MAX_POSTS_PER_TREE);

        // u64::MAX ttl_secs is clamped cleanly without overflow.
        let ClaimOutcome::Acquired { claim, .. } = board
            .claim_at(
                ClaimRequest {
                    ttl_secs: u64::MAX,
                    ..base_claim("r", "clamp-key", "w1")
                },
                1_766_600_000_000,
            )
            .unwrap()
        else {
            panic!("expected acquire");
        };
        assert_eq!(
            claim.expires_at.timestamp_millis(),
            1_766_600_000_000 + (MAX_CLAIM_TTL_SECS as i64) * 1000
        );

        // Completed claims cannot be re-claimed or released even by their owner.
        board.complete_claim("r", "clamp-key", "w1").unwrap();
        assert!(matches!(
            board.claim(base_claim("r", "clamp-key", "w1")).unwrap(),
            ClaimOutcome::AlreadyHeld { ref current } if current.completed
        ));
        assert!(board.release("r", "clamp-key", "w1", false).is_err());

        // Vote choice normalization + length cap.
        let t1 = board.vote("r", "norm", "v1", "  YeS ", "").unwrap();
        let t2 = board.vote("r", "norm", "v2", "yes", "").unwrap();
        assert_eq!(t1.counts.get("yes"), Some(&1));
        assert_eq!(t2.counts.get("yes"), Some(&2));
        assert!(board.vote("r", "norm", "v3", "   ", "").is_err());
        let too_long_choice = "a".repeat(MAX_VOTE_CHOICE_BYTES + 1);
        assert!(board.vote("r", "norm", "v3", &too_long_choice, "").is_err());
    }

    #[test]
    fn unkeyed_posts_survive_when_many_keyed_posts_exist_and_keyed_cap_applies() {
        let board = TreeBoard::in_memory().unwrap();
        for i in 0..(MAX_KEYED_POSTS_PER_TREE + 5) {
            board
                .post("mixed", "status", "c1", &format!("k-{i}"), Some(&format!("key-{i}")), None)
                .unwrap();
        }
        let unkeyed = board
            .post("mixed", "notes", "c2", "survive-me", None, None)
            .unwrap();

        let mut cursor = 0u64;
        let mut keyed_keys = Vec::new();
        let mut unkeyed_seqs = Vec::new();
        loop {
            let page = board.read("mixed", None, cursor, MAX_READ_LIMIT).unwrap();
            if page.posts.is_empty() {
                break;
            }
            for p in &page.posts {
                if let Some(k) = &p.key {
                    keyed_keys.push(k.clone());
                } else {
                    unkeyed_seqs.push(p.seq);
                }
                cursor = p.seq;
            }
        }
        assert_eq!(unkeyed_seqs, vec![unkeyed.seq]);
        assert_eq!(keyed_keys.len(), MAX_KEYED_POSTS_PER_TREE);
        assert!(!keyed_keys.iter().any(|k| k == "key-0"));
        assert!(!keyed_keys.iter().any(|k| k == "key-4"));
        assert!(keyed_keys.iter().any(|k| k == "key-5"));
    }

    #[cfg(unix)]
    #[test]
    fn open_sets_private_dir_db_and_sidecar_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let store_dir = tmp.path().join("private-board");
        std::fs::create_dir_all(&store_dir).unwrap();
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _board = TreeBoard::open(&store_dir).unwrap();
        assert_eq!(
            std::fs::metadata(&store_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let db_path = store_dir.join(DB_FILENAME);
        assert_eq!(
            std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        for suffix in ["-wal", "-shm"] {
            let sidecar = store_dir.join(format!("{DB_FILENAME}{suffix}"));
            if sidecar.exists() {
                assert_eq!(
                    std::fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
    }
}
