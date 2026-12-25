//! Git worktree isolation manager for parallel and stacked subagent execution
//! (Phase 2, Decision #3, Capy Stacked pattern & Hermes archive-ref safety).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pacific_proto::{DelegationPolicy, ThreadIsolation};

const ARCHIVE_REF_PREFIX: &str = "refs/pacific/archive/";
const BASE_CONFIG_KEY_SUFFIX: &str = "pacific-base";

/// Errors emitted while resolving, provisioning, cloning, or retiring isolated worktrees.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorktreeIsolationError {
    #[error("invalid identifier '{name}': {reason}")]
    InvalidIdentifier { name: &'static str, reason: String },
    #[error("cloud isolation unavailable: {0}")]
    CloudUnavailable(String),
    #[error("path escape refused: {0}")]
    PathEscape(String),
    #[error("git command failed: {0}")]
    GitFailed(String),
    #[error("io error: {0}")]
    Io(String),
}

/// Resolution result for a subagent's working-tree isolation mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolationDecision {
    pub isolation: ThreadIsolation,
    pub reason: &'static str,
}

/// Request to provision a new managed git worktree for a subagent thread.
#[derive(Debug, Clone)]
pub struct ProvisionWorktreeRequest {
    pub repo_root: PathBuf,
    pub worktrees_root: PathBuf,
    pub thread_id: String,
    pub branch_name: String,
    pub stacked_on_ref: Option<String>,
}

/// Metadata describing a freshly provisioned managed worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionedWorktree {
    pub path: PathBuf,
    pub branch: String,
    pub base_ref: String,
    pub base_commit: String,
    pub stacked: bool,
}

/// Outcome of retiring a managed worktree checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeRetirement {
    /// Clean worktree with zero commits ahead; worktree and empty branch removed.
    AutoPruned,
    /// Uncommitted changes existed; full snapshot committed to `ref_name` before removal.
    ArchivedToRef { ref_name: String, commit: String },
    /// Clean worktree with commits ahead of base; checkout removed and branch preserved.
    BranchPreserved {
        branch: String,
        commits_ahead: usize,
    },
}

/// Summary of a [`cow_clone_dir`] operation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CowCloneStats {
    pub entries_cloned: usize,
    pub skipped_git_dirs: usize,
    pub used_cow: bool,
}

/// Returns the default root directory for Pacific-managed worktrees (`~/.pacific/worktrees`).
pub fn default_worktrees_root() -> PathBuf {
    crate::repos::home_dir()
        .join(pacific_proto::HOME_FOLDER)
        .join("worktrees")
}

/// Resolves the default [`ThreadIsolation`] according to Decision #3:
/// - Explicit `requested` always wins.
/// - Read-only tasks default to [`ThreadIsolation::Shared`].
/// - Writable tasks auto-promote to [`ThreadIsolation::Worktree`] when
///   `policy.auto_worktree_for_parallel_writers` is true and another writer is active in the space.
pub fn resolve_isolation(
    requested: Option<ThreadIsolation>,
    is_read_only: bool,
    sibling_active_writers_in_space: usize,
    policy: &DelegationPolicy,
) -> ThreadIsolation {
    if let Some(explicit) = requested {
        return explicit;
    }
    if is_read_only {
        return ThreadIsolation::Shared;
    }
    if policy.auto_worktree_for_parallel_writers && sibling_active_writers_in_space >= 1 {
        ThreadIsolation::Worktree
    } else {
        ThreadIsolation::Shared
    }
}

/// Full isolation resolver that also enforces `stacked_on` → [`ThreadIsolation::Worktree`]
/// and rejects explicit [`ThreadIsolation::Cloud`] on non-git / no-remote workspaces.
pub fn resolve_isolation_checked(
    requested: Option<ThreadIsolation>,
    is_read_only: bool,
    sibling_active_writers_in_space: usize,
    stacked_on: Option<&str>,
    has_git: bool,
    has_remote: bool,
    policy: &DelegationPolicy,
) -> Result<IsolationDecision, WorktreeIsolationError> {
    if let Some(explicit) = requested {
        if explicit == ThreadIsolation::Cloud && (!has_git || !has_remote) {
            return Err(WorktreeIsolationError::CloudUnavailable(
                "cloud isolation requires a git repository with a configured remote".to_owned(),
            ));
        }
        return Ok(IsolationDecision {
            isolation: explicit,
            reason: "explicit request",
        });
    }
    if is_read_only {
        return Ok(IsolationDecision {
            isolation: ThreadIsolation::Shared,
            reason: "read-only subagent defaults to shared working tree",
        });
    }
    if stacked_on.is_some_and(|s| !s.trim().is_empty()) {
        return Ok(IsolationDecision {
            isolation: ThreadIsolation::Worktree,
            reason: "stacked_on requires an isolated worktree",
        });
    }
    let resolved = resolve_isolation(
        None,
        false,
        sibling_active_writers_in_space,
        policy,
    );
    let reason = if resolved == ThreadIsolation::Worktree {
        "auto-worktree for parallel writable subagents"
    } else {
        "no parallel writer conflict in space"
    };
    Ok(IsolationDecision {
        isolation: resolved,
        reason,
    })
}

