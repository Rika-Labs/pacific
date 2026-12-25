//! Per-path versioned Tree Artifacts / Drive with content-addressed SHA-256
//! blobs, CAS optimistic concurrency, Amp-style unique-match optimistic patch
//! merging, and symlink-contained cross-workspace file exchange.

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use pacific_proto::{TreeArtifact, TreeArtifactMeta};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};
use thiserror::Error;

/// Default per-artifact maximum size (2 MiB, matching Amp's artifact cap).
pub const DEFAULT_MAX_ARTIFACT_BYTES: usize = 2 * 1024 * 1024;

const DB_FILENAME: &str = "artifacts.sqlite3";
const MAX_HISTORY_LIMIT: usize = 500;

/// Errors returned by [`ArtifactStore`] operations.
#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error("invalid artifact scope")]
    InvalidScope,
    #[error("invalid artifact path '{path}': {reason}")]
    InvalidPath { path: String, reason: String },
    #[error("invalid workspace path '{path}': {reason}")]
    InvalidWorkspacePath { path: String, reason: String },
    #[error("artifact '{scope_id}:{path}' not found")]
    NotFound { scope_id: String, path: String },
    #[error("artifact revision '{scope_id}:{path}@{revision}' not found")]
    RevisionNotFound {
        scope_id: String,
        path: String,
        revision: u64,
    },
    #[error("artifact exceeds maximum size ({size} bytes > {max} bytes)")]
    TooLarge { size: usize, max: usize },
    #[error("revision conflict on '{path}': expected {expected}, actual {actual}")]
    RevisionConflict {
        path: String,
        expected: u64,
        actual: u64,
        current_meta: Option<TreeArtifactMeta>,
    },
    #[error("patch conflict at revision {current_revision}: {reason}")]
    PatchConflict {
        current_revision: u64,
        reason: String,
    },
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("artifact content is not valid UTF-8: {0}")]
    Utf8(#[from] std::string::FromUtf8Error),
}

/// Thread-safe, SQLite-backed per-path versioned artifact store with
/// content-addressed SHA-256 blob storage.
#[derive(Clone)]
pub struct ArtifactStore {
    conn: Arc<Mutex<Connection>>,
    blobs_dir: PathBuf,
    max_bytes: usize,
    _temp_dir: Option<Arc<TempDir>>,
}

impl std::fmt::Debug for ArtifactStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtifactStore")
            .field("blobs_dir", &self.blobs_dir)
            .field("max_bytes", &self.max_bytes)
            .finish()
    }
}

