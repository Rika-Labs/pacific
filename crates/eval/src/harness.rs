//! Common evaluation helpers: real temp git repositories, metric aggregators, and builders.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, bail};
use serde::Serialize;
use tempfile::TempDir;

use crate::types::PairedTaskResult;

/// Execute a git command inside `repo` and return stdout on success.
pub fn run_git(repo: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("git")
        .current_dir(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .output()
        .with_context(|| format!("failed to spawn git {args:?}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        bail!("git {args:?} failed ({:?}): {stderr} {stdout}", out.status.code());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Initialize a real temporary git repository on branch `main` with initial files committed.
pub fn init_temp_git_repo(files: &[(&str, &str)]) -> anyhow::Result<TempDir> {
    let dir = tempfile::tempdir().context("create temp git repo dir")?;
    run_git(dir.path(), &["init", "-b", "main"])?;
    run_git(dir.path(), &["config", "user.name", "Pacific Eval"])?;
    run_git(dir.path(), &["config", "user.email", "eval@pacific.local"])?;
    run_git(dir.path(), &["config", "commit.gpgsign", "false"])?;
    for (rel, body) in files {
        let full = dir.path().join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&full, body)?;
    }
    run_git(dir.path(), &["add", "."])?;
    run_git(dir.path(), &["commit", "-m", "initial eval seed"])?;
    Ok(dir)
}

/// Initialize a temp git repo AND a local bare remote `origin` with `main` pushed.
pub fn init_temp_git_repo_with_remote(
    files: &[(&str, &str)],
) -> anyhow::Result<(TempDir, TempDir)> {
    let bare = tempfile::tempdir().context("create temp bare remote dir")?;
    run_git(bare.path(), &["init", "--bare"])?;
    let work = init_temp_git_repo(files)?;
    let bare_str = bare.path().to_string_lossy().to_string();
    run_git(work.path(), &["remote", "add", "origin", &bare_str])?;
    run_git(work.path(), &["push", "-u", "origin", "main"])?;
    Ok((work, bare))
}

/// Measure serialized JSON payload byte length for token/payload accounting.
pub fn estimate_json_bytes<T: Serialize>(val: &T) -> u64 {
    serde_json::to_vec(val)
        .map(|v| v.len() as u64)
        .unwrap_or(0)
}

/// Mean value of a named metric across trials that reported it.
pub fn mean_metric(results: &[PairedTaskResult], upgraded: bool, key: &str) -> f64 {
    let mut sum = 0.0;
    let mut count = 0usize;
    for r in results {
        let arm = if upgraded { &r.upgraded } else { &r.baseline };
        if let Some(&v) = arm.metrics.get(key) {
            sum += v;
            count += 1;
        }
    }
    if count == 0 { 0.0 } else { sum / count as f64 }
}

/// Sum of a named metric across trials.
pub fn sum_metric(results: &[PairedTaskResult], upgraded: bool, key: &str) -> f64 {
    results
        .iter()
        .filter_map(|r| {
            let arm = if upgraded { &r.upgraded } else { &r.baseline };
            arm.metrics.get(key).copied()
        })
        .sum()
}

/// Pass rate filtered to a specific task category (empty returns 0.0).
pub fn category_pass_rate(results: &[PairedTaskResult], upgraded: bool, category: &str) -> f64 {
    let mut passed = 0usize;
    let mut total = 0usize;
    for r in results {
        if r.category == category {
            total += 1;
            let arm = if upgraded { &r.upgraded } else { &r.baseline };
            if arm.passed {
                passed += 1;
            }
        }
    }
    if total == 0 {
        0.0
    } else {
        passed as f64 / total as f64
    }
}

/// Mean turns across trials for either arm.
pub fn mean_turns(results: &[PairedTaskResult], upgraded: bool) -> f64 {
    if results.is_empty() {
        return 0.0;
    }
    let sum: f64 = results
        .iter()
        .map(|r| if upgraded { r.upgraded.turns } else { r.baseline.turns })
        .sum();
    sum / results.len() as f64
}