/// Validates a `thread_id` against empty, path-traversal, flag-injection, and ref-unsafe values.
pub fn validate_thread_id(thread_id: &str) -> Result<(), WorktreeIsolationError> {
    validate_common("thread_id", thread_id)?;
    if thread_id.contains("--") {
        return Err(WorktreeIsolationError::InvalidIdentifier {
            name: "thread_id",
            reason: "must not contain '--'".to_owned(),
        });
    }
    if thread_id.contains('/') || thread_id.contains('\\') {
        return Err(WorktreeIsolationError::InvalidIdentifier {
            name: "thread_id",
            reason: "must be a single path segment without slashes".to_owned(),
        });
    }
    if thread_id == "." || thread_id == ".." || thread_id.contains("..") {
        return Err(WorktreeIsolationError::InvalidIdentifier {
            name: "thread_id",
            reason: "path traversal sequences are forbidden".to_owned(),
        });
    }
    Ok(())
}

/// Validates a git branch or ref name against flag injection, traversal, and invalid git ref syntax.
pub fn validate_git_ref(name: &'static str, value: &str) -> Result<(), WorktreeIsolationError> {
    validate_common(name, value)?;
    if value == "@" || value == "HEAD" {
        return Err(WorktreeIsolationError::InvalidIdentifier {
            name,
            reason: format!("'{value}' is a reserved git ref name"),
        });
    }
    if value.contains("..")
        || value.contains("//")
        || value.contains('\\')
        || value.contains("@{")
        || value.starts_with('/')
        || value.ends_with('/')
        || value.ends_with('.')
        || value.ends_with(".lock")
        || value.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[')
        })
    {
        return Err(WorktreeIsolationError::InvalidIdentifier {
            name,
            reason: format!("'{value}' is not a safe git ref name"),
        });
    }
    for segment in value.split('/') {
        if segment.is_empty()
            || segment.starts_with('.')
            || segment.ends_with('.')
            || segment.ends_with(".lock")
        {
            return Err(WorktreeIsolationError::InvalidIdentifier {
                name,
                reason: format!("invalid segment '{segment}' in git ref '{value}'"),
            });
        }
    }
    Ok(())
}

fn validate_common(name: &'static str, value: &str) -> Result<(), WorktreeIsolationError> {
    if value.is_empty() {
        return Err(WorktreeIsolationError::InvalidIdentifier {
            name,
            reason: "must not be empty".to_owned(),
        });
    }
    if value.starts_with('-') {
        return Err(WorktreeIsolationError::InvalidIdentifier {
            name,
            reason: "must not start with '-'".to_owned(),
        });
    }
    if value.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(WorktreeIsolationError::InvalidIdentifier {
            name,
            reason: "must not contain NUL or control characters".to_owned(),
        });
    }
    Ok(())
}

const SAFE_GIT_CONFIG_ARGS: &[&str] = &[
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "protocol.file.allow=user",
];