impl ArtifactStore {
    /// Opens (or creates) an artifact store rooted at `store_root`.
    ///
    /// Metadata lives at `{store_root}/artifacts/artifacts.sqlite3` and blobs
    /// live under `{store_root}/artifacts/blobs/`.
    pub fn open(store_root: &Path) -> Result<Self, ArtifactError> {
        let artifacts_dir = store_root.join("artifacts");
        let blobs_dir = artifacts_dir.join("blobs");
        create_private_dir(&blobs_dir)?;
        tighten_dir_mode_0700(&artifacts_dir, "artifacts dir");
        tighten_dir_mode_0700(&blobs_dir, "artifacts blobs dir");
        let db_path = artifacts_dir.join(DB_FILENAME);
        precreate_private_sqlite_file(&db_path)?;
        let conn = Connection::open(&db_path)?;
        tighten_file_mode_0600(&db_path, "artifact store");
        configure_connection(&conn)?;
        init_schema(&conn)?;
        tighten_sqlite_sidecars(&db_path);
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            blobs_dir,
            max_bytes: DEFAULT_MAX_ARTIFACT_BYTES,
            _temp_dir: None,
        })
    }

    /// Creates an ephemeral in-memory metadata store backed by a temporary
    /// blob directory that is cleaned up when all clones are dropped.
    pub fn in_memory_temp() -> Result<Self, ArtifactError> {
        let temp_dir = TempDir::new()?;
        let blobs_dir = temp_dir.path().join("artifacts").join("blobs");
        fs::create_dir_all(&blobs_dir)?;
        let conn = Connection::open_in_memory()?;
        configure_connection(&conn)?;
        init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            blobs_dir,
            max_bytes: DEFAULT_MAX_ARTIFACT_BYTES,
            _temp_dir: Some(Arc::new(temp_dir)),
        })
    }

    /// Overrides the maximum allowed artifact size in bytes.
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Returns the configured maximum artifact size in bytes.
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Returns the directory containing content-addressed SHA-256 blobs.
    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }

    /// Writes a new revision of `(scope_id, path)` using an atomic per-path CAS
    /// check when `expected_revision` is provided.
    ///
    /// Writers targeting different paths never contend on a shared head.
    pub fn write(
        &self,
        scope_id: &str,
        path: &str,
        content: &str,
        author_chat_id: &str,
        expected_revision: Option<u64>,
        content_type: Option<&str>,
    ) -> Result<TreeArtifactMeta, ArtifactError> {
        validate_scope_id(scope_id)?;
        let norm_path = normalize_artifact_path(path)?;
        let bytes = content.as_bytes();
        self.ensure_size(bytes.len())?;

        let resolved_ct = content_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| infer_content_type(&norm_path));
        let now_ms = Utc::now().timestamp_millis();

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_meta = load_head_meta(&tx, scope_id, &norm_path)?;
        let current_rev = current_meta.as_ref().map_or(0, |m| m.revision);

        if let Some(expected) = expected_revision
            && expected != current_rev
        {
            return Err(ArtifactError::RevisionConflict {
                path: norm_path,
                expected,
                actual: current_rev,
                current_meta,
            });
        }

        // Write the blob only after CAS passes so RevisionConflict never leaves orphan blobs.
        let (sha256, created_blob) = self.write_blob(bytes)?;
        let mut blob_guard = NewBlobGuard(created_blob);
        let next_rev = current_rev + 1;
        let meta = insert_revision(
            &tx,
            scope_id,
            &norm_path,
            next_rev,
            &sha256,
            bytes.len() as u64,
            author_chat_id,
            now_ms,
            resolved_ct,
        )?;
        tx.commit()?;
        blob_guard.disarm();
        Ok(meta)
    }

    /// Applies an exact-unique-match replacement to `(scope_id, path)`.
    ///
    /// Implements Amp's optimistic merge rule: if `expected_revision` is older
    /// than the current revision, the patch still succeeds as long as `old_str`
    /// continues to match uniquely in the latest revision. If `old_str` matches
    /// zero or multiple times, returns [`ArtifactError::PatchConflict`].
    pub fn patch(
        &self,
        scope_id: &str,
        path: &str,
        old_str: &str,
        new_str: &str,
        author_chat_id: &str,
        expected_revision: Option<u64>,
    ) -> Result<TreeArtifactMeta, ArtifactError> {
        validate_scope_id(scope_id)?;
        let norm_path = normalize_artifact_path(path)?;

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_meta =
            load_head_meta(&tx, scope_id, &norm_path)?.ok_or_else(|| ArtifactError::NotFound {
                scope_id: scope_id.to_string(),
                path: norm_path.clone(),
            })?;
        let current_rev = current_meta.revision;

        if let Some(expected) = expected_revision
            && expected > current_rev
        {
            return Err(ArtifactError::RevisionConflict {
                path: norm_path,
                expected,
                actual: current_rev,
                current_meta: Some(current_meta),
            });
        }

        if old_str.is_empty() {
            return Err(ArtifactError::PatchConflict {
                current_revision: current_rev,
                reason: "old_str must not be empty".to_string(),
            });
        }

        let current_content = self.read_blob(&current_meta.sha256)?;
        let match_count = count_exact_occurrences(&current_content, old_str);
        if match_count == 0 {
            let reason = match expected_revision {
                Some(expected) if expected < current_rev => format!(
                    "old_str not found in latest revision {current_rev} (advanced from {expected})"
                ),
                _ => "old_str not found".to_string(),
            };
            return Err(ArtifactError::PatchConflict {
                current_revision: current_rev,
                reason,
            });
        }
        if match_count > 1 {
            return Err(ArtifactError::PatchConflict {
                current_revision: current_rev,
                reason: format!("old_str matched {match_count} locations; match must be unique"),
            });
        }

        let updated = current_content.replacen(old_str, new_str, 1);
        let bytes = updated.as_bytes();
        self.ensure_size(bytes.len())?;
        let (sha256, created_blob) = self.write_blob(bytes)?;
        let mut blob_guard = NewBlobGuard(created_blob);
        let now_ms = Utc::now().timestamp_millis();
        let next_rev = current_rev + 1;

        let meta = insert_revision(
            &tx,
            scope_id,
            &norm_path,
            next_rev,
            &sha256,
            bytes.len() as u64,
            author_chat_id,
            now_ms,
            &current_meta.content_type,
        )?;
        tx.commit()?;
        blob_guard.disarm();
        Ok(meta)
    }

    /// Reads the latest revision (or a specific historical `revision`) of an artifact.
    pub fn read(
        &self,
        scope_id: &str,
        path: &str,
        revision: Option<u64>,
    ) -> Result<TreeArtifact, ArtifactError> {
        validate_scope_id(scope_id)?;
        let norm_path = normalize_artifact_path(path)?;

        let meta = {
            let conn = self.lock_conn();
            match revision {
                None => load_head_meta(&conn, scope_id, &norm_path)?.ok_or_else(|| {
                    ArtifactError::NotFound {
                        scope_id: scope_id.to_string(),
                        path: norm_path.clone(),
                    }
                })?,
                Some(rev) => load_revision_meta(&conn, scope_id, &norm_path, rev)?.ok_or_else(
                    || ArtifactError::RevisionNotFound {
                        scope_id: scope_id.to_string(),
                        path: norm_path.clone(),
                        revision: rev,
                    },
                )?,
            }
        };

        let content = self.read_blob(&meta.sha256)?;
        Ok(TreeArtifact { meta, content })
    }

    /// Lists the latest metadata for all artifacts in `scope_id`, optionally
    /// filtered by a path-component-boundary `prefix`.
    pub fn list(
        &self,
        scope_id: &str,
        prefix: Option<&str>,
    ) -> Result<Vec<TreeArtifactMeta>, ArtifactError> {
        validate_scope_id(scope_id)?;
        let normalized_prefix = match prefix {
            None => None,
            Some(raw) => {
                let trimmed = raw.trim_end_matches('/');
                if trimmed.is_empty() {
                    None
                } else {
                    Some(normalize_artifact_path(trimmed)?)
                }
            }
        };

        let conn = self.lock_conn();
        let mut out = Vec::new();
        match normalized_prefix {
            None => {
                let mut stmt = conn.prepare(
                    "SELECT r.path, r.revision, r.sha256, r.bytes, r.updated_at_ms,
                            r.updated_by_chat_id, r.content_type
                     FROM artifact_heads h
                     JOIN artifact_revisions r
                       ON r.scope_id = h.scope_id
                      AND r.path = h.path
                      AND r.revision = h.revision
                     WHERE h.scope_id = ?1
                     ORDER BY r.path ASC",
                )?;
                let rows = stmt.query_map(params![scope_id], row_to_meta)?;
                for row in rows {
                    out.push(row?);
                }
            }
            Some(prefix) => {
                let pattern = format!("{}/%", escape_like(&prefix));
                let mut stmt = conn.prepare(
                    "SELECT r.path, r.revision, r.sha256, r.bytes, r.updated_at_ms,
                            r.updated_by_chat_id, r.content_type
                     FROM artifact_heads h
                     JOIN artifact_revisions r
                       ON r.scope_id = h.scope_id
                      AND r.path = h.path
                      AND r.revision = h.revision
                     WHERE h.scope_id = ?1
                       AND (r.path = ?2 OR r.path LIKE ?3 ESCAPE '\\')
                     ORDER BY r.path ASC",
                )?;
                let rows = stmt.query_map(params![scope_id, prefix, pattern], row_to_meta)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Returns revision history for `(scope_id, path)` newest-first, capped by
    /// `limit` (up to 500 entries).
    pub fn history(
        &self,
        scope_id: &str,
        path: &str,
        limit: usize,
    ) -> Result<Vec<TreeArtifactMeta>, ArtifactError> {
        validate_scope_id(scope_id)?;
        let norm_path = normalize_artifact_path(path)?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        let clamped = limit.min(MAX_HISTORY_LIMIT) as i64;

        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT path, revision, sha256, bytes, updated_at_ms,
                    updated_by_chat_id, content_type
             FROM artifact_revisions
             WHERE scope_id = ?1 AND path = ?2
             ORDER BY revision DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![scope_id, norm_path, clamped], row_to_meta)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Copies the latest revision of `(from_scope_id, from_path)` to
    /// `(to_scope_id, to_path)` without duplicating the underlying blob.
    pub fn copy(
        &self,
        from_scope_id: &str,
        from_path: &str,
        to_scope_id: &str,
        to_path: &str,
        author_chat_id: &str,
    ) -> Result<TreeArtifactMeta, ArtifactError> {
        validate_scope_id(from_scope_id)?;
        validate_scope_id(to_scope_id)?;
        let src_norm = normalize_artifact_path(from_path)?;
        let dst_norm = normalize_artifact_path(to_path)?;
        let now_ms = Utc::now().timestamp_millis();

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let src_meta =
            load_head_meta(&tx, from_scope_id, &src_norm)?.ok_or_else(|| {
                ArtifactError::NotFound {
                    scope_id: from_scope_id.to_string(),
                    path: src_norm,
                }
            })?;
        let dst_rev = load_head_meta(&tx, to_scope_id, &dst_norm)?.map_or(0, |m| m.revision);

        let meta = insert_revision(
            &tx,
            to_scope_id,
            &dst_norm,
            dst_rev + 1,
            &src_meta.sha256,
            src_meta.bytes,
            author_chat_id,
            now_ms,
            &src_meta.content_type,
        )?;
        tx.commit()?;
        Ok(meta)
    }

    /// Deletes `(scope_id, path)` and its revision metadata.
    ///
    /// Returns `true` if an artifact existed and was removed, `false` otherwise.
    /// Content-addressed blobs are preserved because other scopes/paths may share them.
    pub fn delete(&self, scope_id: &str, path: &str) -> Result<bool, ArtifactError> {
        validate_scope_id(scope_id)?;
        let norm_path = normalize_artifact_path(path)?;

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let head_deleted = tx.execute(
            "DELETE FROM artifact_heads WHERE scope_id = ?1 AND path = ?2",
            params![scope_id, norm_path],
        )?;
        tx.execute(
            "DELETE FROM artifact_revisions WHERE scope_id = ?1 AND path = ?2",
            params![scope_id, norm_path],
        )?;
        tx.commit()?;
        Ok(head_deleted > 0)
    }

    /// Exports an artifact into `workspace_root/dest_rel_path`, enforcing strict
    /// symlink-aware containment inside `workspace_root`.
    pub fn export_to_workspace(
        &self,
        scope_id: &str,
        artifact_path: &str,
        workspace_root: &Path,
        dest_rel_path: &str,
    ) -> Result<PathBuf, ArtifactError> {
        let artifact = self.read(scope_id, artifact_path, None)?;
        ensure_workspace_root_not_symlink(workspace_root)?;
        let canonical_root = fs::canonicalize(workspace_root)?;
        let target = resolve_workspace_dest_path(&canonical_root, dest_rel_path)?;
        let parent = target.parent().ok_or_else(|| ArtifactError::InvalidWorkspacePath {
            path: dest_rel_path.to_string(),
            reason: "missing parent directory".to_string(),
        })?;
        if !parent.starts_with(&canonical_root) {
            return Err(ArtifactError::InvalidWorkspacePath {
                path: dest_rel_path.to_string(),
                reason: "destination escapes workspace root".to_string(),
            });
        }
        fs::create_dir_all(parent)?;

        let canonical_parent = fs::canonicalize(parent)?;
        if !canonical_parent.starts_with(&canonical_root) {
            return Err(ArtifactError::InvalidWorkspacePath {
                path: dest_rel_path.to_string(),
                reason: "destination escapes workspace root".to_string(),
            });
        }

        let final_target = canonical_parent.join(target.file_name().ok_or_else(|| {
            ArtifactError::InvalidWorkspacePath {
                path: dest_rel_path.to_string(),
                reason: "missing file name".to_string(),
            }
        })?);
        match fs::symlink_metadata(&final_target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(ArtifactError::InvalidWorkspacePath {
                        path: dest_rel_path.to_string(),
                        reason: "symlink is not allowed".to_string(),
                    });
                }
                if meta.is_dir() {
                    return Err(ArtifactError::InvalidWorkspacePath {
                        path: dest_rel_path.to_string(),
                        reason: "destination is a directory".to_string(),
                    });
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(ArtifactError::Io(err)),
        }

        let mut tmp = NamedTempFile::new_in(&canonical_parent)?;
        tmp.write_all(artifact.content.as_bytes())?;
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist(&final_target).map_err(|e| e.error)?;
        Ok(final_target)
    }

    /// Imports a UTF-8 file from `workspace_root/src_rel_path` into the artifact
    /// store, enforcing strict symlink-aware containment and the size cap.
    pub fn import_from_workspace(
        &self,
        scope_id: &str,
        workspace_root: &Path,
        src_rel_path: &str,
        artifact_path: &str,
        author_chat_id: &str,
    ) -> Result<TreeArtifactMeta, ArtifactError> {
        validate_scope_id(scope_id)?;
        let _ = normalize_artifact_path(artifact_path)?;
        let src_path = resolve_workspace_src_path(workspace_root, src_rel_path)?;
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = opts.open(&src_path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(ArtifactError::InvalidWorkspacePath {
                path: src_rel_path.to_string(),
                reason: "source path is not a regular file".to_string(),
            });
        }
        if meta.len() > self.max_bytes as u64 {
            return Err(ArtifactError::TooLarge {
                size: usize::try_from(meta.len()).unwrap_or(usize::MAX),
                max: self.max_bytes,
            });
        }
        let mut bytes = Vec::new();
        let read_limit = (self.max_bytes as u64).saturating_add(1);
        file.take(read_limit).read_to_end(&mut bytes)?;
        self.ensure_size(bytes.len())?;
        let content = String::from_utf8(bytes)?;
        self.write(scope_id, artifact_path, &content, author_chat_id, None, None)
    }

    fn lock_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ensure_size(&self, size: usize) -> Result<(), ArtifactError> {
        if size > self.max_bytes {
            return Err(ArtifactError::TooLarge {
                size,
                max: self.max_bytes,
            });
        }
        Ok(())
    }

    fn blob_path(&self, sha256: &str) -> Result<PathBuf, ArtifactError> {
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ArtifactError::InvalidPath {
                path: sha256.to_string(),
                reason: "invalid blob digest".to_string(),
            });
        }
        Ok(self.blobs_dir.join(&sha256[..2]).join(sha256))
    }

    fn write_blob(&self, bytes: &[u8]) -> Result<(String, Option<PathBuf>), ArtifactError> {
        let sha256 = crate::repos::hex(&Sha256::digest(bytes));
        let target = self.blob_path(&sha256)?;
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if !meta.is_file() {
                    return Err(ArtifactError::InvalidPath {
                        path: sha256,
                        reason: "existing blob path is not a regular file".to_string(),
                    });
                }
                return Ok((sha256, None));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(ArtifactError::Io(err)),
        }
        let parent = target
            .parent()
            .ok_or_else(|| ArtifactError::Io(std::io::Error::other("blob parent missing")))?;
        create_private_dir(parent)?;
        let mut tmp = NamedTempFile::new_in(parent)?;
        tmp.write_all(bytes)?;
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        match tmp.persist_noclobber(&target) {
            Ok(_) => Ok((sha256, Some(target))),
            Err(err) => {
                // Concurrent identical blob writes are idempotent when target is a regular file.
                match fs::symlink_metadata(&target) {
                    Ok(meta) if meta.is_file() => Ok((sha256, None)),
                    _ => Err(ArtifactError::Io(err.error)),
                }
            }
        }
    }

    fn read_blob(&self, sha256: &str) -> Result<String, ArtifactError> {
        let path = self.blob_path(sha256)?;
        let bytes = fs::read(path)?;
        Ok(String::from_utf8(bytes)?)
    }
}

