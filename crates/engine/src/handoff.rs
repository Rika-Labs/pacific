use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const HANDOFF_VERSION: u32 = 1;
pub const MAX_UNTRACKED_FILE_BYTES: u64 = 5 * 1024 * 1024;
pub const MAX_BUNDLE_BYTES: usize = 64 * 1024 * 1024;

const MANIFEST_ENTRY: &str = "manifest.json";
const COMMITS_BUNDLE_ENTRY: &str = "commits.bundle";
const STAGED_PATCH_ENTRY: &str = "staged.patch";
const UNSTAGED_PATCH_ENTRY: &str = "unstaged.patch";
const UNTRACKED_TAR_ENTRY: &str = "untracked.tar";
const HARNESS_SESSION_TAR_ENTRY: &str = "harness-session.tar";

const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_OUTER_DECOMPRESSED_BYTES: u64 = (MAX_BUNDLE_BYTES as u64) * 4;
const MAX_HARNESS_SESSION_BYTES: u64 = 64 * 1024 * 1024;
const MAX_UNTRACKED_ENTRIES: usize = 10_000;
const MAX_UNTRACKED_TOTAL_BYTES: u64 = (MAX_BUNDLE_BYTES as u64) * 2;
const MAX_SESSION_SCAN_DEPTH: usize = 16;
const MAX_STDERR_BYTES: u64 = 1024 * 1024;
const MAX_JSONL_LINE_BYTES: usize = 8 * 1024 * 1024;
const GIT_COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

const PATH_FIELDS: &[&str] = &[
    "cwd",
    "root",
    "project",
    "project_root",
    "projectRoot",
    "workdir",
    "working_directory",
    "workingDirectory",
    "file_path",
    "filePath",
    "path",
    "directory",
    "dir",
];