fn run_git(cwd: &Path, args: &[&str], extra_env: &[(&str, &Path)]) -> Result<String, WorktreeIsolationError> {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd);
    cmd.args(SAFE_GIT_CONFIG_ARGS);
    cmd.args(args);
    cmd.stdin(Stdio::null());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let output = cmd
        .output()
        .map_err(|e| WorktreeIsolationError::GitFailed(format!("spawn git {args:?}: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(WorktreeIsolationError::GitFailed(format!(
            "git {} exited {}: {detail}",
            args.first().copied().unwrap_or("?"),
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn run_git_status_ok(cwd: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .current_dir(cwd)
        .args(SAFE_GIT_CONFIG_ARGS)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Provisions a new managed git worktree under `req.worktrees_root/<thread_id>`.
///
/// If `req.stacked_on_ref` is provided, the new branch starts directly from that ref
/// (Capy Stacked pattern); otherwise it branches from `HEAD`.
pub fn provision_worktree(
    req: ProvisionWorktreeRequest,
) -> Result<ProvisionedWorktree, WorktreeIsolationError> {
    validate_thread_id(&req.thread_id)?;
    validate_git_ref("branch_name", &req.branch_name)?;
    let (base_ref, stacked) = match req.stacked_on_ref.as_deref() {
        Some(r) => {
            validate_git_ref("stacked_on_ref", r)?;
            (r.to_owned(), true)
        }
        None => ("HEAD".to_owned(), false),
    };

    std::fs::create_dir_all(&req.worktrees_root)
        .map_err(|e| WorktreeIsolationError::Io(format!("create worktrees_root: {e}")))?;

    let canonical_root = std::fs::canonicalize(&req.worktrees_root)
        .map_err(|e| WorktreeIsolationError::Io(format!("canonicalize worktrees_root: {e}")))?;
    let worktree_path = canonical_root.join(&req.thread_id);
    if worktree_path.parent() != Some(canonical_root.as_path()) {
        return Err(WorktreeIsolationError::PathEscape(format!(
            "{} escapes {}",
            worktree_path.display(),
            canonical_root.display()
        )));
    }

    if let Ok(meta) = std::fs::symlink_metadata(&worktree_path)
        && meta.file_type().is_symlink()
    {
        return Err(WorktreeIsolationError::PathEscape(format!(
            "refusing to provision worktree over existing symlink '{}'",
            worktree_path.display()
        )));
    }

    let verify_spec = format!("{base_ref}^{{commit}}");
    let base_commit = run_git(
        &req.repo_root,
        &["rev-parse", "--verify", &verify_spec],
        &[],
    )?;

    let path_str = worktree_path.to_string_lossy().into_owned();
    run_git(
        &req.repo_root,
        &[
            "worktree",
            "add",
            "-b",
            &req.branch_name,
            &path_str,
            &base_commit,
        ],
        &[],
    )?;

    // Record exact base commit on branch config for accurate retirement checks.
    let cfg_key = format!("branch.{}.{BASE_CONFIG_KEY_SUFFIX}", req.branch_name);
    run_git(&req.repo_root, &["config", &cfg_key, &base_commit], &[])?;

    Ok(ProvisionedWorktree {
        path: worktree_path,
        branch: req.branch_name,
        base_ref,
        base_commit,
        stacked,
    })
}

fn is_registered_linked_worktree(
    repo_root: &Path,
    canon_repo: &Path,
    canon_wt: &Path,
) -> Result<bool, WorktreeIsolationError> {
    let listing = run_git(repo_root, &["worktree", "list", "--porcelain", "-z"], &[])?;
    for field in listing.split('\0') {
        if let Some(raw_path) = field.strip_prefix("worktree ") {
            let entry_path = Path::new(raw_path);
            let canon_entry = std::fs::canonicalize(entry_path)
                .unwrap_or_else(|_| entry_path.to_path_buf());
            if canon_entry == canon_wt && canon_entry != canon_repo {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Retires a managed worktree without ever silently discarding uncommitted work.
///
/// - Dirty uncommitted changes (staged, unstaged, or untracked) are snapshotted into
///   `refs/pacific/archive/<thread_id>` before forced removal.
/// - Clean worktrees with commits ahead preserve their branch and remove only the checkout.
/// - Clean worktrees with zero commits ahead are auto-pruned along with their empty branch.
pub fn retire_worktree(
    repo_root: &Path,
    worktree_path: &Path,
    thread_id: &str,
) -> Result<WorktreeRetirement, WorktreeIsolationError> {
    validate_thread_id(thread_id)?;

    let meta = match std::fs::symlink_metadata(worktree_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let _ = run_git(repo_root, &["worktree", "prune"], &[]);
            return Ok(WorktreeRetirement::AutoPruned);
        }
        Err(err) => {
            return Err(WorktreeIsolationError::Io(format!(
                "stat worktree '{}': {err}",
                worktree_path.display()
            )));
        }
    };
    if meta.file_type().is_symlink() {
        return Err(WorktreeIsolationError::PathEscape(format!(
            "refusing to retire symlink worktree path '{}'",
            worktree_path.display()
        )));
    }
    let canon_repo = std::fs::canonicalize(repo_root)
        .map_err(|e| WorktreeIsolationError::Io(format!("canonicalize repo_root: {e}")))?;
    let canon_wt = std::fs::canonicalize(worktree_path)
        .map_err(|e| WorktreeIsolationError::Io(format!("canonicalize worktree_path: {e}")))?;
    if canon_wt == canon_repo {
        return Err(WorktreeIsolationError::PathEscape(format!(
            "refusing to retire repo_root '{}' as a managed worktree",
            repo_root.display()
        )));
    }
    if !is_registered_linked_worktree(repo_root, &canon_repo, &canon_wt)? {
        return Err(WorktreeIsolationError::PathEscape(format!(
            "refusing to retire path '{}' that is not a linked worktree of '{}'",
            worktree_path.display(),
            repo_root.display()
        )));
    }

    let porcelain = run_git(
        &canon_wt,
        &["status", "--porcelain", "--untracked-files=all"],
        &[],
    )?;
    let branch = run_git(&canon_wt, &["rev-parse", "--abbrev-ref", "HEAD"], &[])?;
    let worktree_str = canon_wt.to_string_lossy().into_owned();

    if !porcelain.is_empty() {
        let (archive_ref, commit) = archive_dirty_worktree(&canon_wt, thread_id)?;
        run_git(
            repo_root,
            &["worktree", "remove", "--force", &worktree_str],
            &[],
        )?;
        return Ok(WorktreeRetirement::ArchivedToRef {
            ref_name: archive_ref,
            commit,
        });
    }

    let cfg_key = format!("branch.{branch}.{BASE_CONFIG_KEY_SUFFIX}");
    let explicit_base = run_git(repo_root, &["config", "--get", &cfg_key], &[])
        .ok()
        .filter(|s| !s.is_empty());
    let base_commit = explicit_base
        .clone()
        .or_else(|| run_git(repo_root, &["rev-parse", "--verify", "HEAD^{commit}"], &[]).ok());

    let commits_ahead: usize = match base_commit {
        Some(base) => {
            let range = format!("{base}..HEAD");
            let raw = run_git(&canon_wt, &["rev-list", "--count", &range], &[])?;
            raw.trim().parse::<usize>().map_err(|e| {
                WorktreeIsolationError::GitFailed(format!(
                    "failed to parse rev-list --count '{raw}' for {range}: {e}"
                ))
            })?
        }
        None => 0,
    };

    let root_branch = run_git(repo_root, &["rev-parse", "--abbrev-ref", "HEAD"], &[]).ok();
    run_git(repo_root, &["worktree", "remove", &worktree_str], &[])?;

    if commits_ahead > 0 && branch != "HEAD" {
        Ok(WorktreeRetirement::BranchPreserved {
            branch,
            commits_ahead,
        })
    } else {
        let protected = matches!(branch.as_str(), "HEAD" | "main" | "master")
            || root_branch.as_deref() == Some(branch.as_str());
        if explicit_base.is_some()
            && !protected
            && run_git_status_ok(
                repo_root,
                &["show-ref", "--verify", &format!("refs/heads/{branch}")],
            )
        {
            let _ = run_git(repo_root, &["branch", "-D", &branch], &[]);
        }
        Ok(WorktreeRetirement::AutoPruned)
    }
}

fn archive_dirty_worktree(
    worktree_path: &Path,
    thread_id: &str,
) -> Result<(String, String), WorktreeIsolationError> {
    let temp_dir = tempfile::tempdir()
        .map_err(|e| WorktreeIsolationError::Io(format!("create temp index dir: {e}")))?;
    let temp_index = temp_dir.path().join("index");

    // Seed temporary index from HEAD if present so deletions/modifications snapshot accurately.
    let _ = run_git(
        worktree_path,
        &["read-tree", "HEAD"],
        &[("GIT_INDEX_FILE", &temp_index)],
    );
    run_git(
        worktree_path,
        &["add", "-A"],
        &[("GIT_INDEX_FILE", &temp_index)],
    )?;
    let tree = run_git(
        worktree_path,
        &["write-tree"],
        &[("GIT_INDEX_FILE", &temp_index)],
    )?;
    let head = run_git(
        worktree_path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        &[],
    )
    .ok();
    let msg = format!("pacific archive for thread {thread_id}");
    let commit = match head.as_deref() {
        Some(parent) => run_git(
            worktree_path,
            &["commit-tree", &tree, "-p", parent, "-m", &msg],
            &[],
        )?,
        None => run_git(worktree_path, &["commit-tree", &tree, "-m", &msg], &[])?,
    };
    let base_ref = format!("{ARCHIVE_REF_PREFIX}{thread_id}");
    let mut candidate = base_ref.clone();
    for attempt in 0..8 {
        match run_git(worktree_path, &["update-ref", &candidate, &commit, ""], &[]) {
            Ok(_) => return Ok((candidate, commit)),
            Err(err) => {
                let err_msg = err.to_string();
                let conflicted = run_git_status_ok(
                    worktree_path,
                    &["show-ref", "--verify", &candidate],
                ) || err_msg.contains("cannot lock ref")
                    || err_msg.contains("reference already exists");
                if attempt == 7 || !conflicted {
                    return Err(err);
                }
                let short = &uuid::Uuid::new_v4().simple().to_string()[..8];
                candidate = format!(
                    "{base_ref}-{}-{short}",
                    chrono::Utc::now().timestamp_millis()
                );
            }
        }
    }
    unreachable!("archive ref retry loop always returns")
}

fn ensure_dst_not_symlink(dst: &Path) -> Result<(), WorktreeIsolationError> {
    match std::fs::symlink_metadata(dst) {
        Ok(meta) if meta.file_type().is_symlink() => Err(WorktreeIsolationError::PathEscape(
            format!("refusing to clone into symlink destination '{}'", dst.display()),
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(WorktreeIsolationError::Io(format!(
            "stat destination '{}': {err}",
            dst.display()
        ))),
    }
}

fn strip_symlinks(path: &Path) -> Result<(), WorktreeIsolationError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(WorktreeIsolationError::Io(format!(
                "stat '{}': {err}",
                path.display()
            )));
        }
    };
    if meta.file_type().is_symlink() {
        std::fs::remove_file(path).map_err(|e| {
            WorktreeIsolationError::Io(format!("remove copied symlink '{}': {e}", path.display()))
        })?;
        return Ok(());
    }
    if meta.file_type().is_dir() {
        let entries = std::fs::read_dir(path)
            .map_err(|e| WorktreeIsolationError::Io(format!("read_dir '{}': {e}", path.display())))?;
        for entry in entries {
            let entry = entry
                .map_err(|e| WorktreeIsolationError::Io(format!("read_dir entry: {e}")))?;
            strip_symlinks(&entry.path())?;
        }
    }
    Ok(())
}

/// Fast copy-on-write directory clone helper for heavy ignored caches (e.g., `node_modules`),
/// safely skipping any `.git` directories at any nesting depth.
///
/// Uses `cp -c -R` (APFS `clonefile`) on macOS and `cp --reflink=auto -r` on Linux,
/// falling back cleanly to regular recursive copying when CoW is unsupported.
pub fn cow_clone_dir(src: &Path, dst: &Path) -> Result<CowCloneStats, WorktreeIsolationError> {
    let src_meta = std::fs::symlink_metadata(src).map_err(|e| {
        WorktreeIsolationError::Io(format!("stat source '{}': {e}", src.display()))
    })?;
    if src_meta.file_type().is_symlink() || !src_meta.file_type().is_dir() {
        return Err(WorktreeIsolationError::Io(format!(
            "source '{}' is not a real directory",
            src.display()
        )));
    }
    ensure_dst_not_symlink(dst)?;
    let mut dirs_with_git = std::collections::HashSet::new();
    collect_dirs_with_git(src, &mut dirs_with_git);
    cow_clone_dir_inner(src, dst, &dirs_with_git)
}

fn cow_clone_dir_inner(
    src: &Path,
    dst: &Path,
    dirs_with_git: &std::collections::HashSet<PathBuf>,
) -> Result<CowCloneStats, WorktreeIsolationError> {
    ensure_dst_not_symlink(dst)?;
    std::fs::create_dir_all(dst)
        .map_err(|e| WorktreeIsolationError::Io(format!("create dst '{}': {e}", dst.display())))?;

    let mut stats = CowCloneStats::default();
    let entries = std::fs::read_dir(src)
        .map_err(|e| WorktreeIsolationError::Io(format!("read_dir '{}': {e}", src.display())))?;

    for entry in entries {
        let entry = entry
            .map_err(|e| WorktreeIsolationError::Io(format!("read_dir entry: {e}")))?;
        let name = entry.file_name();
        if name == ".git" {
            stats.skipped_git_dirs += 1;
            continue;
        }
        let ft = entry
            .file_type()
            .map_err(|e| WorktreeIsolationError::Io(format!("file_type: {e}")))?;
        // Never follow or dereference symlinks (avoids cyclic loops & escaping src).
        if ft.is_symlink() {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        ensure_dst_not_symlink(&to)?;
        if ft.is_dir() && dirs_with_git.contains(&from) {
            let sub = cow_clone_dir_inner(&from, &to, dirs_with_git)?;
            stats.entries_cloned += sub.entries_cloned;
            stats.skipped_git_dirs += sub.skipped_git_dirs;
            stats.used_cow |= sub.used_cow;
            continue;
        }
        let existed = std::fs::symlink_metadata(&to).is_ok();
        if try_cow_cp(&from, &to) {
            strip_symlinks(&to)?;
            stats.used_cow = true;
            stats.entries_cloned += 1;
        } else {
            if !existed {
                remove_partial(&to);
            }
            copy_recursive(&from, &to, &mut stats)?;
        }
    }
    Ok(stats)
}

fn collect_dirs_with_git(
    dir: &Path,
    out: &mut std::collections::HashSet<PathBuf>,
) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut found = false;
    for entry in entries.flatten() {
        if entry.file_name() == ".git" {
            found = true;
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        if collect_dirs_with_git(&entry.path(), out) {
            found = true;
        }
    }
    if found {
        out.insert(dir.to_path_buf());
    }
    found
}

fn remove_partial(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_dir() {
        let _ = std::fs::remove_dir_all(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

fn try_cow_cp(from: &Path, to: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        Command::new("cp")
            .args(["-c", "-R", "-P", "--"])
            .arg(from)
            .arg(to)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(target_os = "linux")]
    {
        Command::new("cp")
            .args(["--reflink=auto", "-r", "-P", "--"])
            .arg(from)
            .arg(to)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (from, to);
        false
    }
}

fn copy_recursive(
    from: &Path,
    to: &Path,
    stats: &mut CowCloneStats,
) -> Result<(), WorktreeIsolationError> {
    let meta = std::fs::symlink_metadata(from)
        .map_err(|e| WorktreeIsolationError::Io(format!("stat '{}': {e}", from.display())))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Ok(());
    }
    if ft.is_dir() {
        std::fs::create_dir_all(to)
            .map_err(|e| WorktreeIsolationError::Io(format!("create '{}': {e}", to.display())))?;
        let entries = std::fs::read_dir(from)
            .map_err(|e| WorktreeIsolationError::Io(format!("read_dir '{}': {e}", from.display())))?;
        for entry in entries {
            let entry = entry
                .map_err(|e| WorktreeIsolationError::Io(format!("read_dir entry: {e}")))?;
            if entry.file_name() == ".git" {
                stats.skipped_git_dirs += 1;
                continue;
            }
            let entry_ft = entry
                .file_type()
                .map_err(|e| WorktreeIsolationError::Io(format!("file_type: {e}")))?;
            if entry_ft.is_symlink() {
                continue;
            }
            copy_recursive(&entry.path(), &to.join(entry.file_name()), stats)?;
        }
    } else {
        std::fs::copy(from, to)
            .map_err(|e| WorktreeIsolationError::Io(format!("copy '{}': {e}", from.display())))?;
        stats.entries_cloned += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_temp_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"], &[]).unwrap();
        run_git(&repo, &["config", "user.email", "test@pacific.local"], &[]).unwrap();
        run_git(&repo, &["config", "user.name", "Pacific Test"], &[]).unwrap();
        std::fs::write(repo.join("README.md"), "initial\n").unwrap();
        run_git(&repo, &["add", "README.md"], &[]).unwrap();
        run_git(&repo, &["commit", "-m", "initial commit"], &[]).unwrap();
        (dir, repo)
    }

    #[test]
    fn isolation_decision_matches_policy_and_cloud_checks() {
        let policy = DelegationPolicy::default();
        assert_eq!(
            resolve_isolation(None, true, 5, &policy),
            ThreadIsolation::Shared
        );
        assert_eq!(
            resolve_isolation(None, false, 0, &policy),
            ThreadIsolation::Shared
        );
        assert_eq!(
            resolve_isolation(None, false, 1, &policy),
            ThreadIsolation::Worktree
        );
        assert_eq!(
            resolve_isolation(Some(ThreadIsolation::Shared), false, 3, &policy),
            ThreadIsolation::Shared
        );

        let no_auto = DelegationPolicy {
            auto_worktree_for_parallel_writers: false,
            ..Default::default()
        };
        assert_eq!(
            resolve_isolation(None, false, 2, &no_auto),
            ThreadIsolation::Shared
        );

        // stacked_on forces Worktree even with 0 sibling writers.
        let stacked = resolve_isolation_checked(None, false, 0, Some("feat/base"), true, false, &no_auto)
            .unwrap();
        assert_eq!(stacked.isolation, ThreadIsolation::Worktree);

        // Explicit Cloud on non-git or no-remote fails cleanly.
        assert!(matches!(
            resolve_isolation_checked(Some(ThreadIsolation::Cloud), false, 0, None, false, false, &policy),
            Err(WorktreeIsolationError::CloudUnavailable(_))
        ));
        assert!(matches!(
            resolve_isolation_checked(Some(ThreadIsolation::Cloud), false, 0, None, true, false, &policy),
            Err(WorktreeIsolationError::CloudUnavailable(_))
        ));
        assert_eq!(
            resolve_isolation_checked(Some(ThreadIsolation::Cloud), false, 0, None, true, true, &policy)
                .unwrap()
                .isolation,
            ThreadIsolation::Cloud
        );
    }

    #[test]
    fn identifier_validation_blocks_injection_and_traversal() {
        for bad in [
            "",
            "-flag",
            "--exec=sh",
            "../escape",
            "a/b",
            "a\\b",
            "foo\0bar",
            "foo\nbar",
        ] {
            assert!(
                validate_thread_id(bad).is_err(),
                "expected thread_id '{bad}' to be rejected"
            );
        }
        assert!(validate_thread_id("thread-123_abc").is_ok());

        for bad in [
            "",
            "-b",
            "@",
            "HEAD",
            "feat..main",
            "feat//main",
            "/leading",
            "trailing/",
            "seg./name",
            "bad.lock",
            "has space",
            "has\u{00a0}nbsp",
            "bad@{0}",
            "bad~1",
            "bad^2",
            "bad:ref",
            "a\0b",
        ] {
            assert!(
                validate_git_ref("branch_name", bad).is_err(),
                "expected ref '{bad}' to be rejected"
            );
        }
        assert!(validate_git_ref("branch_name", "feat/meta-harness-1").is_ok());
        assert!(validate_git_ref("branch_name", "feat/a--b").is_ok());
    }

    #[test]
    fn provision_stacked_worktrees_and_all_retirement_paths() {
        let (dir, repo) = init_temp_repo();
        let wt_root = dir.path().join("worktrees");

        // 1. Clean worktree with 0 commits -> AutoPruned.
        let clean = provision_worktree(ProvisionWorktreeRequest {
            repo_root: repo.clone(),
            worktrees_root: wt_root.clone(),
            thread_id: "t-clean".into(),
            branch_name: "feat/clean".into(),
            stacked_on_ref: None,
        })
        .unwrap();
        assert!(!clean.stacked);
        assert!(clean.path.exists());
        assert_eq!(
            retire_worktree(&repo, &clean.path, "t-clean").unwrap(),
            WorktreeRetirement::AutoPruned
        );
        assert!(!clean.path.exists());
        assert!(!run_git_status_ok(&repo, &["show-ref", "--verify", "refs/heads/feat/clean"]));

        // 2. First worktree with a commit -> BranchPreserved.
        let first = provision_worktree(ProvisionWorktreeRequest {
            repo_root: repo.clone(),
            worktrees_root: wt_root.clone(),
            thread_id: "t-first".into(),
            branch_name: "feat/first".into(),
            stacked_on_ref: None,
        })
        .unwrap();
        std::fs::write(first.path.join("step1.txt"), "one\n").unwrap();
        run_git(&first.path, &["add", "step1.txt"], &[]).unwrap();
        run_git(&first.path, &["commit", "-m", "step 1"], &[]).unwrap();
        let first_commit = run_git(&first.path, &["rev-parse", "HEAD"], &[]).unwrap();

        // 3. Stacked worktree branched directly from feat/first!
        let stacked = provision_worktree(ProvisionWorktreeRequest {
            repo_root: repo.clone(),
            worktrees_root: wt_root.clone(),
            thread_id: "t-stacked".into(),
            branch_name: "feat/stacked".into(),
            stacked_on_ref: Some("feat/first".into()),
        })
        .unwrap();
        assert!(stacked.stacked);
        assert_eq!(stacked.base_commit, first_commit);
        assert!(stacked.path.join("step1.txt").exists());

        // Dirty uncommitted edit + untracked file in stacked worktree -> ArchivedToRef!
        std::fs::write(stacked.path.join("step1.txt"), "one-modified\n").unwrap();
        std::fs::write(stacked.path.join("untracked.txt"), "keep me\n").unwrap();

        let first_ret = retire_worktree(&repo, &first.path, "t-first").unwrap();
        assert_eq!(
            first_ret,
            WorktreeRetirement::BranchPreserved {
                branch: "feat/first".into(),
                commits_ahead: 1,
            }
        );
        assert!(!first.path.exists());
        assert!(run_git_status_ok(&repo, &["show-ref", "--verify", "refs/heads/feat/first"]));

        let stacked_ret = retire_worktree(&repo, &stacked.path, "t-stacked").unwrap();
        match stacked_ret {
            WorktreeRetirement::ArchivedToRef { ref_name, commit } => {
                assert_eq!(ref_name, "refs/pacific/archive/t-stacked");
                assert!(!stacked.path.exists());
                let archived_untracked = run_git(&repo, &["show", &format!("{commit}:untracked.txt")], &[]).unwrap();
                assert_eq!(archived_untracked, "keep me");
                let archived_mod = run_git(&repo, &["show", &format!("{commit}:step1.txt")], &[]).unwrap();
                assert_eq!(archived_mod, "one-modified");
            }
            other => panic!("expected ArchivedToRef, got {other:?}"),
        }
    }

    #[test]
    fn cow_clone_dir_copies_files_and_skips_git() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(src.join(".git")).unwrap();
        std::fs::write(src.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(src.join("cache/sub")).unwrap();
        std::fs::write(src.join("cache/sub/data.bin"), "hello").unwrap();
        std::fs::create_dir_all(src.join("nested/.git")).unwrap();
        std::fs::write(src.join("nested/keep.txt"), "ok").unwrap();

        let stats = cow_clone_dir(&src, &dst).unwrap();
        assert!(stats.skipped_git_dirs >= 2);
        assert!(!dst.join(".git").exists());
        assert!(!dst.join("nested/.git").exists());
        assert_eq!(
            std::fs::read_to_string(dst.join("cache/sub/data.bin")).unwrap(),
            "hello"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("nested/keep.txt")).unwrap(),
            "ok"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cow_clone_dir_skips_cyclic_and_escaping_symlinks_and_retire_protects_refs() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "do not copy").unwrap();
        std::fs::write(src.join("ok.txt"), "fine").unwrap();
        std::os::unix::fs::symlink(&src, src.join("loop")).unwrap();
        std::os::unix::fs::symlink(&outside, src.join("escape")).unwrap();
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/real.txt"), "real").unwrap();
        std::os::unix::fs::symlink(&outside, src.join("sub/nested_escape")).unwrap();

        let dst_symlink = dir.path().join("dst-link");
        std::os::unix::fs::symlink(&outside, &dst_symlink).unwrap();
        assert!(matches!(
            cow_clone_dir(&src, &dst_symlink),
            Err(WorktreeIsolationError::PathEscape(_))
        ));

        cow_clone_dir(&src, &dst).unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("ok.txt")).unwrap(), "fine");
        assert_eq!(std::fs::read_to_string(dst.join("sub/real.txt")).unwrap(), "real");
        assert!(std::fs::symlink_metadata(dst.join("loop")).is_err());
        assert!(std::fs::symlink_metadata(dst.join("escape")).is_err());
        assert!(std::fs::symlink_metadata(dst.join("sub/nested_escape")).is_err());

        // retire_worktree refuses repo_root, symlinks, and unrelated paths, and never overwrites archive refs.
        let (repo_dir, repo) = init_temp_repo();
        assert!(matches!(
            retire_worktree(&repo, &repo, "t-root"),
            Err(WorktreeIsolationError::PathEscape(_))
        ));
        let unrelated = repo_dir.path().join("unrelated");
        std::fs::create_dir_all(&unrelated).unwrap();
        assert!(matches!(
            retire_worktree(&repo, &unrelated, "t-unrelated"),
            Err(WorktreeIsolationError::PathEscape(_))
        ));
        let link = repo_dir.path().join("wt-link");
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        assert!(matches!(
            retire_worktree(&repo, &link, "t-link"),
            Err(WorktreeIsolationError::PathEscape(_))
        ));

        let wt_root = repo_dir.path().join("worktrees");
        let wt1 = provision_worktree(ProvisionWorktreeRequest {
            repo_root: repo.clone(),
            worktrees_root: wt_root.clone(),
            thread_id: "t-dup".into(),
            branch_name: "feat/dup-1".into(),
            stacked_on_ref: None,
        })
        .unwrap();
        std::fs::write(wt1.path.join("a.txt"), "first").unwrap();
        let r1 = retire_worktree(&repo, &wt1.path, "t-dup").unwrap();
        let ref1 = match r1 {
            WorktreeRetirement::ArchivedToRef { ref_name, .. } => ref_name,
            other => panic!("expected ArchivedToRef, got {other:?}"),
        };
        assert_eq!(ref1, "refs/pacific/archive/t-dup");

        let wt2 = provision_worktree(ProvisionWorktreeRequest {
            repo_root: repo.clone(),
            worktrees_root: wt_root,
            thread_id: "t-dup".into(),
            branch_name: "feat/dup-2".into(),
            stacked_on_ref: None,
        })
        .unwrap();
        std::fs::write(wt2.path.join("b.txt"), "second").unwrap();
        let r2 = retire_worktree(&repo, &wt2.path, "t-dup").unwrap();
        let ref2 = match r2 {
            WorktreeRetirement::ArchivedToRef { ref_name, .. } => ref_name,
            other => panic!("expected ArchivedToRef, got {other:?}"),
        };
        assert_ne!(ref1, ref2);
        assert!(ref2.starts_with("refs/pacific/archive/t-dup-"));
        assert!(run_git_status_ok(&repo, &["show-ref", "--verify", &ref1]));
        assert!(run_git_status_ok(&repo, &["show-ref", "--verify", &ref2]));
    }
}