/// Validates and normalizes an artifact path to a clean forward-slash relative
/// path (for example `"reports/auth-audit.md"`).
///
/// Rejects empty paths, leading/trailing slashes, backslashes, `..` traversal,
/// absolute/drive-prefixed paths, and NUL/control characters.
pub fn normalize_artifact_path(raw: &str) -> Result<String, ArtifactError> {
    let invalid = |reason: &str| ArtifactError::InvalidPath {
        path: raw.to_string(),
        reason: reason.to_string(),
    };
    if raw.is_empty() {
        return Err(invalid("path must not be empty"));
    }
    if raw.chars().any(char::is_control) {
        return Err(invalid("path contains NUL or control character"));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(invalid("absolute path is not allowed"));
    }
    if raw.ends_with('/') || raw.ends_with('\\') {
        return Err(invalid("trailing slash is not allowed"));
    }
    if raw.contains('\\') {
        return Err(invalid("backslash is not allowed"));
    }
    if raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':' {
        return Err(invalid("drive prefix is not allowed"));
    }
    if Path::new(raw)
        .components()
        .any(|c| matches!(c, Component::RootDir | Component::Prefix(_)))
    {
        return Err(invalid("absolute path is not allowed"));
    }

    let mut segments = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" | "." => continue,
            ".." => return Err(invalid("parent traversal '..' is not allowed")),
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return Err(invalid("path resolves to empty"));
    }
    Ok(segments.join("/"))
}