#[derive(Debug, thiserror::Error)]
pub enum HandoffError {
    #[error("not a git repository")]
    NotAGitRepo,
    #[error("repository has an in-progress {0}")]
    RepoInProgress(String),
    #[error("handoff bundle exceeds maximum size of {MAX_BUNDLE_BYTES} bytes")]
    BundleTooLarge,
    #[error("handoff bundle SHA-256 mismatch")]
    ShaMismatch,
    #[error("unsafe archive path: {0}")]
    UnsafeArchivePath(String),
    #[error("git command failed: {0}")]
    GitFailed(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HandoffManifest {
    pub version: u32,
    pub branch: Option<String>,
    pub detached_head: bool,
    pub head_sha: String,
    pub base_sha: Option<String>,
    pub unpushed_commits: u32,
    pub changed_files: u32,
    pub skipped_files: Vec<String>,
    pub harness_session: Option<NativeSessionManifest>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NativeSessionManifest {
    pub harness: String,
    pub session_id: String,
    pub from_cwd: String,
    pub files: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct NativeSessionExportRequest {
    pub harness: String,
    pub session_id: String,
    pub from_cwd: PathBuf,
    pub claude_dir: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub struct NativeSessionRoots {
    pub claude_dir: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct BuiltHandoff {
    pub bundle_bytes: Vec<u8>,
    pub sha256_hex: String,
    pub manifest: HandoffManifest,
}

#[derive(Debug, Clone)]
pub struct AppliedHandoff {
    pub cwd: PathBuf,
    pub branch: Option<String>,
    pub created_worktree: bool,
    pub unpushed_commits: u32,
    pub changed_files: u32,
    pub skipped_files: Vec<String>,
    pub native_session_transferred: bool,
    pub native_session_id: Option<String>,
    pub manifest: HandoffManifest,
}

/// Encodes a working directory path using Claude Code's project directory naming scheme
/// (replacing every character outside `[A-Za-z0-9-]` with `-`).
pub fn encode_claude_project_dir(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Parses a JSONL transcript line by line and remaps known path fields (and `tool_use`
/// input path fields) matching `from_cwd` to `to_cwd`, without rewriting arbitrary prose.
pub fn remap_jsonl_cwd(
    raw: &str,
    from_cwd: &str,
    to_cwd: &str,
) -> Result<String, serde_json::Error> {
    let from = from_cwd.trim_end_matches(['/', '\\']);
    let to = to_cwd.trim_end_matches(['/', '\\']);
    let trailing_newline = raw.ends_with('\n');
    let mut out_lines = Vec::new();
    for line in raw.lines() {
        if line.len() > MAX_JSONL_LINE_BYTES {
            return Err(serde_json::Error::io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "jsonl line exceeds maximum allowed size",
            )));
        }
        if line.trim().is_empty() {
            out_lines.push(String::new());
            continue;
        }
        let mut value: serde_json::Value = serde_json::from_str(line)?;
        if !from.is_empty() && from != to {
            remap_json_value(&mut value, from, to, false);
        }
        out_lines.push(serde_json::to_string(&value)?);
    }
    let mut out = out_lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    Ok(out)
}

fn is_known_path_field(key: &str) -> bool {
    PATH_FIELDS.contains(&key)
}

fn remap_json_value(value: &mut serde_json::Value, from: &str, to: &str, in_path_field: bool) {
    match value {
        serde_json::Value::String(s) if in_path_field => {
            if let Some(replaced) = remap_path_string(s, from, to) {
                *s = replaced;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                remap_json_value(item, from, to, in_path_field);
            }
        }
        serde_json::Value::Object(map) => {
            let is_tool_use = map.get("type").and_then(|v| v.as_str()) == Some("tool_use");
            for (k, val) in map.iter_mut() {
                if is_known_path_field(k) {
                    remap_json_value(val, from, to, true);
                } else if is_tool_use && k == "input" {
                    // Traverse tool_use input objects to remap known path fields inside them.
                    remap_json_value(val, from, to, false);
                } else if !matches!(k.as_str(), "message" | "text" | "content" | "thinking")
                    || (is_tool_use && k == "input")
                {
                    // Recurse into structured containers (e.g. payload, message objects)
                    // while never rewriting string values unless under a known path field.
                    if matches!(val, serde_json::Value::Object(_) | serde_json::Value::Array(_)) {
                        remap_json_value(val, from, to, false);
                    }
                } else if matches!(val, serde_json::Value::Object(_) | serde_json::Value::Array(_)) {
                    // Still recurse into structured message/content arrays to reach nested tool_use blocks.
                    remap_json_value(val, from, to, false);
                }
            }
        }
        _ => {}
    }
}

fn is_path_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'
}

fn remap_path_string(s: &str, from: &str, to: &str) -> Option<String> {
    if s == from {
        return Some(to.to_owned());
    }
    if let Some(rest) = s.strip_prefix(from)
        && (rest.starts_with('/') || rest.starts_with('\\'))
    {
        return Some(format!("{to}{rest}"));
    }
    if from.len() < 2 || !s.contains(from) {
        return None;
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    let mut changed = false;
    while let Some(idx) = rest.find(from) {
        let before_ok = rest[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !is_path_word_char(c) && c != '/' && c != '\\');
        let after = &rest[idx + from.len()..];
        let after_ok = after
            .chars()
            .next()
            .is_none_or(|c| c == '/' || c == '\\' || !is_path_word_char(c));
        if before_ok && after_ok {
            out.push_str(&rest[..idx]);
            out.push_str(to);
            rest = after;
            changed = true;
        } else {
            let step = idx + from.len();
            out.push_str(&rest[..step]);
            rest = after;
        }
    }
    if changed {
        out.push_str(rest);
        Some(out)
    } else {
        None
    }
}

pub fn build_handoff_bundle(
    repo_dir: &Path,
    native_session: Option<&NativeSessionExportRequest>,
) -> Result<BuiltHandoff, HandoffError> {
    ensure_git_repo(repo_dir)?;
    ensure_no_repo_in_progress(repo_dir)?;

    let branch = git_current_branch(repo_dir)?;
    let detached_head = branch.is_none();
    let head_sha = git_stdout_trimmed(repo_dir, &["rev-parse", "HEAD"])?;

    let remote_refs = git_stdout_trimmed(
        repo_dir,
        &["for-each-ref", "--format=%(refname)", "refs/remotes"],
    )?;
    let has_remotes = !remote_refs.is_empty();
    let base_sha = compute_base_sha(repo_dir, branch.as_deref(), has_remotes)?;

    let unpushed_commits: u32 = if has_remotes {
        git_stdout_trimmed(repo_dir, &["rev-list", "--count", "HEAD", "--not", "--remotes"])?
            .parse()
            .unwrap_or(0)
    } else {
        git_stdout_trimmed(repo_dir, &["rev-list", "--count", "HEAD"])?
            .parse()
            .unwrap_or(0)
    };

    let tmp_dir = tempfile::tempdir()?;
    let commits_bundle_bytes = if unpushed_commits > 0 {
        let bundle_path = tmp_dir.path().join(COMMITS_BUNDLE_ENTRY);
        let bundle_str = bundle_path.to_string_lossy().into_owned();
        let args: Vec<&str> = if has_remotes {
            vec!["bundle", "create", &bundle_str, "HEAD", "--not", "--remotes"]
        } else {
            vec!["bundle", "create", &bundle_str, "HEAD"]
        };
        let output = git_command(repo_dir, &args)?;
        if !output.status.success() {
            return Err(HandoffError::GitFailed(format!(
                "git bundle create failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        if std::fs::metadata(&bundle_path)?.len() > MAX_BUNDLE_BYTES as u64 {
            return Err(HandoffError::BundleTooLarge);
        }
        Some(std::fs::read(&bundle_path)?)
    } else {
        None
    };

    let staged_patch = git_stdout_bytes(
        repo_dir,
        &["diff", "--no-ext-diff", "--no-textconv", "--cached", "--binary"],
    )?;
    let unstaged_patch = git_stdout_bytes(
        repo_dir,
        &["diff", "--no-ext-diff", "--no-textconv", "--binary"],
    )?;

    let mut changed_paths: BTreeSet<String> = BTreeSet::new();
    for raw in [
        git_stdout_bytes(
            repo_dir,
            &["diff", "--no-ext-diff", "--no-textconv", "--cached", "--name-only", "-z"],
        )?,
        git_stdout_bytes(
            repo_dir,
            &["diff", "--no-ext-diff", "--no-textconv", "--name-only", "-z"],
        )?,
    ] {
        for path in split_nul_utf8(&raw) {
            if !path.is_empty() {
                changed_paths.insert(path);
            }
        }
    }

    let mut skipped_files = Vec::new();
    let mut cumulative_bytes = commits_bundle_bytes.as_ref().map_or(0usize, Vec::len)
        + staged_patch.len()
        + unstaged_patch.len();
    if cumulative_bytes > MAX_BUNDLE_BYTES {
        return Err(HandoffError::BundleTooLarge);
    }

    let repo_canon = std::fs::canonicalize(repo_dir)?;
    let untracked_raw =
        git_stdout_bytes(repo_dir, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut untracked_tar_bytes = Vec::new();
    {
        let mut tar_builder = tar::Builder::new(&mut untracked_tar_bytes);
        for rel in split_nul_utf8(&untracked_raw) {
            if rel.is_empty() {
                continue;
            }
            let Ok(rel_path) = validate_relative_path(&rel) else {
                skipped_files.push(rel);
                continue;
            };
            let full_path = repo_dir.join(&rel_path);
            let meta = match std::fs::symlink_metadata(&full_path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() {
                let escapes = std::fs::canonicalize(&full_path)
                    .map_or(true, |target| !target.starts_with(&repo_canon));
                if escapes {
                    tracing::warn!(path = %rel, "handoff: skipping symlink escaping repository");
                } else {
                    tracing::warn!(path = %rel, "handoff: skipping symlink in untracked archive");
                }
                skipped_files.push(rel);
                continue;
            }
            if !meta.file_type().is_file() {
                continue;
            }
            if let Some(parent) = full_path.parent() {
                let parent_ok = std::fs::canonicalize(parent)
                    .is_ok_and(|p| p.starts_with(&repo_canon));
                if !parent_ok {
                    tracing::warn!(path = %rel, "handoff: skipping untracked file behind escaping parent symlink");
                    skipped_files.push(rel);
                    continue;
                }
            }
            let file_len = meta.len();
            if file_len > MAX_UNTRACKED_FILE_BYTES {
                skipped_files.push(rel);
                continue;
            }
            let projected = cumulative_bytes.saturating_add(file_len as usize);
            if projected > MAX_BUNDLE_BYTES {
                skipped_files.push(rel);
                continue;
            }
            let contents = match std::fs::read(&full_path) {
                Ok(b) => b,
                Err(_) => {
                    skipped_files.push(rel);
                    continue;
                }
            };
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(file_mode(&meta));
            header.set_cksum();
            tar_builder.append_data(&mut header, &rel_path, contents.as_slice())?;
            cumulative_bytes = cumulative_bytes.saturating_add(contents.len());
            changed_paths.insert(rel);
        }
        tar_builder.finish()?;
    }

    let (harness_session, harness_session_tar) = match native_session {
        Some(req) => match export_native_session(req) {
            Ok(Some((manifest, tar_bytes))) => {
                if cumulative_bytes.saturating_add(tar_bytes.len()) > MAX_BUNDLE_BYTES {
                    tracing::warn!(
                        harness = %req.harness,
                        session_id = %req.session_id,
                        bytes = tar_bytes.len(),
                        "handoff: native session archive exceeds bundle budget; omitting"
                    );
                    (None, None)
                } else {
                    (Some(manifest), Some(tar_bytes))
                }
            }
            Ok(None) => (None, None),
            Err(err) => {
                tracing::warn!(error = %err, "handoff: native session export failed; omitting");
                (None, None)
            }
        },
        None => (None, None),
    };

    let manifest = HandoffManifest {
        version: HANDOFF_VERSION,
        branch,
        detached_head,
        head_sha,
        base_sha,
        unpushed_commits,
        changed_files: changed_paths.len() as u32,
        skipped_files,
        harness_session,
    };
    let manifest_bytes = serde_json::to_vec(&manifest)?;

    let mut bundle_bytes = Vec::new();
    {
        let encoder = GzEncoder::new(&mut bundle_bytes, Compression::fast());
        let mut tar_builder = tar::Builder::new(encoder);
        append_regular_entry(&mut tar_builder, MANIFEST_ENTRY, &manifest_bytes, 0o644)?;
        if let Some(commits) = &commits_bundle_bytes {
            append_regular_entry(&mut tar_builder, COMMITS_BUNDLE_ENTRY, commits, 0o644)?;
        }
        if !staged_patch.is_empty() {
            append_regular_entry(&mut tar_builder, STAGED_PATCH_ENTRY, &staged_patch, 0o644)?;
        }
        if !unstaged_patch.is_empty() {
            append_regular_entry(
                &mut tar_builder,
                UNSTAGED_PATCH_ENTRY,
                &unstaged_patch,
                0o644,
            )?;
        }
        if !untracked_tar_bytes.is_empty() {
            append_regular_entry(
                &mut tar_builder,
                UNTRACKED_TAR_ENTRY,
                &untracked_tar_bytes,
                0o644,
            )?;
        }
        if let Some(session_tar) = &harness_session_tar {
            append_regular_entry(
                &mut tar_builder,
                HARNESS_SESSION_TAR_ENTRY,
                session_tar,
                0o644,
            )?;
        }
        let encoder = tar_builder.into_inner()?;
        encoder.finish()?;
    }

    if bundle_bytes.len() > MAX_BUNDLE_BYTES {
        return Err(HandoffError::BundleTooLarge);
    }

    let sha256_hex = sha256_lower_hex(&bundle_bytes);
    Ok(BuiltHandoff {
        bundle_bytes,
        sha256_hex,
        manifest,
    })
}

pub fn resolve_target_checkout(
    preferred_dir: &Path,
    worktrees_root: &Path,
    chat_id: &str,
    branch: Option<&str>,
) -> Result<(PathBuf, bool), HandoffError> {
    ensure_git_repo(preferred_dir)?;

    let in_progress = detect_repo_in_progress(preferred_dir)?.is_some();
    let status = git_stdout_trimmed(preferred_dir, &["status", "--porcelain"])?;
    let is_clean = status.is_empty() && !in_progress;

    let branch_held_elsewhere = match branch {
        Some(b) => branch_checked_out_in_other_worktree(preferred_dir, b)?,
        None => false,
    };

    if is_clean && !branch_held_elsewhere {
        return Ok((preferred_dir.to_path_buf(), false));
    }

    std::fs::create_dir_all(worktrees_root)?;
    let repo_name = preferred_dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(sanitize_slug)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "repo".to_owned());
    let short_id = short_chat_id(chat_id);

    let mut candidate = worktrees_root.join(format!("{repo_name}-handoff-{short_id}"));
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate = worktrees_root.join(format!("{repo_name}-handoff-{short_id}-{suffix}"));
        suffix += 1;
    }

    let cand_str = candidate.to_string_lossy().into_owned();
    let output = git_command(preferred_dir, &["worktree", "add", "--detach", &cand_str, "HEAD"])?;
    if !output.status.success() {
        return Err(HandoffError::GitFailed(format!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok((candidate, true))
}

pub fn apply_handoff_bundle(
    bundle_bytes: &[u8],
    expected_sha256: Option<&str>,
    target_dir: &Path,
    worktrees_root: &Path,
    chat_id: &str,
    session_roots: &NativeSessionRoots,
) -> Result<AppliedHandoff, HandoffError> {
    if bundle_bytes.len() > MAX_BUNDLE_BYTES {
        return Err(HandoffError::BundleTooLarge);
    }
    if let Some(expected) = expected_sha256 {
        let actual = sha256_lower_hex(bundle_bytes);
        let expected_norm = expected.trim().to_ascii_lowercase();
        if !constant_time_eq(actual.as_bytes(), expected_norm.as_bytes()) {
            return Err(HandoffError::ShaMismatch);
        }
    }

    let mut manifest_bytes: Option<Vec<u8>> = None;
    let mut commits_bundle: Option<Vec<u8>> = None;
    let mut staged_patch: Option<Vec<u8>> = None;
    let mut unstaged_patch: Option<Vec<u8>> = None;
    let mut untracked_tar_file: Option<tempfile::NamedTempFile> = None;
    let mut harness_session_tar: Option<Vec<u8>> = None;

    {
        let decoder = GzDecoder::new(bundle_bytes).take(MAX_OUTER_DECOMPRESSED_BYTES + 1);
        let mut archive = tar::Archive::new(decoder);
        let mut total_read = 0u64;
        let mut seen_entries = BTreeSet::new();
        for entry_res in archive.entries()? {
            let mut entry = entry_res?;
            let path_bytes = entry.path_bytes();
            let raw_path = std::str::from_utf8(&path_bytes)
                .map_err(|_| HandoffError::UnsafeArchivePath("<non-utf8>".to_owned()))?
                .to_owned();
            validate_relative_path(&raw_path)?;
            if !seen_entries.insert(raw_path.clone()) {
                return Err(HandoffError::UnsafeArchivePath(format!(
                    "duplicate archive entry: {raw_path}"
                )));
            }
            if !entry.header().entry_type().is_file() {
                return Err(HandoffError::UnsafeArchivePath(raw_path));
            }
            let entry_cap = match raw_path.as_str() {
                MANIFEST_ENTRY => MAX_MANIFEST_BYTES,
                COMMITS_BUNDLE_ENTRY | STAGED_PATCH_ENTRY | UNSTAGED_PATCH_ENTRY => {
                    MAX_BUNDLE_BYTES as u64
                }
                UNTRACKED_TAR_ENTRY => MAX_UNTRACKED_TOTAL_BYTES + (MAX_UNTRACKED_ENTRIES as u64 * 1024),
                HARNESS_SESSION_TAR_ENTRY => MAX_HARNESS_SESSION_BYTES + (1024 * 1024),
                _ => return Err(HandoffError::UnsafeArchivePath(raw_path)),
            };
            let size = entry.header().size()?;
            if size > entry_cap {
                return Err(HandoffError::BundleTooLarge);
            }
            total_read = total_read.saturating_add(size);
            if total_read > MAX_OUTER_DECOMPRESSED_BYTES {
                return Err(HandoffError::BundleTooLarge);
            }
            if raw_path == UNTRACKED_TAR_ENTRY {
                // Stream untracked.tar directly to disk instead of buffering in RAM.
                let mut tmp = tempfile::NamedTempFile::new()?;
                let copied = std::io::copy(
                    &mut entry.by_ref().take(entry_cap + 1),
                    tmp.as_file_mut(),
                )?;
                if copied > entry_cap {
                    return Err(HandoffError::BundleTooLarge);
                }
                use std::io::{Seek, SeekFrom};
                tmp.as_file_mut().seek(SeekFrom::Start(0))?;
                if copied > 0 {
                    untracked_tar_file = Some(tmp);
                }
            } else {
                let mut buf = Vec::new();
                entry
                    .by_ref()
                    .take(entry_cap + 1)
                    .read_to_end(&mut buf)?;
                if buf.len() as u64 > entry_cap {
                    return Err(HandoffError::BundleTooLarge);
                }
                match raw_path.as_str() {
                    MANIFEST_ENTRY => manifest_bytes = Some(buf),
                    COMMITS_BUNDLE_ENTRY => commits_bundle = Some(buf),
                    STAGED_PATCH_ENTRY => staged_patch = Some(buf),
                    UNSTAGED_PATCH_ENTRY => unstaged_patch = Some(buf),
                    HARNESS_SESSION_TAR_ENTRY => harness_session_tar = Some(buf),
                    _ => return Err(HandoffError::UnsafeArchivePath(raw_path)),
                }
            }
        }
    }

    let manifest_bytes = manifest_bytes
        .ok_or_else(|| HandoffError::UnsafeArchivePath("missing manifest.json".to_owned()))?;
    let manifest: HandoffManifest = serde_json::from_slice(&manifest_bytes)?;
    if manifest.version != HANDOFF_VERSION {
        return Err(HandoffError::GitFailed(format!(
            "unsupported handoff manifest version {}",
            manifest.version
        )));
    }
    if !is_valid_git_sha(&manifest.head_sha) {
        return Err(HandoffError::GitFailed(format!(
            "invalid manifest headSha: {}",
            manifest.head_sha
        )));
    }
    if let Some(ref b) = manifest.branch {
        validate_branch_name(b)?;
    }

    let (landing_dir, created_worktree) = resolve_target_checkout(
        target_dir,
        worktrees_root,
        chat_id,
        manifest.branch.as_deref(),
    )?;

    let orig_branch = git_current_branch(&landing_dir).ok().flatten();
    let orig_head = git_stdout_trimmed(&landing_dir, &["rev-parse", "HEAD"]).ok();
    struct ApplyRollbackGuard {
        repo_root: PathBuf,
        landing_dir: PathBuf,
        created_worktree: bool,
        orig_branch: Option<String>,
        orig_head: Option<String>,
        target_branch_name: Option<String>,
        target_branch_prev_sha: Option<String>,
        created_untracked: Vec<PathBuf>,
        created_dirs: Vec<PathBuf>,
        committed: bool,
    }
    impl Drop for ApplyRollbackGuard {
        fn drop(&mut self) {
            if self.committed {
                return;
            }
            for file in &self.created_untracked {
                let _ = std::fs::remove_file(file);
            }
            for dir in self.created_dirs.iter().rev() {
                let _ = std::fs::remove_dir(dir);
            }
            if self.created_worktree {
                let wt = self.landing_dir.to_string_lossy().into_owned();
                let _ = git_command(&self.repo_root, &["worktree", "remove", "--force", &wt]);
            } else {
                match (self.orig_branch.as_deref(), self.orig_head.as_deref()) {
                    (Some(branch), Some(head)) => {
                        let _ = git_command(&self.landing_dir, &["checkout", "--force", "-B", branch, head]);
                        let _ = git_command(&self.landing_dir, &["reset", "--hard", head]);
                    }
                    (Some(branch), None) => {
                        let _ = git_command(&self.landing_dir, &["checkout", "--force", branch]);
                    }
                    (None, Some(head)) => {
                        let _ = git_command(&self.landing_dir, &["checkout", "--force", "--detach", head]);
                        let _ = git_command(&self.landing_dir, &["reset", "--hard", head]);
                    }
                    (None, None) => {}
                }
            }
            if let Some(ref tb) = self.target_branch_name
                && self.orig_branch.as_deref() != Some(tb.as_str())
            {
                let ref_name = format!("refs/heads/{tb}");
                let git_dir = if self.created_worktree {
                    &self.repo_root
                } else {
                    &self.landing_dir
                };
                match self.target_branch_prev_sha.as_deref() {
                    Some(prev) => {
                        let _ = git_command(git_dir, &["update-ref", &ref_name, prev]);
                    }
                    None => {
                        let _ = git_command(git_dir, &["update-ref", "-d", &ref_name]);
                    }
                }
            }
        }
    }
    let mut rollback = ApplyRollbackGuard {
        repo_root: target_dir.to_path_buf(),
        landing_dir: landing_dir.clone(),
        created_worktree,
        orig_branch,
        orig_head,
        target_branch_name: None,
        target_branch_prev_sha: None,
        created_untracked: Vec::new(),
        created_dirs: Vec::new(),
        committed: false,
    };

    let tmp_dir = tempfile::tempdir()?;
    if let Some(bundle_data) = commits_bundle.as_deref().filter(|b| !b.is_empty()) {
        let bundle_path = tmp_dir.path().join(COMMITS_BUNDLE_ENTRY);
        std::fs::write(&bundle_path, bundle_data)?;
        let bundle_str = bundle_path.to_string_lossy().into_owned();
        let output = git_command(&landing_dir, &["fetch", &bundle_str, "HEAD"])?;
        if !output.status.success() {
            return Err(HandoffError::GitFailed(format!(
                "git fetch bundle failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
    }

    // If head_sha is still missing locally (e.g. source remote was ahead of target), fetch origin.
    let has_head_obj = git_command(&landing_dir, &["cat-file", "-e", &format!("{}^{{commit}}", manifest.head_sha)])
        .is_ok_and(|out| out.status.success());
    if !has_head_obj {
        let _ = git_command(&landing_dir, &["fetch", "origin"]);
    }

    let checked_out_branch = match manifest.branch.as_deref() {
        Some(target_branch) => {
            if branch_checked_out_in_other_worktree(&landing_dir, target_branch)? {
                let fallback_branch = format!("pacific/handoff-{}", short_chat_id(chat_id));
                if branch_checked_out_in_other_worktree(&landing_dir, &fallback_branch)? {
                    run_git_ok(
                        &landing_dir,
                        &["checkout", "--detach", &manifest.head_sha],
                        "git checkout --detach",
                    )?;
                    None
                } else {
                    let ref_name = format!("refs/heads/{fallback_branch}");
                    rollback.target_branch_prev_sha = git_try_rev_parse(&landing_dir, &ref_name)?;
                    rollback.target_branch_name = Some(fallback_branch.clone());
                    run_git_ok(
                        &landing_dir,
                        &["checkout", "-B", &fallback_branch, &manifest.head_sha],
                        "git checkout -B fallback",
                    )?;
                    Some(fallback_branch)
                }
            } else {
                let ref_name = format!("refs/heads/{target_branch}");
                rollback.target_branch_prev_sha = git_try_rev_parse(&landing_dir, &ref_name)?;
                rollback.target_branch_name = Some(target_branch.to_owned());
                run_git_ok(
                    &landing_dir,
                    &["checkout", "-B", target_branch, &manifest.head_sha],
                    "git checkout -B",
                )?;
                Some(target_branch.to_owned())
            }
        }
        None => {
            run_git_ok(
                &landing_dir,
                &["checkout", "--detach", &manifest.head_sha],
                "git checkout --detach",
            )?;
            None
        }
    };

    if let Some(patch) = staged_patch.as_deref().filter(|p| !p.is_empty()) {
        let patch_path = tmp_dir.path().join(STAGED_PATCH_ENTRY);
        std::fs::write(&patch_path, patch)?;
        let patch_str = patch_path.to_string_lossy().into_owned();
        run_git_ok(
            &landing_dir,
            &["apply", "--index", "--whitespace=nowarn", &patch_str],
            "git apply --index staged.patch",
        )?;
    }

    if let Some(patch) = unstaged_patch.as_deref().filter(|p| !p.is_empty()) {
        let patch_path = tmp_dir.path().join(UNSTAGED_PATCH_ENTRY);
        std::fs::write(&patch_path, patch)?;
        let patch_str = patch_path.to_string_lossy().into_owned();
        run_git_ok(
            &landing_dir,
            &["apply", "--whitespace=nowarn", &patch_str],
            "git apply unstaged.patch",
        )?;
    }

    if let Some(mut untracked_file) = untracked_tar_file {
        unpack_untracked_tar_from_reader(
            untracked_file.as_file_mut(),
            &landing_dir,
            &mut rollback.created_untracked,
            &mut rollback.created_dirs,
        )?;
    }

    let (native_session_transferred, native_session_id) = match (
        manifest.harness_session.as_ref(),
        harness_session_tar.as_deref(),
    ) {
        (Some(meta), Some(tar_bytes)) => {
            match import_native_session(meta, tar_bytes, &landing_dir, session_roots) {
                Ok(true) => (true, Some(meta.session_id.clone())),
                Ok(false) => (false, None),
                Err(err) => {
                    tracing::warn!(
                        harness = %meta.harness,
                        session_id = %meta.session_id,
                        error = %err,
                        "handoff: native session import failed; falling back to Tier B"
                    );
                    (false, None)
                }
            }
        }
        _ => (false, None),
    };

    rollback.committed = true;

    Ok(AppliedHandoff {
        cwd: landing_dir,
        branch: checked_out_branch,
        created_worktree,
        unpushed_commits: manifest.unpushed_commits,
        changed_files: manifest.changed_files,
        skipped_files: manifest.skipped_files.clone(),
        native_session_transferred,
        native_session_id,
        manifest,
    })
}

#[cfg(test)]
fn unpack_untracked_tar(tar_bytes: &[u8], landing_dir: &Path) -> Result<(), HandoffError> {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    unpack_untracked_tar_from_reader(tar_bytes, landing_dir, &mut files, &mut dirs)
}

fn ensure_parent_dirs_no_symlink(
    root: &Path,
    rel_parent: &Path,
    mut created_dirs: Option<&mut Vec<PathBuf>>,
) -> Result<(), HandoffError> {
    let mut cur = root.to_path_buf();
    for component in rel_parent.components() {
        let Component::Normal(name) = component else {
            return Err(HandoffError::UnsafeArchivePath(
                rel_parent.display().to_string(),
            ));
        };
        cur.push(name);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(HandoffError::UnsafeArchivePath(
                        rel_parent.display().to_string(),
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match std::fs::create_dir(&cur) {
                Ok(()) => {
                    if let Some(dirs) = created_dirs.as_deref_mut() {
                        dirs.push(cur.clone());
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let meta = std::fs::symlink_metadata(&cur)?;
                    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                        return Err(HandoffError::UnsafeArchivePath(
                            rel_parent.display().to_string(),
                        ));
                    }
                }
                Err(err) => return Err(err.into()),
            },
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn ensure_parent_dirs_tracked(
    landing_dir: &Path,
    parent: &Path,
    created_dirs: &mut Vec<PathBuf>,
) -> Result<(), HandoffError> {
    let rel_parent = parent
        .strip_prefix(landing_dir)
        .map_err(|_| HandoffError::UnsafeArchivePath(parent.display().to_string()))?;
    ensure_parent_dirs_no_symlink(landing_dir, rel_parent, Some(created_dirs))
}

fn unpack_untracked_tar_from_reader<R: Read>(
    reader: R,
    landing_dir: &Path,
    created_files: &mut Vec<PathBuf>,
    created_dirs: &mut Vec<PathBuf>,
) -> Result<(), HandoffError> {
    let landing_canon = std::fs::canonicalize(landing_dir)?;
    let mut archive = tar::Archive::new(reader);
    let mut entry_count = 0usize;
    let mut total_written = 0u64;
    for entry_res in archive.entries()? {
        entry_count += 1;
        if entry_count > MAX_UNTRACKED_ENTRIES {
            return Err(HandoffError::BundleTooLarge);
        }
        let mut entry = entry_res?;
        let path_bytes = entry.path_bytes();
        let raw_path = std::str::from_utf8(&path_bytes)
            .map_err(|_| HandoffError::UnsafeArchivePath("<non-utf8>".to_owned()))?
            .to_owned();
        let rel_path = validate_relative_path(&raw_path)?;
        if !entry.header().entry_type().is_file() {
            return Err(HandoffError::UnsafeArchivePath(raw_path));
        }
        let declared_size = entry.header().size()?;
        if declared_size > MAX_UNTRACKED_FILE_BYTES {
            return Err(HandoffError::BundleTooLarge);
        }
        let dest = landing_dir.join(&rel_path);
        let parent = dest
            .parent()
            .ok_or_else(|| HandoffError::UnsafeArchivePath(raw_path.clone()))?;
        ensure_parent_dirs_tracked(landing_dir, parent, created_dirs)?;
        let parent_canon = std::fs::canonicalize(parent)?;
        if !parent_canon.starts_with(&landing_canon) {
            return Err(HandoffError::UnsafeArchivePath(raw_path));
        }
        let existed = match std::fs::symlink_metadata(&dest) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(HandoffError::UnsafeArchivePath(raw_path));
                }
                true
            }
            Err(_) => false,
        };
        let raw_mode = entry.header().mode().unwrap_or(0o644) & 0o777;
        // Never allow group/world-writable or suid/sgid bits.
        let safe_mode = if raw_mode & 0o111 != 0 { 0o755 } else { 0o644 };
        let mut open_opts = std::fs::OpenOptions::new();
        open_opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open_opts.mode(safe_mode).custom_flags(libc::O_NOFOLLOW);
        }
        let mut out_file = open_opts.open(&dest)?;
        if !existed {
            created_files.push(dest.clone());
        }
        let written = std::io::copy(&mut entry.by_ref().take(MAX_UNTRACKED_FILE_BYTES + 1), &mut out_file)?;
        if written > MAX_UNTRACKED_FILE_BYTES {
            drop(out_file);
            let _ = std::fs::remove_file(&dest);
            return Err(HandoffError::BundleTooLarge);
        }
        total_written = total_written.saturating_add(written);
        if total_written > MAX_UNTRACKED_TOTAL_BYTES {
            drop(out_file);
            let _ = std::fs::remove_file(&dest);
            return Err(HandoffError::BundleTooLarge);
        }
        set_file_mode(&dest, safe_mode);
    }
    Ok(())
}

fn export_native_session(
    req: &NativeSessionExportRequest,
) -> Result<Option<(NativeSessionManifest, Vec<u8>)>, HandoffError> {
    if !is_safe_session_id(&req.session_id) {
        return Ok(None);
    }
    match req.harness.as_str() {
        "claude-code" => export_claude_session(req),
        "codex" => export_codex_session(req),
        _ => Ok(None),
    }
}

fn export_claude_session(
    req: &NativeSessionExportRequest,
) -> Result<Option<(NativeSessionManifest, Vec<u8>)>, HandoffError> {
    let Some(claude_dir) = resolve_claude_dir(req.claude_dir.as_deref()) else {
        return Ok(None);
    };
    let projects_dir = claude_dir.join("projects");
    if !projects_dir.is_dir() {
        return Ok(None);
    }
    let encoded = encode_claude_project_dir(&req.from_cwd);
    let session_filename = format!("{}.jsonl", req.session_id);
    let direct_project = projects_dir.join(&encoded);
    let project_dir = if direct_project.join(&session_filename).is_file() {
        direct_project
    } else {
        let mut found = None;
        for entry in std::fs::read_dir(&projects_dir)? {
            let entry = entry?;
            let p = entry.path();
            if p.is_dir() && p.join(&session_filename).is_file() {
                found = Some(p);
                break;
            }
        }
        let Some(p) = found else {
            return Ok(None);
        };
        p
    };

    let main_file = project_dir.join(&session_filename);
    let main_meta = std::fs::symlink_metadata(&main_file)?;
    if !main_meta.file_type().is_file() {
        return Ok(None);
    }
    let mut total_bytes = main_meta.len();
    if total_bytes > MAX_HARNESS_SESSION_BYTES {
        return Err(HandoffError::BundleTooLarge);
    }
    let mut files = vec![(session_filename.clone(), std::fs::read(&main_file)?)];

    let sidecar_dir = project_dir.join(&req.session_id);
    if let Ok(sidecar_meta) = std::fs::symlink_metadata(&sidecar_dir)
        && sidecar_meta.file_type().is_dir()
    {
        let mut entry_count = 0usize;
        collect_files_recursive(
            &project_dir,
            &sidecar_dir,
            0,
            &mut entry_count,
            &mut total_bytes,
            &mut files,
        )?;
    }

    let mut file_names = Vec::with_capacity(files.len());
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        for (rel, data) in &files {
            append_regular_entry(&mut builder, rel, data, 0o600)?;
            file_names.push(rel.clone());
        }
        builder.finish()?;
    }

    Ok(Some((
        NativeSessionManifest {
            harness: "claude-code".to_owned(),
            session_id: req.session_id.clone(),
            from_cwd: req.from_cwd.to_string_lossy().into_owned(),
            files: file_names,
        },
        tar_bytes,
    )))
}

fn export_codex_session(
    req: &NativeSessionExportRequest,
) -> Result<Option<(NativeSessionManifest, Vec<u8>)>, HandoffError> {
    let Some(codex_home) = resolve_codex_home(req.codex_home.as_deref()) else {
        return Ok(None);
    };
    let sessions_dir = codex_home.join("sessions");
    if !sessions_dir.is_dir() {
        return Ok(None);
    }

    let mut matches = Vec::new();
    let mut total_bytes = 0u64;
    let mut entry_count = 0usize;
    collect_matching_codex_files(
        &sessions_dir,
        &sessions_dir,
        &req.session_id,
        0,
        &mut entry_count,
        &mut total_bytes,
        &mut matches,
    )?;
    if matches.is_empty() {
        return Ok(None);
    }

    let mut file_names = Vec::with_capacity(matches.len());
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        for (rel, data) in &matches {
            append_regular_entry(&mut builder, rel, data, 0o600)?;
            file_names.push(rel.clone());
        }
        builder.finish()?;
    }

    Ok(Some((
        NativeSessionManifest {
            harness: "codex".to_owned(),
            session_id: req.session_id.clone(),
            from_cwd: req.from_cwd.to_string_lossy().into_owned(),
            files: file_names,
        },
        tar_bytes,
    )))
}

fn import_native_session(
    meta: &NativeSessionManifest,
    tar_bytes: &[u8],
    landing_dir: &Path,
    session_roots: &NativeSessionRoots,
) -> Result<bool, HandoffError> {
    if !is_safe_session_id(&meta.session_id) {
        return Err(HandoffError::UnsafeArchivePath(meta.session_id.clone()));
    }
    let dest_root = match meta.harness.as_str() {
        "claude-code" => {
            let Some(claude_dir) = resolve_claude_dir(session_roots.claude_dir.as_deref()) else {
                return Ok(false);
            };
            claude_dir
                .join("projects")
                .join(encode_claude_project_dir(landing_dir))
        }
        "codex" => {
            let Some(codex_home) = resolve_codex_home(session_roots.codex_home.as_deref()) else {
                return Ok(false);
            };
            codex_home.join("sessions")
        }
        _ => return Ok(false),
    };

    let to_cwd = landing_dir.to_string_lossy();
    let mut staged: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut total = 0u64;
    let mut archive = tar::Archive::new(tar_bytes);
    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let path_bytes = entry.path_bytes();
        let raw_path = std::str::from_utf8(&path_bytes)
            .map_err(|_| HandoffError::UnsafeArchivePath("<non-utf8>".to_owned()))?
            .to_owned();
        let rel_path = validate_relative_path(&raw_path)?;
        if !is_allowed_native_session_path(&meta.harness, &meta.session_id, &rel_path) {
            return Err(HandoffError::UnsafeArchivePath(raw_path));
        }
        if !entry.header().entry_type().is_file() {
            return Err(HandoffError::UnsafeArchivePath(raw_path));
        }
        let size = entry.header().size()?;
        total = total.saturating_add(size);
        if total > MAX_HARNESS_SESSION_BYTES {
            return Err(HandoffError::BundleTooLarge);
        }
        let mut data = Vec::new();
        entry
            .by_ref()
            .take(MAX_HARNESS_SESSION_BYTES + 1)
            .read_to_end(&mut data)?;
        if data.len() as u64 > MAX_HARNESS_SESSION_BYTES {
            return Err(HandoffError::BundleTooLarge);
        }
        if rel_path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
            let raw_text = std::str::from_utf8(&data).map_err(|err| {
                HandoffError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
            })?;
            let remapped = remap_jsonl_cwd(raw_text, &meta.from_cwd, &to_cwd)?;
            staged.push((rel_path, remapped.into_bytes()));
        } else {
            staged.push((rel_path, data));
        }
    }

    if staged.is_empty() {
        return Ok(false);
    }

    std::fs::create_dir_all(&dest_root)?;
    let root_canon = std::fs::canonicalize(&dest_root)?;
    for (rel_path, data) in staged {
        let dest = dest_root.join(&rel_path);
        let rel_parent = rel_path.parent().unwrap_or_else(|| Path::new(""));
        ensure_parent_dirs_no_symlink(&dest_root, rel_parent, None)?;
        let parent = dest
            .parent()
            .ok_or_else(|| HandoffError::UnsafeArchivePath(rel_path.display().to_string()))?;
        let parent_canon = std::fs::canonicalize(parent)?;
        if !parent_canon.starts_with(&root_canon) {
            return Err(HandoffError::UnsafeArchivePath(
                rel_path.display().to_string(),
            ));
        }
        if let Ok(existing_meta) = std::fs::symlink_metadata(&dest)
            && existing_meta.file_type().is_symlink()
        {
            return Err(HandoffError::UnsafeArchivePath(
                rel_path.display().to_string(),
            ));
        }
        let mut open_opts = std::fs::OpenOptions::new();
        open_opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open_opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut out_file = open_opts.open(&dest)?;
        out_file.write_all(&data)?;
        set_file_mode(&dest, 0o600);
    }
    Ok(true)
}

fn is_codex_session_filename(name: &str, session_id: &str) -> bool {
    let exact = format!("{session_id}.jsonl");
    let suffixed = format!("-{session_id}.jsonl");
    name == exact || name.ends_with(&suffixed)
}

fn is_allowed_native_session_path(harness: &str, session_id: &str, rel_path: &Path) -> bool {
    match harness {
        "claude-code" => {
            let main_file = format!("{session_id}.jsonl");
            if rel_path == Path::new(&main_file) {
                return true;
            }
            matches!(
                rel_path.components().next(),
                Some(Component::Normal(first)) if first == std::ffi::OsStr::new(session_id)
            )
        }
        "codex" => rel_path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| is_codex_session_filename(name, session_id)),
        _ => false,
    }
}

fn collect_matching_codex_files(
    base: &Path,
    dir: &Path,
    session_id: &str,
    depth: usize,
    entry_count: &mut usize,
    total_bytes: &mut u64,
    out: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), HandoffError> {
    if depth > MAX_SESSION_SCAN_DEPTH {
        return Err(HandoffError::BundleTooLarge);
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        *entry_count = entry_count.saturating_add(1);
        if *entry_count > MAX_UNTRACKED_ENTRIES {
            return Err(HandoffError::BundleTooLarge);
        }
        entries.push(entry?);
    }
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            collect_matching_codex_files(
                base,
                &path,
                session_id,
                depth + 1,
                entry_count,
                total_bytes,
                out,
            )?;
        } else if meta.file_type().is_file() {
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !is_codex_session_filename(name, session_id) {
                continue;
            }
            *total_bytes = total_bytes.saturating_add(meta.len());
            if *total_bytes > MAX_HARNESS_SESSION_BYTES {
                return Err(HandoffError::BundleTooLarge);
            }
            let rel = path
                .strip_prefix(base)
                .map_err(|_| HandoffError::UnsafeArchivePath(path.display().to_string()))?;
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel_str, std::fs::read(&path)?));
        }
    }
    Ok(())
}

fn collect_files_recursive(
    base: &Path,
    dir: &Path,
    depth: usize,
    entry_count: &mut usize,
    total_bytes: &mut u64,
    out: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), HandoffError> {
    if depth > MAX_SESSION_SCAN_DEPTH {
        return Err(HandoffError::BundleTooLarge);
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        *entry_count = entry_count.saturating_add(1);
        if *entry_count > MAX_UNTRACKED_ENTRIES {
            return Err(HandoffError::BundleTooLarge);
        }
        entries.push(entry?);
    }
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            collect_files_recursive(base, &path, depth + 1, entry_count, total_bytes, out)?;
        } else if meta.file_type().is_file() {
            *total_bytes = total_bytes.saturating_add(meta.len());
            if *total_bytes > MAX_HARNESS_SESSION_BYTES {
                return Err(HandoffError::BundleTooLarge);
            }
            let rel = path
                .strip_prefix(base)
                .map_err(|_| HandoffError::UnsafeArchivePath(path.display().to_string()))?;
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel_str, std::fs::read(&path)?));
        }
    }
    Ok(())
}

fn resolve_claude_dir(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()).map(PathBuf::from))
        .or_else(|| home_dir_opt().map(|h| h.join(".claude")))
}

fn resolve_codex_home(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()).map(PathBuf::from))
        .or_else(|| home_dir_opt().map(|h| h.join(".codex")))
}