fn validate_workspace_rel_path(raw: &str) -> Result<PathBuf, ArtifactError> {
    let norm = normalize_artifact_path(raw).map_err(|err| ArtifactError::InvalidWorkspacePath {
        path: raw.to_string(),
        reason: match err {
            ArtifactError::InvalidPath { reason, .. } => reason,
            other => other.to_string(),
        },
    })?;
    let mut out = PathBuf::new();
    for seg in norm.split('/') {
        out.push(seg);
    }
    Ok(out)
}

fn resolve_workspace_dest_path(
    canonical_root: &Path,
    dest_rel_path: &str,
) -> Result<PathBuf, ArtifactError> {
    let rel = validate_workspace_rel_path(dest_rel_path)?;
    let mut current = canonical_root.to_path_buf();

    let components: Vec<_> = rel.components().collect();
    for (idx, comp) in components.iter().enumerate() {
        let is_last = idx + 1 == components.len();
        let next = current.join(comp);
        match fs::symlink_metadata(&next) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(ArtifactError::InvalidWorkspacePath {
                        path: dest_rel_path.to_string(),
                        reason: "symlink is not allowed".to_string(),
                    });
                }
                if is_last && meta.is_dir() {
                    return Err(ArtifactError::InvalidWorkspacePath {
                        path: dest_rel_path.to_string(),
                        reason: "destination is a directory".to_string(),
                    });
                }
                if !is_last && !meta.is_dir() {
                    return Err(ArtifactError::InvalidWorkspacePath {
                        path: dest_rel_path.to_string(),
                        reason: "parent path component is not a directory".to_string(),
                    });
                }
                current = next;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                current = next;
                for rest in &components[idx + 1..] {
                    current.push(rest);
                }
                break;
            }
            Err(err) => return Err(ArtifactError::Io(err)),
        }
    }

    if !current.starts_with(canonical_root) || current == canonical_root {
        return Err(ArtifactError::InvalidWorkspacePath {
            path: dest_rel_path.to_string(),
            reason: "destination escapes workspace root".to_string(),
        });
    }
    Ok(current)
}

struct NewBlobGuard(Option<PathBuf>);

impl NewBlobGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for NewBlobGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn ensure_workspace_root_not_symlink(workspace_root: &Path) -> Result<(), ArtifactError> {
    let meta = fs::symlink_metadata(workspace_root)?;
    if meta.file_type().is_symlink() {
        return Err(ArtifactError::InvalidWorkspacePath {
            path: workspace_root.display().to_string(),
            reason: "workspace root must not be a symlink".to_string(),
        });
    }
    Ok(())
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

fn tighten_dir_mode_0700(dir: &Path, label: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = fs::set_permissions(dir, fs::Permissions::from_mode(0o700)) {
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
        let _file = fs::OpenOptions::new()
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
        if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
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
                tighten_file_mode_0600(sidecar_path, "artifact store sidecar");
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
}

fn resolve_workspace_src_path(
    workspace_root: &Path,
    src_rel_path: &str,
) -> Result<PathBuf, ArtifactError> {
    let rel = validate_workspace_rel_path(src_rel_path)?;
    ensure_workspace_root_not_symlink(workspace_root)?;
    let canonical_root = fs::canonicalize(workspace_root)?;
    let mut current = canonical_root.clone();

    let components: Vec<_> = rel.components().collect();
    for (idx, comp) in components.iter().enumerate() {
        let is_last = idx + 1 == components.len();
        let next = current.join(comp);
        let meta = fs::symlink_metadata(&next)?;
        if meta.file_type().is_symlink() {
            return Err(ArtifactError::InvalidWorkspacePath {
                path: src_rel_path.to_string(),
                reason: "symlink is not allowed".to_string(),
            });
        }
        if !is_last && !meta.is_dir() {
            return Err(ArtifactError::InvalidWorkspacePath {
                path: src_rel_path.to_string(),
                reason: "parent path component is not a directory".to_string(),
            });
        }
        if is_last && !meta.is_file() {
            return Err(ArtifactError::InvalidWorkspacePath {
                path: src_rel_path.to_string(),
                reason: "source path is not a regular file".to_string(),
            });
        }
        current = next;
    }

    if !current.starts_with(&canonical_root) || current == canonical_root {
        return Err(ArtifactError::InvalidWorkspacePath {
            path: src_rel_path.to_string(),
            reason: "source escapes workspace root".to_string(),
        });
    }
    Ok(current)
}

fn validate_scope_id(scope_id: &str) -> Result<(), ArtifactError> {
    if scope_id.trim().is_empty() || scope_id.chars().any(char::is_control) {
        return Err(ArtifactError::InvalidScope);
    }
    Ok(())
}

fn configure_connection(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(())
}

fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS artifact_revisions (
             scope_id TEXT NOT NULL,
             path TEXT NOT NULL,
             revision INTEGER NOT NULL,
             sha256 TEXT NOT NULL,
             bytes INTEGER NOT NULL,
             updated_by_chat_id TEXT NOT NULL,
             updated_at_ms INTEGER NOT NULL,
             content_type TEXT NOT NULL,
             PRIMARY KEY (scope_id, path, revision)
         );
         CREATE TABLE IF NOT EXISTS artifact_heads (
             scope_id TEXT NOT NULL,
             path TEXT NOT NULL,
             revision INTEGER NOT NULL,
             PRIMARY KEY (scope_id, path)
         );
         CREATE INDEX IF NOT EXISTS idx_artifact_revisions_scope_path
             ON artifact_revisions (scope_id, path, revision DESC);",
    )
}

fn load_head_meta(
    conn: &Connection,
    scope_id: &str,
    path: &str,
) -> rusqlite::Result<Option<TreeArtifactMeta>> {
    conn.query_row(
        "SELECT r.path, r.revision, r.sha256, r.bytes, r.updated_at_ms,
                r.updated_by_chat_id, r.content_type
         FROM artifact_heads h
         JOIN artifact_revisions r
           ON r.scope_id = h.scope_id
          AND r.path = h.path
          AND r.revision = h.revision
         WHERE h.scope_id = ?1 AND h.path = ?2",
        params![scope_id, path],
        row_to_meta,
    )
    .optional()
}

fn load_revision_meta(
    conn: &Connection,
    scope_id: &str,
    path: &str,
    revision: u64,
) -> rusqlite::Result<Option<TreeArtifactMeta>> {
    conn.query_row(
        "SELECT path, revision, sha256, bytes, updated_at_ms,
                updated_by_chat_id, content_type
         FROM artifact_revisions
         WHERE scope_id = ?1 AND path = ?2 AND revision = ?3",
        params![scope_id, path, i64::try_from(revision).unwrap_or(i64::MAX)],
        row_to_meta,
    )
    .optional()
}