fn home_dir_opt() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn is_safe_session_id(session_id: &str) -> bool {
    (8..=128).contains(&session_id.len())
        && session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_git_sha(sha: &str) -> bool {
    (sha.len() == 40 || sha.len() == 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn validate_branch_name(branch: &str) -> Result<(), HandoffError> {
    if branch.is_empty() || branch.starts_with('-') || branch.contains('\0') {
        return Err(HandoffError::GitFailed(format!(
            "invalid branch name: {branch}"
        )));
    }
    let output = Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "diff.external=",
            "check-ref-format",
            "--branch",
            branch,
        ])
        .output()?;
    if !output.status.success() {
        return Err(HandoffError::GitFailed(format!(
            "invalid branch name: {branch}"
        )));
    }
    Ok(())
}

fn validate_relative_path(raw: &str) -> Result<PathBuf, HandoffError> {
    if raw.is_empty()
        || raw.contains('\0')
        || raw.starts_with('/')
        || raw.starts_with('\\')
        || raw.contains('\\')
    {
        return Err(HandoffError::UnsafeArchivePath(raw.to_owned()));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(HandoffError::UnsafeArchivePath(raw.to_owned()));
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let s = part
                    .to_str()
                    .ok_or_else(|| HandoffError::UnsafeArchivePath(raw.to_owned()))?;
                if s.eq_ignore_ascii_case(".git") || s.eq_ignore_ascii_case(".gitmodules") {
                    return Err(HandoffError::UnsafeArchivePath(raw.to_owned()));
                }
                clean.push(part);
            }
            Component::CurDir => continue,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(HandoffError::UnsafeArchivePath(raw.to_owned()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(HandoffError::UnsafeArchivePath(raw.to_owned()));
    }
    Ok(clean)
}

fn append_regular_entry<W: Write>(
    builder: &mut tar::Builder<W>,
    path: &str,
    data: &[u8],
    mode: u32,
) -> Result<(), HandoffError> {
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(mode);
    header.set_cksum();
    builder.append_data(&mut header, path, data)?;
    Ok(())
}

fn ensure_git_repo(repo_dir: &Path) -> Result<(), HandoffError> {
    if !repo_dir.is_dir() {
        return Err(HandoffError::NotAGitRepo);
    }
    let output = git_command(repo_dir, &["rev-parse", "--is-inside-work-tree"])
        .map_err(|_| HandoffError::NotAGitRepo)?;
    if !output.status.success() || String::from_utf8_lossy(&output.stdout).trim() != "true" {
        return Err(HandoffError::NotAGitRepo);
    }
    Ok(())
}

fn detect_repo_in_progress(repo_dir: &Path) -> Result<Option<&'static str>, HandoffError> {
    for (marker, label) in [
        ("MERGE_HEAD", "merge"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
    ] {
        let rel_or_abs = git_stdout_trimmed(repo_dir, &["rev-parse", "--git-path", marker])?;
        let path = PathBuf::from(rel_or_abs);
        let full = if path.is_absolute() {
            path
        } else {
            repo_dir.join(path)
        };
        if full.exists() {
            return Ok(Some(label));
        }
    }
    Ok(None)
}

fn ensure_no_repo_in_progress(repo_dir: &Path) -> Result<(), HandoffError> {
    if let Some(op) = detect_repo_in_progress(repo_dir)? {
        return Err(HandoffError::RepoInProgress(op.to_owned()));
    }
    Ok(())
}

fn git_current_branch(repo_dir: &Path) -> Result<Option<String>, HandoffError> {
    let output = git_command(repo_dir, &["symbolic-ref", "--short", "-q", "HEAD"])?;
    if output.status.success() {
        let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if name.is_empty() {
            Ok(None)
        } else {
            Ok(Some(name))
        }
    } else if output.status.code() == Some(1) {
        Ok(None)
    } else {
        Err(HandoffError::GitFailed(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }
}

fn compute_base_sha(
    repo_dir: &Path,
    branch: Option<&str>,
    has_remotes: bool,
) -> Result<Option<String>, HandoffError> {
    if !has_remotes {
        return Ok(None);
    }
    if let Some(sha) = git_try_rev_parse(repo_dir, "@{upstream}")? {
        return Ok(git_try_merge_base(repo_dir, "HEAD", &sha)?.or(Some(sha)));
    }
    if let Some(b) = branch {
        let origin_ref = format!("refs/remotes/origin/{b}");
        if let Some(sha) = git_try_rev_parse(repo_dir, &origin_ref)? {
            return Ok(git_try_merge_base(repo_dir, "HEAD", &sha)?.or(Some(sha)));
        }
    }
    if let Some(sha) = git_try_rev_parse(repo_dir, "refs/remotes/origin/HEAD")? {
        return Ok(git_try_merge_base(repo_dir, "HEAD", &sha)?.or(Some(sha)));
    }
    let output = git_command(
        repo_dir,
        &["rev-list", "--boundary", "HEAD", "--not", "--remotes"],
    )?;
    if output.status.success() {
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Some(sha) = line.strip_prefix('-')
                && !sha.is_empty()
            {
                return Ok(Some(sha.to_owned()));
            }
        }
    }
    Ok(None)
}

fn git_try_rev_parse(repo_dir: &Path, rev: &str) -> Result<Option<String>, HandoffError> {
    let output = git_command(repo_dir, &["rev-parse", "--verify", "-q", rev])?;
    if output.status.success() {
        let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        Ok((!sha.is_empty()).then_some(sha))
    } else {
        Ok(None)
    }
}

fn git_try_merge_base(
    repo_dir: &Path,
    a: &str,
    b: &str,
) -> Result<Option<String>, HandoffError> {
    let output = git_command(repo_dir, &["merge-base", a, b])?;
    if output.status.success() {
        let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        Ok((!sha.is_empty()).then_some(sha))
    } else {
        Ok(None)
    }
}

fn branch_checked_out_in_other_worktree(
    repo_dir: &Path,
    branch: &str,
) -> Result<bool, HandoffError> {
    let current_canon = std::fs::canonicalize(repo_dir)?;
    let target_ref = format!("refs/heads/{branch}");
    let output = git_stdout_bytes(repo_dir, &["worktree", "list", "--porcelain"])?;
    let text = String::from_utf8_lossy(&output);

    let mut cur_path: Option<PathBuf> = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            cur_path = Some(PathBuf::from(p));
        } else if let Some(b) = line.strip_prefix("branch ") {
            if b == target_ref
                && let Some(wt_path) = cur_path.as_deref()
            {
                let same = std::fs::canonicalize(wt_path)
                    .is_ok_and(|c| c == current_canon);
                if !same {
                    return Ok(true);
                }
            }
        } else if line.is_empty() {
            cur_path = None;
        }
    }
    Ok(false)
}

fn git_command(repo_dir: &Path, args: &[&str]) -> Result<std::process::Output, HandoffError> {
    let mut child = Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "diff.external=",
        ])
        .arg("-C")
        .arg(repo_dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let out_cap = (MAX_BUNDLE_BYTES as u64) + 1;
    let err_cap = MAX_STDERR_BYTES + 1;
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stdout_pipe {
            let _ = r.take(out_cap).read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stderr_pipe {
            let _ = r.take(err_cap).read_to_end(&mut buf);
        }
        buf
    });
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= GIT_COMMAND_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(HandoffError::GitFailed(format!(
                "git {} timed out after {}s",
                args.join(" "),
                GIT_COMMAND_TIMEOUT.as_secs()
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let stdout = out_handle.join().unwrap_or_default();
    if stdout.len() > MAX_BUNDLE_BYTES {
        return Err(HandoffError::BundleTooLarge);
    }
    let stderr = err_handle.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

fn git_stdout_bytes(repo_dir: &Path, args: &[&str]) -> Result<Vec<u8>, HandoffError> {
    let output = git_command(repo_dir, args)?;
    if !output.status.success() {
        return Err(HandoffError::GitFailed(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

fn git_stdout_trimmed(repo_dir: &Path, args: &[&str]) -> Result<String, HandoffError> {
    let bytes = git_stdout_bytes(repo_dir, args)?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
}

fn run_git_ok(repo_dir: &Path, args: &[&str], label: &str) -> Result<(), HandoffError> {
    let output = git_command(repo_dir, args)?;
    if !output.status.success() {
        return Err(HandoffError::GitFailed(format!(
            "{label} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

fn split_nul_utf8(raw: &[u8]) -> Vec<String> {
    raw.split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

fn sha256_lower_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn sanitize_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn short_chat_id(chat_id: &str) -> String {
    let cleaned: String = chat_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(8)
        .collect();
    if cleaned.is_empty() {
        "handoff".to_owned()
    } else {
        cleaned
    }
}

#[cfg(unix)]
fn file_mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o777
}

#[cfg(not(unix))]
fn file_mode(_meta: &std::fs::Metadata) -> u32 {
    0o644
}

#[cfg(unix)]
fn set_file_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn set_file_mode(_path: &Path, _mode: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed:\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn init_origin_and_clones() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin.git");
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "--bare", "-b", "main"]);

        git(tmp.path(), &["clone", origin.to_str().unwrap(), src.to_str().unwrap()]);
        git(&src, &["config", "user.name", "Alice"]);
        git(&src, &["config", "user.email", "alice@example.com"]);
        git(&src, &["checkout", "-b", "main"]);
        std::fs::write(src.join(".gitignore"), ".env\ntarget/\nnode_modules/\n").unwrap();
        std::fs::write(src.join("tracked.txt"), "base line 1\nbase line 2\n").unwrap();
        std::fs::write(src.join("unstaged.txt"), "orig\n").unwrap();
        std::fs::write(src.join("bin.dat"), [0u8, 1, 2, 3, 255, 254]).unwrap();
        git(&src, &["add", "."]);
        git(&src, &["commit", "-m", "initial"]);
        git(&src, &["push", "-u", "origin", "main"]);

        git(tmp.path(), &["clone", origin.to_str().unwrap(), dst.to_str().unwrap()]);
        git(&dst, &["config", "user.name", "Bob"]);
        git(&dst, &["config", "user.email", "bob@example.com"]);
        (tmp, origin, src, dst)
    }

    fn build_custom_outer_bundle(entries: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut raw = Vec::new();
        {
            let encoder = GzEncoder::new(&mut raw, Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            for (name, etype, data) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(*etype);
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_path(name).unwrap_or_else(|_| {
                    let bytes = name.as_bytes();
                    let h = header.as_old_mut();
                    let n = bytes.len().min(h.name.len());
                    h.name[..n].copy_from_slice(&bytes[..n]);
                });
                header.set_cksum();
                if *etype == tar::EntryType::Regular {
                    builder.append(&header, *data).unwrap();
                } else {
                    builder.append(&header, std::io::empty()).unwrap();
                }
            }
            let encoder = builder.into_inner().unwrap();
            encoder.finish().unwrap();
        }
        raw
    }

    #[test]
    fn full_real_git_round_trip_preserves_commits_staged_unstaged_binary_untracked_and_ignores_env() {
        let (tmp, origin, src, dst) = init_origin_and_clones();
        let origin_main_before = git(&origin, &["rev-parse", "refs/heads/main"]);

        // Create feature branch with 2 unpushed commits (never pushed to origin!)
        git(&src, &["checkout", "-b", "feat/handoff"]);
        std::fs::write(src.join("commit1.txt"), "one\n").unwrap();
        git(&src, &["add", "commit1.txt"]);
        git(&src, &["commit", "-m", "commit 1"]);
        std::fs::write(src.join("commit2.txt"), "two\n").unwrap();
        git(&src, &["add", "commit2.txt"]);
        git(&src, &["commit", "-m", "commit 2"]);
        let expected_head = git(&src, &["rev-parse", "HEAD"]);

        // Staged changes (including binary diff!)
        std::fs::write(src.join("tracked.txt"), "staged line 1\nbase line 2\n").unwrap();
        std::fs::write(src.join("bin.dat"), [10u8, 20, 30, 0, 255, 99, 88]).unwrap();
        git(&src, &["add", "tracked.txt", "bin.dat"]);

        // Unstaged change (including on a file that ALSO has a staged change!)
        std::fs::write(src.join("tracked.txt"), "staged line 1\nunstaged line 2\n").unwrap();
        std::fs::write(src.join("unstaged.txt"), "dirty unstaged\n").unwrap();

        // Untracked file + ignored files that MUST be excluded
        std::fs::write(src.join("new_note.txt"), "hello handoff\n").unwrap();
        std::fs::write(src.join(".env"), "SECRET_KEY=do_not_bundle\n").unwrap();
        std::fs::create_dir_all(src.join("node_modules/pkg")).unwrap();
        std::fs::write(src.join("node_modules/pkg/index.js"), "ignored").unwrap();
        std::fs::create_dir_all(src.join("target/debug")).unwrap();
        std::fs::write(src.join("target/debug/bin"), "ignored").unwrap();

        let built = build_handoff_bundle(&src, None).expect("build bundle");
        assert_eq!(built.manifest.version, HANDOFF_VERSION);
        assert_eq!(built.manifest.branch.as_deref(), Some("feat/handoff"));
        assert!(!built.manifest.detached_head);
        assert_eq!(built.manifest.head_sha, expected_head);
        assert_eq!(built.manifest.unpushed_commits, 2);
        assert_eq!(built.manifest.changed_files, 4); // tracked.txt, bin.dat, unstaged.txt, new_note.txt
        assert!(built.manifest.skipped_files.is_empty());

        // Verify origin was NEVER pushed to!
        assert_eq!(git(&origin, &["rev-parse", "refs/heads/main"]), origin_main_before);
        let refs = git(&origin, &["for-each-ref"]);
        assert!(!refs.contains("feat/handoff"), "origin must not contain feat/handoff: {refs}");

        let worktrees = tmp.path().join("worktrees");
        let applied = apply_handoff_bundle(
            &built.bundle_bytes,
            Some(&built.sha256_hex),
            &dst,
            &worktrees,
            "chat-12345678-abcd",
            &NativeSessionRoots::default(),
        )
        .expect("apply bundle");

        assert!(!applied.created_worktree);
        assert_eq!(applied.cwd, dst);
        assert_eq!(applied.branch.as_deref(), Some("feat/handoff"));
        assert_eq!(applied.unpushed_commits, 2);
        assert_eq!(applied.changed_files, 4);
        assert!(!applied.native_session_transferred);
        assert_eq!(git(&dst, &["rev-parse", "HEAD"]), expected_head);
        assert_eq!(git(&dst, &["symbolic-ref", "--short", "HEAD"]), "feat/handoff");

        // Unpushed commits present
        assert_eq!(std::fs::read_to_string(dst.join("commit1.txt")).unwrap(), "one\n");
        assert_eq!(std::fs::read_to_string(dst.join("commit2.txt")).unwrap(), "two\n");

        // Staged changes stayed staged!
        let staged_names = git(&dst, &["diff", "--cached", "--name-only"]);
        assert!(staged_names.contains("tracked.txt"));
        assert!(staged_names.contains("bin.dat"));
        assert!(!staged_names.contains("unstaged.txt"));
        assert_eq!(
            git(&dst, &["show", ":tracked.txt"]),
            "staged line 1\nbase line 2"
        );
        assert_eq!(
            std::fs::read(dst.join("bin.dat")).unwrap(),
            vec![10u8, 20, 30, 0, 255, 99, 88]
        );

        // Unstaged changes stayed unstaged!
        let unstaged_names = git(&dst, &["diff", "--name-only"]);
        assert!(unstaged_names.contains("tracked.txt"));
        assert!(unstaged_names.contains("unstaged.txt"));
        assert_eq!(
            std::fs::read_to_string(dst.join("tracked.txt")).unwrap(),
            "staged line 1\nunstaged line 2\n"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("unstaged.txt")).unwrap(),
            "dirty unstaged\n"
        );

        // Untracked file transferred; gitignored files excluded!
        assert_eq!(
            std::fs::read_to_string(dst.join("new_note.txt")).unwrap(),
            "hello handoff\n"
        );
        assert!(!dst.join(".env").exists());
        assert!(!dst.join("node_modules").exists());
        assert!(!dst.join("target").exists());
    }

    #[test]
    fn brand_new_repo_without_remote_bundles_all_commits() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        git(&src, &["init", "-b", "main"]);
        git(&src, &["config", "user.name", "Alice"]);
        git(&src, &["config", "user.email", "alice@example.com"]);
        std::fs::write(src.join("a.txt"), "alpha\n").unwrap();
        git(&src, &["add", "."]);
        git(&src, &["commit", "-m", "root"]);
        let head = git(&src, &["rev-parse", "HEAD"]);

        git(&dst, &["init", "-b", "main"]);
        git(&dst, &["config", "user.name", "Bob"]);
        git(&dst, &["config", "user.email", "bob@example.com"]);

        let built = build_handoff_bundle(&src, None).expect("build");
        assert_eq!(built.manifest.unpushed_commits, 1);
        assert_eq!(built.manifest.base_sha, None);

        let applied = apply_handoff_bundle(
            &built.bundle_bytes,
            Some(&built.sha256_hex),
            &dst,
            &tmp.path().join("wts"),
            "chat-local",
            &NativeSessionRoots::default(),
        )
        .expect("apply");
        assert_eq!(git(&applied.cwd, &["rev-parse", "HEAD"]), head);
        assert_eq!(std::fs::read_to_string(applied.cwd.join("a.txt")).unwrap(), "alpha\n");
    }

    #[test]
    fn oversized_untracked_file_is_skipped_and_reported() {
        let (_tmp, _origin, src, _dst) = init_origin_and_clones();
        let big_bytes = vec![b'x'; (MAX_UNTRACKED_FILE_BYTES as usize) + 1024];
        std::fs::write(src.join("huge.bin"), big_bytes).unwrap();
        std::fs::write(src.join("small.txt"), "ok\n").unwrap();

        let built = build_handoff_bundle(&src, None).expect("build");
        assert_eq!(built.manifest.skipped_files, vec!["huge.bin".to_owned()]);
        assert_eq!(built.manifest.changed_files, 1);
    }

    #[test]
    fn refuses_mid_merge_mid_rebase_and_mid_cherry_pick() {
        let (_tmp, _origin, src, _dst) = init_origin_and_clones();
        let git_dir = PathBuf::from(git(&src, &["rev-parse", "--git-dir"]));
        let git_dir = if git_dir.is_absolute() {
            git_dir
        } else {
            src.join(git_dir)
        };

        // Not a git repo
        let empty = tempfile::tempdir().unwrap();
        assert!(matches!(
            build_handoff_bundle(empty.path(), None),
            Err(HandoffError::NotAGitRepo)
        ));

        // MERGE_HEAD
        std::fs::write(git_dir.join("MERGE_HEAD"), "deadbeef\n").unwrap();
        assert!(matches!(
            build_handoff_bundle(&src, None),
            Err(HandoffError::RepoInProgress(ref s)) if s == "merge"
        ));
        std::fs::remove_file(git_dir.join("MERGE_HEAD")).unwrap();

        // rebase-merge
        std::fs::create_dir_all(git_dir.join("rebase-merge")).unwrap();
        assert!(matches!(
            build_handoff_bundle(&src, None),
            Err(HandoffError::RepoInProgress(ref s)) if s == "rebase"
        ));
        std::fs::remove_dir_all(git_dir.join("rebase-merge")).unwrap();

        // rebase-apply
        std::fs::create_dir_all(git_dir.join("rebase-apply")).unwrap();
        assert!(matches!(
            build_handoff_bundle(&src, None),
            Err(HandoffError::RepoInProgress(ref s)) if s == "rebase"
        ));
        std::fs::remove_dir_all(git_dir.join("rebase-apply")).unwrap();

        // CHERRY_PICK_HEAD
        std::fs::write(git_dir.join("CHERRY_PICK_HEAD"), "deadbeef\n").unwrap();
        assert!(matches!(
            build_handoff_bundle(&src, None),
            Err(HandoffError::RepoInProgress(ref s)) if s == "cherry-pick"
        ));
        std::fs::remove_file(git_dir.join("CHERRY_PICK_HEAD")).unwrap();
    }

    #[test]
    fn dirty_target_checkout_spawns_sibling_worktree_without_clobbering() {
        let (tmp, _origin, src, dst) = init_origin_and_clones();
        std::fs::write(src.join("from_src.txt"), "incoming\n").unwrap();
        git(&src, &["add", "from_src.txt"]);
        git(&src, &["commit", "-m", "incoming commit"]);

        // Make target dirty!
        std::fs::write(dst.join("unstaged.txt"), "LOCAL DIRTY WORK\n").unwrap();
        std::fs::write(dst.join("local_only.txt"), "DO NOT TOUCH\n").unwrap();

        let built = build_handoff_bundle(&src, None).expect("build");
        let worktrees = tmp.path().join("worktrees");
        let applied = apply_handoff_bundle(
            &built.bundle_bytes,
            Some(&built.sha256_hex),
            &dst,
            &worktrees,
            "chat-dirty-9999",
            &NativeSessionRoots::default(),
        )
        .expect("apply");

        assert!(applied.created_worktree);
        assert_ne!(applied.cwd, dst);
        assert!(applied.cwd.starts_with(&worktrees));
        assert_eq!(
            std::fs::read_to_string(applied.cwd.join("from_src.txt")).unwrap(),
            "incoming\n"
        );
        // Original dirty files untouched!
        assert_eq!(
            std::fs::read_to_string(dst.join("unstaged.txt")).unwrap(),
            "LOCAL DIRTY WORK\n"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("local_only.txt")).unwrap(),
            "DO NOT TOUCH\n"
        );
        assert!(!dst.join("from_src.txt").exists());
    }

    #[test]
    fn branch_checked_out_in_other_worktree_is_handled_safely() {
        let (tmp, _origin, src, dst) = init_origin_and_clones();
        git(&src, &["checkout", "-b", "feat/shared"]);
        std::fs::write(src.join("shared.txt"), "shared\n").unwrap();
        git(&src, &["add", "shared.txt"]);
        git(&src, &["commit", "-m", "shared commit"]);

        // Check out feat/shared in a linked worktree of dst
        let other_wt = tmp.path().join("other-wt");
        git(
            &dst,
            &["worktree", "add", "-b", "feat/shared", other_wt.to_str().unwrap(), "main"],
        );

        let built = build_handoff_bundle(&src, None).expect("build");
        let worktrees = tmp.path().join("worktrees");
        let applied = apply_handoff_bundle(
            &built.bundle_bytes,
            Some(&built.sha256_hex),
            &dst,
            &worktrees,
            "chat-wt-1234",
            &NativeSessionRoots::default(),
        )
        .expect("apply");

        assert!(applied.created_worktree);
        assert_eq!(applied.branch.as_deref(), Some("pacific/handoff-chat-wt-"));
        assert_eq!(applied.manifest.branch.as_deref(), Some("feat/shared"));
        assert_eq!(
            std::fs::read_to_string(applied.cwd.join("shared.txt")).unwrap(),
            "shared\n"
        );
    }

    #[test]
    fn sha_mismatch_tar_slip_and_escaping_symlink_are_rejected() {
        let (tmp, _origin, src, dst) = init_origin_and_clones();
        let built = build_handoff_bundle(&src, None).expect("build");

        // SHA mismatch
        let err = apply_handoff_bundle(
            &built.bundle_bytes,
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            &dst,
            &tmp.path().join("wts"),
            "chat-sha",
            &NativeSessionRoots::default(),
        );
        assert!(matches!(err, Err(HandoffError::ShaMismatch)));

        // Malicious Tar-Slip in outer archive
        let evil_outer = build_custom_outer_bundle(&[("../escape.txt", tar::EntryType::Regular, b"pwn")]);
        let err = apply_handoff_bundle(
            &evil_outer,
            None,
            &dst,
            &tmp.path().join("wts"),
            "chat-slip",
            &NativeSessionRoots::default(),
        );
        assert!(matches!(err, Err(HandoffError::UnsafeArchivePath(_))));

        // Symlink in outer archive
        let evil_sym = build_custom_outer_bundle(&[("manifest.json", tar::EntryType::Symlink, b"")]);
        let err = apply_handoff_bundle(
            &evil_sym,
            None,
            &dst,
            &tmp.path().join("wts"),
            "chat-sym",
            &NativeSessionRoots::default(),
        );
        assert!(matches!(err, Err(HandoffError::UnsafeArchivePath(_))));

        // Malicious Tar-Slip inside untracked.tar
        let mut evil_untracked = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut evil_untracked);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(3);
            header.set_mode(0o644);
            let raw = b"../evil.txt";
            header.as_old_mut().name[..raw.len()].copy_from_slice(raw);
            header.set_cksum();
            builder.append(&header, &b"pwn"[..]).unwrap();
            builder.finish().unwrap();
        }
        let manifest_json = serde_json::to_vec(&built.manifest).unwrap();
        let outer_with_evil_untracked = build_custom_outer_bundle(&[
            (MANIFEST_ENTRY, tar::EntryType::Regular, &manifest_json),
            (UNTRACKED_TAR_ENTRY, tar::EntryType::Regular, &evil_untracked),
        ]);
        let err = apply_handoff_bundle(
            &outer_with_evil_untracked,
            None,
            &dst,
            &tmp.path().join("wts"),
            "chat-ut-slip",
            &NativeSessionRoots::default(),
        );
        assert!(matches!(err, Err(HandoffError::UnsafeArchivePath(_))));
        assert!(!tmp.path().join("evil.txt").exists());

        // Symlink pointing outside repo rejected on build (skipped & recorded in skipped_files)
        #[cfg(unix)]
        {
            let outside_secret = tmp.path().join("outside-secret.txt");
            std::fs::write(&outside_secret, "TOP SECRET\n").unwrap();
            std::os::unix::fs::symlink(&outside_secret, src.join("escape-link.txt")).unwrap();
            let built_sym = build_handoff_bundle(&src, None).expect("build with symlink");
            assert!(
                built_sym.manifest.skipped_files.contains(&"escape-link.txt".to_owned()),
                "escaping symlink must be recorded in skipped_files: {:?}",
                built_sym.manifest.skipped_files
            );
            let applied = apply_handoff_bundle(
                &built_sym.bundle_bytes,
                Some(&built_sym.sha256_hex),
                &dst,
                &tmp.path().join("wts"),
                "chat-esc",
                &NativeSessionRoots::default(),
            )
            .expect("apply");
            assert!(!applied.cwd.join("escape-link.txt").exists());
        }
    }

    #[test]
    fn encode_claude_project_dir_and_remap_jsonl_cwd_work() {
        assert_eq!(
            encode_claude_project_dir(Path::new("/home/user/repo")),
            "-home-user-repo"
        );
        assert_eq!(
            encode_claude_project_dir(Path::new("/Users/alice/Projects/my_repo")),
            "-Users-alice-Projects-my-repo"
        );
        assert_eq!(
            encode_claude_project_dir(Path::new("/Users/alice/.pacific/worktrees/app-1")),
            "-Users-alice--pacific-worktrees-app-1"
        );

        let raw = concat!(
            r#"{"uuid":"u-1","cwd":"/home/user/repo","message":"edit /home/user/repo/src/lib.rs and ignore /home/user/repo2/x","content":[{"type":"tool_use","input":{"file_path":"/home/user/repo/src/lib.rs"}}]}"#,
            "\n",
            r#"{"uuid":"u-2","type":"session_meta","payload":{"cwd":"/home/user/repo","root":"/home/user/repo/sub"}}"#,
            "\n"
        );
        let remapped = remap_jsonl_cwd(raw, "/home/user/repo", "/Users/alice/Projects/repo")
            .expect("remap");
        let lines: Vec<serde_json::Value> = remapped
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["uuid"], "u-1");
        assert_eq!(lines[0]["cwd"], "/Users/alice/Projects/repo");
        // Prose in `message` must NOT be rewritten.
        assert_eq!(
            lines[0]["message"],
            "edit /home/user/repo/src/lib.rs and ignore /home/user/repo2/x"
        );
        // tool_use input path fields MUST be rewritten.
        assert_eq!(
            lines[0]["content"][0]["input"]["file_path"],
            "/Users/alice/Projects/repo/src/lib.rs"
        );
        assert_eq!(lines[1]["uuid"], "u-2");
        assert_eq!(lines[1]["payload"]["cwd"], "/Users/alice/Projects/repo");
        assert_eq!(
            lines[1]["payload"]["root"],
            "/Users/alice/Projects/repo/sub"
        );
    }

    #[test]
    fn tier_a_claude_code_export_import_with_sidecar_and_corrupt_fallback() {
        let (tmp, _origin, src, dst) = init_origin_and_clones();
        let src_claude = tmp.path().join("src-claude");
        let dst_claude = tmp.path().join("dst-claude");
        let session_id = "sess-claude-1234";
        let src_proj = src_claude
            .join("projects")
            .join(encode_claude_project_dir(&src));
        std::fs::create_dir_all(src_proj.join(session_id).join("subagents")).unwrap();

        let src_cwd_str = src.to_string_lossy();
        let main_jsonl = format!(
            "{{\"uuid\":\"1111\",\"sessionId\":\"{session_id}\",\"cwd\":\"{src_cwd_str}\",\"type\":\"user\",\"message\":\"hi\"}}\n"
        );
        let sidecar_jsonl = format!(
            "{{\"uuid\":\"2222\",\"parentUuid\":\"1111\",\"cwd\":\"{src_cwd_str}\",\"type\":\"assistant\",\"file_path\":\"{src_cwd_str}/tracked.txt\",\"message\":\"checked {src_cwd_str}/tracked.txt\"}}\n"
        );
        std::fs::write(src_proj.join(format!("{session_id}.jsonl")), &main_jsonl).unwrap();
        std::fs::write(
            src_proj.join(session_id).join("subagents").join("agent-sub1.jsonl"),
            &sidecar_jsonl,
        )
        .unwrap();

        let built = build_handoff_bundle(
            &src,
            Some(&NativeSessionExportRequest {
                harness: "claude-code".to_owned(),
                session_id: session_id.to_owned(),
                from_cwd: src.clone(),
                claude_dir: Some(src_claude.clone()),
                codex_home: None,
            }),
        )
        .expect("build with claude session");
        assert!(built.manifest.harness_session.is_some());
        let meta = built.manifest.harness_session.as_ref().unwrap();
        assert_eq!(meta.harness, "claude-code");
        assert_eq!(meta.session_id, session_id);
        assert_eq!(meta.files.len(), 2);

        let applied = apply_handoff_bundle(
            &built.bundle_bytes,
            Some(&built.sha256_hex),
            &dst,
            &tmp.path().join("wts"),
            "chat-claude",
            &NativeSessionRoots {
                claude_dir: Some(dst_claude.clone()),
                codex_home: None,
            },
        )
        .expect("apply");
        assert!(applied.native_session_transferred);
        assert_eq!(applied.native_session_id.as_deref(), Some(session_id));

        let dst_proj = dst_claude
            .join("projects")
            .join(encode_claude_project_dir(&applied.cwd));
        let imported_main: serde_json::Value = serde_json::from_str(
            std::fs::read_to_string(dst_proj.join(format!("{session_id}.jsonl")))
                .unwrap()
                .trim(),
        )
        .unwrap();
        assert_eq!(imported_main["uuid"], "1111");
        assert_eq!(imported_main["cwd"], applied.cwd.to_string_lossy().as_ref());

        let imported_sidecar: serde_json::Value = serde_json::from_str(
            std::fs::read_to_string(
                dst_proj
                    .join(session_id)
                    .join("subagents")
                    .join("agent-sub1.jsonl"),
            )
            .unwrap()
            .trim(),
        )
        .unwrap();
        assert_eq!(imported_sidecar["uuid"], "2222");
        assert_eq!(imported_sidecar["cwd"], applied.cwd.to_string_lossy().as_ref());
        assert!(
            imported_sidecar["file_path"]
                .as_str()
                .unwrap()
                .contains(&format!("{}/tracked.txt", applied.cwd.to_string_lossy()))
        );
        assert!(
            imported_sidecar["message"]
                .as_str()
                .unwrap()
                .contains(&src_cwd_str.to_string())
        );

        // Corrupt JSONL gracefully falls back without failing git handoff!
        let dst_claude_corrupt = tmp.path().join("dst-claude-corrupt");
        std::fs::write(
            src_proj.join(format!("{session_id}.jsonl")),
            "{not valid json\n",
        )
        .unwrap();
        let built_corrupt = build_handoff_bundle(
            &src,
            Some(&NativeSessionExportRequest {
                harness: "claude-code".to_owned(),
                session_id: session_id.to_owned(),
                from_cwd: src.clone(),
                claude_dir: Some(src_claude),
                codex_home: None,
            }),
        )
        .expect("build corrupt jsonl");
        let applied_corrupt = apply_handoff_bundle(
            &built_corrupt.bundle_bytes,
            Some(&built_corrupt.sha256_hex),
            &dst,
            &tmp.path().join("wts"),
            "chat-claude-corrupt",
            &NativeSessionRoots {
                claude_dir: Some(dst_claude_corrupt.clone()),
                codex_home: None,
            },
        )
        .expect("corrupt native session must not fail git handoff");
        assert!(!applied_corrupt.native_session_transferred);
        assert_eq!(applied_corrupt.native_session_id, None);
        assert!(
            !dst_claude_corrupt
                .join("projects")
                .join(encode_claude_project_dir(&applied_corrupt.cwd))
                .join(format!("{session_id}.jsonl"))
                .exists()
        );
    }

    #[test]
    fn tier_a_codex_export_import_and_corrupt_fallback() {
        let (tmp, _origin, src, dst) = init_origin_and_clones();
        let src_codex = tmp.path().join("src-codex");
        let dst_codex = tmp.path().join("dst-codex");
        let session_id = "019a-codex-uuid";
        let rel = PathBuf::from("2026/12/24").join(format!("rollout-2026-12-24-{session_id}.jsonl"));
        let rollout_path = src_codex.join("sessions").join(&rel);
        std::fs::create_dir_all(rollout_path.parent().unwrap()).unwrap();

        let src_cwd_str = src.to_string_lossy();
        let content = format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{session_id}\",\"cwd\":\"{src_cwd_str}\"}}}}\n\
             {{\"type\":\"turn_context\",\"payload\":{{\"cwd\":\"{src_cwd_str}\",\"file_path\":\"{src_cwd_str}/tracked.txt\"}}}}\n"
        );
        std::fs::write(&rollout_path, content).unwrap();

        let built = build_handoff_bundle(
            &src,
            Some(&NativeSessionExportRequest {
                harness: "codex".to_owned(),
                session_id: session_id.to_owned(),
                from_cwd: src.clone(),
                claude_dir: None,
                codex_home: Some(src_codex.clone()),
            }),
        )
        .expect("build codex");
        let meta = built.manifest.harness_session.as_ref().unwrap();
        assert_eq!(meta.harness, "codex");
        assert_eq!(meta.session_id, session_id);

        let applied = apply_handoff_bundle(
            &built.bundle_bytes,
            Some(&built.sha256_hex),
            &dst,
            &tmp.path().join("wts"),
            "chat-codex",
            &NativeSessionRoots {
                claude_dir: None,
                codex_home: Some(dst_codex.clone()),
            },
        )
        .expect("apply codex");
        assert!(applied.native_session_transferred);
        assert_eq!(applied.native_session_id.as_deref(), Some(session_id));

        let dst_rollout = dst_codex.join("sessions").join(&rel);
        let imported_lines: Vec<serde_json::Value> = std::fs::read_to_string(&dst_rollout)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(imported_lines.len(), 2);
        assert_eq!(
            imported_lines[0]["payload"]["cwd"],
            applied.cwd.to_string_lossy().as_ref()
        );
        assert_eq!(
            imported_lines[1]["payload"]["cwd"],
            applied.cwd.to_string_lossy().as_ref()
        );
        assert_eq!(
            imported_lines[1]["payload"]["file_path"],
            format!("{}/tracked.txt", applied.cwd.to_string_lossy())
        );

        // Corrupt JSONL fallback
        let dst_codex_corrupt = tmp.path().join("dst-codex-corrupt");
        std::fs::write(&rollout_path, "broken-jsonl\n").unwrap();
        let built_corrupt = build_handoff_bundle(
            &src,
            Some(&NativeSessionExportRequest {
                harness: "codex".to_owned(),
                session_id: session_id.to_owned(),
                from_cwd: src.clone(),
                claude_dir: None,
                codex_home: Some(src_codex),
            }),
        )
        .expect("build corrupt codex");
        let applied_corrupt = apply_handoff_bundle(
            &built_corrupt.bundle_bytes,
            Some(&built_corrupt.sha256_hex),
            &dst,
            &tmp.path().join("wts"),
            "chat-codex-corrupt",
            &NativeSessionRoots {
                claude_dir: None,
                codex_home: Some(dst_codex_corrupt.clone()),
            },
        )
        .expect("corrupt codex session must not fail git handoff");
        assert!(!applied_corrupt.native_session_transferred);
        assert_eq!(applied_corrupt.native_session_id, None);
        assert!(!dst_codex_corrupt.join("sessions").join(&rel).exists());
    }

    #[test]
    fn non_tier_a_harness_and_missing_session_omit_cleanly() {
        let (_tmp, _origin, src, _dst) = init_origin_and_clones();
        let built_other = build_handoff_bundle(
            &src,
            Some(&NativeSessionExportRequest {
                harness: "opencode".to_owned(),
                session_id: "abc".to_owned(),
                from_cwd: src.clone(),
                claude_dir: None,
                codex_home: None,
            }),
        )
        .expect("build");
        assert!(built_other.manifest.harness_session.is_none());

        let missing_claude = tempfile::tempdir().unwrap();
        let built_missing = build_handoff_bundle(
            &src,
            Some(&NativeSessionExportRequest {
                harness: "claude-code".to_owned(),
                session_id: "does-not-exist".to_owned(),
                from_cwd: src.clone(),
                claude_dir: Some(missing_claude.path().to_path_buf()),
                codex_home: None,
            }),
        )
        .expect("build");
        assert!(built_missing.manifest.harness_session.is_none());
    }

    #[test]
    fn round1_security_hardening_rejects_git_injection_duplicates_options_and_bad_sessions() {
        let (tmp, _origin, src, dst) = init_origin_and_clones();
        let built = build_handoff_bundle(&src, None).expect("build");

        // .git and .gitmodules rejected case-insensitively
        assert!(matches!(
            validate_relative_path(".git/config"),
            Err(HandoffError::UnsafeArchivePath(_))
        ));
        assert!(matches!(
            validate_relative_path("sub/.GIT/hooks/pre-commit"),
            Err(HandoffError::UnsafeArchivePath(_))
        ));
        assert!(matches!(
            validate_relative_path(".GitModules"),
            Err(HandoffError::UnsafeArchivePath(_))
        ));

        // Duplicate outer tar entries rejected
        let manifest_json = serde_json::to_vec(&built.manifest).unwrap();
        let dup_outer = build_custom_outer_bundle(&[
            (MANIFEST_ENTRY, tar::EntryType::Regular, &manifest_json),
            (MANIFEST_ENTRY, tar::EntryType::Regular, &manifest_json),
        ]);
        let err = apply_handoff_bundle(
            &dup_outer,
            None,
            &dst,
            &tmp.path().join("wts"),
            "chat-dup",
            &NativeSessionRoots::default(),
        );
        assert!(matches!(err, Err(HandoffError::UnsafeArchivePath(_))));

        // Option injection in branch and invalid head_sha rejected
        assert!(validate_branch_name("--upload-pack=evil").is_err());
        assert!(validate_branch_name("feat/valid-branch").is_ok());
        assert!(!is_valid_git_sha("--option"));
        assert!(!is_valid_git_sha("abc123"));
        assert!(is_valid_git_sha("0123456789abcdef0123456789abcdef01234567"));

        // Session ID regex and native session path scoping
        assert!(!is_safe_session_id("short"));
        assert!(!is_safe_session_id("bad/id-123456"));
        assert!(is_safe_session_id("sess-valid_1234"));
        assert!(is_allowed_native_session_path(
            "claude-code",
            "sess-12345678",
            Path::new("sess-12345678.jsonl")
        ));
        assert!(is_allowed_native_session_path(
            "claude-code",
            "sess-12345678",
            Path::new("sess-12345678/subagents/a.jsonl")
        ));
        assert!(!is_allowed_native_session_path(
            "claude-code",
            "sess-12345678",
            Path::new("other-session.jsonl")
        ));
        assert!(is_allowed_native_session_path(
            "codex",
            "019a-codex-1234",
            Path::new("2026/12/24/rollout-2026-12-24-019a-codex-1234.jsonl")
        ));
        assert!(!is_allowed_native_session_path(
            "codex",
            "019a-codex-1234",
            Path::new("2026/12/24/prefix-019a-codex-1234-extra.jsonl")
        ));

        // Executable modes clamped to 0o755 / 0o644 (never world/group-writable)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut ut = Vec::new();
            {
                let mut b = tar::Builder::new(&mut ut);
                let mut h = tar::Header::new_gnu();
                h.set_entry_type(tar::EntryType::Regular);
                h.set_size(4);
                h.set_mode(0o777);
                h.set_cksum();
                b.append_data(&mut h, "run.sh", &b"echo"[..]).unwrap();
                let mut h2 = tar::Header::new_gnu();
                h2.set_entry_type(tar::EntryType::Regular);
                h2.set_size(2);
                h2.set_mode(0o666);
                h2.set_cksum();
                b.append_data(&mut h2, "note.txt", &b"hi"[..]).unwrap();
                b.finish().unwrap();
            }
            let dest = tmp.path().join("unpacked");
            std::fs::create_dir_all(&dest).unwrap();
            unpack_untracked_tar(&ut, &dest).unwrap();
            assert_eq!(
                std::fs::metadata(dest.join("run.sh")).unwrap().permissions().mode() & 0o777,
                0o755
            );
            assert_eq!(
                std::fs::metadata(dest.join("note.txt")).unwrap().permissions().mode() & 0o777,
                0o644
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_intermediate_symlink_before_creating_child_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();

        let mut created = Vec::new();
        let err = ensure_parent_dirs_tracked(
            &root,
            &root.join("link/nested/deep"),
            &mut created,
        );
        assert!(matches!(err, Err(HandoffError::UnsafeArchivePath(_))));
        assert!(created.is_empty());
        assert!(!outside.join("nested").exists());

        let err2 = ensure_parent_dirs_no_symlink(&root, Path::new("link/nested/deep"), None);
        assert!(matches!(err2, Err(HandoffError::UnsafeArchivePath(_))));
        assert!(!outside.join("nested").exists());
    }

    #[test]
    fn session_scan_enforces_max_recursion_depth() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("sessions");
        let mut deep = base.clone();
        for i in 0..=MAX_SESSION_SCAN_DEPTH + 1 {
            deep = deep.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        let sid = "019a-codex-1234";
        std::fs::write(deep.join(format!("rollout-{sid}.jsonl")), "{}\n").unwrap();

        let mut entry_count = 0usize;
        let mut total_bytes = 0u64;
        let mut out = Vec::new();
        let err = collect_matching_codex_files(
            &base,
            &base,
            sid,
            0,
            &mut entry_count,
            &mut total_bytes,
            &mut out,
        );
        assert!(matches!(err, Err(HandoffError::BundleTooLarge)));

        let mut entry_count = 0usize;
        let mut total_bytes = 0u64;
        let mut out = Vec::new();
        let err = collect_files_recursive(&base, &base, 0, &mut entry_count, &mut total_bytes, &mut out);
        assert!(matches!(err, Err(HandoffError::BundleTooLarge)));
    }
}