#[allow(clippy::too_many_arguments)]
fn insert_revision(
    conn: &Connection,
    scope_id: &str,
    path: &str,
    revision: u64,
    sha256: &str,
    bytes: u64,
    author_chat_id: &str,
    updated_at_ms: i64,
    content_type: &str,
) -> rusqlite::Result<TreeArtifactMeta> {
    let rev_i64 = i64::try_from(revision).unwrap_or(i64::MAX);
    let bytes_i64 = i64::try_from(bytes).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT INTO artifact_revisions
             (scope_id, path, revision, sha256, bytes, updated_by_chat_id, updated_at_ms, content_type)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            scope_id,
            path,
            rev_i64,
            sha256,
            bytes_i64,
            author_chat_id,
            updated_at_ms,
            content_type,
        ],
    )?;
    conn.execute(
        "INSERT INTO artifact_heads (scope_id, path, revision)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(scope_id, path) DO UPDATE SET revision = excluded.revision",
        params![scope_id, path, rev_i64],
    )?;
    Ok(TreeArtifactMeta {
        path: path.to_string(),
        revision,
        sha256: sha256.to_string(),
        bytes,
        updated_at: DateTime::from_timestamp_millis(updated_at_ms).unwrap_or_else(Utc::now),
        updated_by_chat_id: author_chat_id.to_string(),
        content_type: content_type.to_string(),
    })
}

fn row_to_meta(row: &rusqlite::Row<'_>) -> rusqlite::Result<TreeArtifactMeta> {
    let path: String = row.get(0)?;
    let revision: i64 = row.get(1)?;
    let sha256: String = row.get(2)?;
    let bytes: i64 = row.get(3)?;
    let updated_at_ms: i64 = row.get(4)?;
    let updated_by_chat_id: String = row.get(5)?;
    let content_type: String = row.get(6)?;
    Ok(TreeArtifactMeta {
        path,
        revision: u64::try_from(revision).unwrap_or(0),
        sha256,
        bytes: u64::try_from(bytes).unwrap_or(0),
        updated_at: DateTime::from_timestamp_millis(updated_at_ms).unwrap_or_else(Utc::now),
        updated_by_chat_id,
        content_type,
    })
}

/// Counts exact occurrences of `needle` in `haystack`, including overlapping matches
/// (so `"aa"` inside `"aaa"` counts as 2 rather than 1).
fn count_exact_occurrences(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let mut count = 0;
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        count += 1;
        let abs = start + pos;
        let step = haystack[abs..].chars().next().map_or(1, char::len_utf8);
        start = abs + step;
        if start > haystack.len() {
            break;
        }
    }
    count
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

fn infer_content_type(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("md" | "markdown") => "text/markdown",
        Some("json") => "application/json",
        Some("toml") => "application/toml",
        Some("yaml" | "yml") => "application/yaml",
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        Some("js" | "mjs") => "text/javascript",
        Some("ts" | "tsx") => "text/typescript",
        Some("rs") => "text/x-rust",
        Some("py") => "text/x-python",
        Some("csv") => "text/csv",
        Some("xml") => "application/xml",
        _ => "text/plain",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn normalize_path_accepts_valid_and_rejects_traversal() {
        assert_eq!(
            normalize_artifact_path("reports/auth-audit.md").unwrap(),
            "reports/auth-audit.md"
        );
        assert_eq!(
            normalize_artifact_path("reports/./sub//note.md").unwrap(),
            "reports/sub/note.md"
        );
        assert_eq!(normalize_artifact_path("summary.txt").unwrap(), "summary.txt");

        for bad in [
            "",
            ".",
            "./.",
            "..",
            "../secret.md",
            "reports/../secret.md",
            "reports/..",
            "/etc/passwd",
            "reports/",
            "reports\\audit.md",
            "C:/windows/system32",
            "reports/bad\0name.md",
            "reports/bad\nname.md",
        ] {
            assert!(
                normalize_artifact_path(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn open_persists_across_reopen_and_in_memory_temp_works() {
        let dir = TempDir::new().unwrap();
        let store = ArtifactStore::open(dir.path()).unwrap();
        let meta = store
            .write("tree-1", "reports/plan.md", "# Plan\nv1", "chat-a", None, None)
            .unwrap();
        assert_eq!(meta.revision, 1);
        assert_eq!(meta.content_type, "text/markdown");

        drop(store);
        let reopened = ArtifactStore::open(dir.path()).unwrap();
        let art = reopened.read("tree-1", "reports/plan.md", None).unwrap();
        assert_eq!(art.meta, meta);
        assert_eq!(art.content, "# Plan\nv1");

        let mem = ArtifactStore::in_memory_temp().unwrap();
        let m = mem.write("s", "a.txt", "hi", "c", None, None).unwrap();
        assert_eq!(mem.read("s", "a.txt", Some(1)).unwrap().meta.sha256, m.sha256);
    }

    #[test]
    fn cas_revision_conflict_rejected_without_clobber() {
        let store = ArtifactStore::in_memory_temp().unwrap();
        // Creating with expected_revision = Some(1) fails when absent (actual = 0).
        let err = store
            .write("t1", "doc.md", "v1", "c1", Some(1), None)
            .unwrap_err();
        assert!(matches!(
            err,
            ArtifactError::RevisionConflict {
                expected: 1,
                actual: 0,
                current_meta: None,
                ..
            }
        ));

        let m1 = store
            .write("t1", "doc.md", "v1", "c1", Some(0), None)
            .unwrap();
        assert_eq!(m1.revision, 1);

        let m2 = store
            .write("t1", "doc.md", "v2", "c2", Some(1), None)
            .unwrap();
        assert_eq!(m2.revision, 2);

        // Stale writer expecting rev 1 is rejected with full current_meta.
        let err = store
            .write("t1", "doc.md", "stale", "c3", Some(1), None)
            .unwrap_err();
        match err {
            ArtifactError::RevisionConflict {
                expected,
                actual,
                current_meta,
                ..
            } => {
                assert_eq!(expected, 1);
                assert_eq!(actual, 2);
                assert_eq!(current_meta, Some(m2.clone()));
            }
            other => panic!("unexpected error: {other:?}"),
        }

        // Content remains untouched.
        assert_eq!(store.read("t1", "doc.md", None).unwrap().content, "v2");
        assert_eq!(store.read("t1", "doc.md", Some(1)).unwrap().content, "v1");
    }

    #[test]
    fn patch_supports_amp_optimistic_merge_and_rejects_conflicts() {
        let store = ArtifactStore::in_memory_temp().unwrap();
        store
            .write(
                "t1",
                "notes.md",
                "# Header\n\nSection A: old-a\n\nSection B: old-b\n",
                "root",
                None,
                None,
            )
            .unwrap();

        // Worker 1 edits Section A at rev 1 -> rev 2.
        let m2 = store
            .patch("t1", "notes.md", "Section A: old-a", "Section A: new-a", "w1", Some(1))
            .unwrap();
        assert_eq!(m2.revision, 2);

        // Worker 2 still had expected_revision = Some(1), but Section B still matches uniquely!
        let m3 = store
            .patch("t1", "notes.md", "Section B: old-b", "Section B: new-b", "w2", Some(1))
            .unwrap();
        assert_eq!(m3.revision, 3);
        let merged = store.read("t1", "notes.md", None).unwrap().content;
        assert!(merged.contains("Section A: new-a"));
        assert!(merged.contains("Section B: new-b"));

        // Stale patch whose target text was changed must fail cleanly.
        let err = store
            .patch("t1", "notes.md", "Section A: old-a", "bad", "w3", Some(1))
            .unwrap_err();
        assert!(matches!(
            err,
            ArtifactError::PatchConflict {
                current_revision: 3,
                ..
            }
        ));

        // Ambiguous non-unique match must fail cleanly.
        store
            .write("t1", "dup.txt", "aaa", "root", None, None)
            .unwrap();
        let err = store
            .patch("t1", "dup.txt", "aa", "bb", "w1", None)
            .unwrap_err();
        assert!(matches!(
            err,
            ArtifactError::PatchConflict {
                current_revision: 1,
                ..
            }
        ));
    }

    #[test]
    fn concurrent_writes_to_distinct_paths_have_zero_conflicts() {
        let store = ArtifactStore::in_memory_temp().unwrap();
        let mut handles = Vec::new();
        for i in 0..16 {
            let store = store.clone();
            handles.push(thread::spawn(move || {
                let path = format!("workers/worker-{i:02}.md");
                for rev in 0..5u64 {
                    let body = format!("worker {i} iteration {rev}");
                    let meta = store
                        .write(
                            "tree-par",
                            &path,
                            &body,
                            &format!("chat-{i}"),
                            Some(rev),
                            None,
                        )
                        .unwrap();
                    assert_eq!(meta.revision, rev + 1);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let all = store.list("tree-par", Some("workers")).unwrap();
        assert_eq!(all.len(), 16);
        assert!(all.iter().all(|m| m.revision == 5));
        assert_eq!(store.history("tree-par", "workers/worker-07.md", 10).unwrap().len(), 5);
    }

    #[test]
    fn list_prefix_respects_component_boundary_and_copy_delete_work() {
        let store = ArtifactStore::in_memory_temp().unwrap();
        store.write("s1", "reports/a.md", "A", "c1", None, None).unwrap();
        store.write("s1", "reports/sub/b.md", "B", "c1", None, None).unwrap();
        store.write("s1", "reports2/c.md", "C", "c1", None, None).unwrap();
        store.write("s1", "reports_v2/d.md", "D", "c1", None, None).unwrap();

        let matched: Vec<_> = store
            .list("s1", Some("reports/"))
            .unwrap()
            .into_iter()
            .map(|m| m.path)
            .collect();
        assert_eq!(matched, vec!["reports/a.md", "reports/sub/b.md"]);

        let copied = store
            .copy("s1", "reports/a.md", "parent", "final/a.md", "parent-chat")
            .unwrap();
        assert_eq!(copied.revision, 1);
        assert_eq!(copied.updated_by_chat_id, "parent-chat");
        assert_eq!(store.read("parent", "final/a.md", None).unwrap().content, "A");

        assert!(store.delete("s1", "reports/a.md").unwrap());
        assert!(!store.delete("s1", "reports/a.md").unwrap());
        assert!(matches!(
            store.read("s1", "reports/a.md", None),
            Err(ArtifactError::NotFound { .. })
        ));
        // Blob is still readable via the copied artifact!
        assert_eq!(store.read("parent", "final/a.md", None).unwrap().content, "A");
    }

    #[test]
    fn max_artifact_size_enforced() {
        let store = ArtifactStore::in_memory_temp().unwrap().with_max_bytes(16);
        assert!(store.write("s", "ok.txt", "0123456789abcdef", "c", None, None).is_ok());
        let err = store
            .write("s", "big.txt", "0123456789abcdefX", "c", None, None)
            .unwrap_err();
        assert!(matches!(err, ArtifactError::TooLarge { size: 17, max: 16 }));

        // Patch pushing size over cap is also rejected.
        let err = store
            .patch("s", "ok.txt", "0123", "012345", "c", None)
            .unwrap_err();
        assert!(matches!(err, ArtifactError::TooLarge { size: 18, max: 16 }));
    }

    #[test]
    fn export_and_import_enforce_workspace_containment_and_block_symlinks() {
        let store = ArtifactStore::in_memory_temp().unwrap().with_max_bytes(128);
        let ws = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let outside_secret = outside.path().join("secret.txt");
        fs::write(&outside_secret, "top-secret").unwrap();

        store
            .write("t1", "out/report.md", "safe report", "c1", None, None)
            .unwrap();

        // Normal export succeeds.
        let exported = store
            .export_to_workspace("t1", "out/report.md", ws.path(), "docs/report.md")
            .unwrap();
        assert_eq!(fs::read_to_string(exported).unwrap(), "safe report");

        // Normal import succeeds.
        let imported = store
            .import_from_workspace("t1", ws.path(), "docs/report.md", "in/imported.md", "c2")
            .unwrap();
        assert_eq!(imported.bytes, 11);
        assert_eq!(
            store.read("t1", "in/imported.md", None).unwrap().content,
            "safe report"
        );

        // Traversal escapes rejected on both export and import.
        assert!(
            store
                .export_to_workspace("t1", "out/report.md", ws.path(), "../escape.md")
                .is_err()
        );
        assert!(
            store
                .import_from_workspace("t1", ws.path(), "../secret.txt", "in/x.md", "c2")
                .is_err()
        );

        // Oversized import rejected before storing.
        fs::write(ws.path().join("huge.txt"), vec![b'a'; 200]).unwrap();
        assert!(matches!(
            store.import_from_workspace("t1", ws.path(), "huge.txt", "in/huge.md", "c2"),
            Err(ArtifactError::TooLarge { size: 200, max: 128 })
        ));

        // Symlink escape defenses.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let escape_dir_link = ws.path().join("escape_dir");
            symlink(outside.path(), &escape_dir_link).unwrap();
            let escape_file_link = ws.path().join("escape_file.txt");
            symlink(&outside_secret, &escape_file_link).unwrap();
            let dangling_link = ws.path().join("dangling.txt");
            symlink(outside.path().join("nonexistent.txt"), &dangling_link).unwrap();

            assert!(
                store
                    .export_to_workspace("t1", "out/report.md", ws.path(), "escape_dir/pwned.md")
                    .is_err()
            );
            assert!(
                store
                    .export_to_workspace("t1", "out/report.md", ws.path(), "escape_file.txt")
                    .is_err()
            );
            assert!(
                store
                    .export_to_workspace("t1", "out/report.md", ws.path(), "dangling.txt")
                    .is_err()
            );
            assert!(
                store
                    .import_from_workspace("t1", ws.path(), "escape_file.txt", "in/leak.md", "c2")
                    .is_err()
            );
            assert!(
                store
                    .import_from_workspace("t1", ws.path(), "escape_dir/secret.txt", "in/leak2.md", "c2")
                    .is_err()
            );
            assert_eq!(fs::read_to_string(&outside_secret).unwrap(), "top-secret");
        }
    }

    #[test]
    fn revision_conflict_does_not_write_orphan_blob() {
        let store = ArtifactStore::in_memory_temp().unwrap();
        let body = "orphan-check-payload-unique-123";
        let sha = crate::repos::hex(&Sha256::digest(body.as_bytes()));
        let blob_path = store.blob_path(&sha).unwrap();

        let err = store
            .write("t1", "doc.md", body, "c1", Some(1), None)
            .unwrap_err();
        assert!(matches!(err, ArtifactError::RevisionConflict { .. }));
        assert!(!blob_path.exists(), "orphan blob must not be written on CAS conflict");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_workspace_root_is_rejected_for_export_and_import() {
        use std::os::unix::fs::symlink;
        let store = ArtifactStore::in_memory_temp().unwrap();
        store
            .write("t1", "a.md", "content", "c1", None, None)
            .unwrap();

        let real_ws = TempDir::new().unwrap();
        fs::write(real_ws.path().join("src.md"), "hello").unwrap();
        let link_parent = TempDir::new().unwrap();
        let ws_link = link_parent.path().join("ws-symlink");
        symlink(real_ws.path(), &ws_link).unwrap();

        assert!(matches!(
            store.export_to_workspace("t1", "a.md", &ws_link, "out.md"),
            Err(ArtifactError::InvalidWorkspacePath { .. })
        ));
        assert!(matches!(
            store.import_from_workspace("t1", &ws_link, "src.md", "in.md", "c1"),
            Err(ArtifactError::InvalidWorkspacePath { .. })
        ));
    }

    #[test]
    fn db_failure_cleans_up_new_blob_and_preserves_existing_blob() {
        let store = ArtifactStore::in_memory_temp().unwrap();
        store
            .write("t1", "doc.md", "existing-body", "c1", None, None)
            .unwrap();
        let existing_sha = crate::repos::hex(&Sha256::digest(b"existing-body"));
        let existing_blob = store.blob_path(&existing_sha).unwrap();

        store
            .lock_conn()
            .execute_batch(
                "CREATE TRIGGER fail_insert BEFORE INSERT ON artifact_revisions
                 BEGIN SELECT RAISE(ABORT, 'simulated db failure'); END;",
            )
            .unwrap();

        let write_body = "brand-new-write-body-fail";
        let write_sha = crate::repos::hex(&Sha256::digest(write_body.as_bytes()));
        let write_blob = store.blob_path(&write_sha).unwrap();
        assert!(store.write("t1", "new.md", write_body, "c1", None, None).is_err());
        assert!(!write_blob.exists(), "new write blob must be cleaned up on rollback");

        let patch_sha = crate::repos::hex(&Sha256::digest(b"patched-body"));
        let patch_blob = store.blob_path(&patch_sha).unwrap();
        assert!(
            store
                .patch("t1", "doc.md", "existing-body", "patched-body", "c1", None)
                .is_err()
        );
        assert!(!patch_blob.exists(), "new patch blob must be cleaned up on rollback");

        // Re-writing an already existing blob that fails DB insert must NOT delete the existing blob.
        assert!(
            store
                .write("t1", "dup.md", "existing-body", "c1", None, None)
                .is_err()
        );
        assert!(existing_blob.exists(), "pre-existing blob must never be deleted");
    }

    #[cfg(unix)]
    #[test]
    fn open_sets_private_permissions_on_dirs_db_and_sidecars() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let _store = ArtifactStore::open(dir.path()).unwrap();
        let artifacts_dir = dir.path().join("artifacts");
        let blobs_dir = artifacts_dir.join("blobs");
        let db_path = artifacts_dir.join(DB_FILENAME);
        assert_eq!(fs::metadata(&artifacts_dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&blobs_dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&db_path).unwrap().permissions().mode() & 0o777, 0o600);
        for suffix in ["-wal", "-shm"] {
            let sidecar = artifacts_dir.join(format!("{DB_FILENAME}{suffix}"));
            if sidecar.exists() {
                assert_eq!(fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777, 0o600);
            }
        }
    }
}
