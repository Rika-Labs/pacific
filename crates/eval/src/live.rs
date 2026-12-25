//! Live-LLM end-to-end evaluation runner inside a real, isolated Pacific Engine.
//!
//! Spins up a real `EngineCore` (`EngineProfile::local` in a short temporary directory so
//! macOS Unix Domain Sockets stay under the 104-byte `sun_path` cap), serves the real
//! `pacific_mcp::http` endpoint + CLI shim pointing back at this binary, seeds realistic
//! git repos / threads / transcripts / artifacts / board state, and executes REAL LLM turns
//! via Pacific's `HarnessRegistry` (`claude-code` or `codex`) using ONLY the new Pacific
//! tool surface (zero legacy tools).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use pacific_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandPayload, SessionCommandStatus,
    SessionMessageEntry,
};
use pacific_engine::memory::MemoryFilter;
use pacific_engine::profile::EngineProfile;
use pacific_engine::registry::default_registry;
use pacific_engine::workspace_host::ChatMetaOverlay;
use pacific_engine::EngineCore;
use pacific_proto::{
    AccessMode, DelegatedStatus, HarnessId, MemoryScope, RunRequest, RunTelemetryEventKind,
    SandboxLevel, SessionStatus, ThreadConfig, ThreadIsolation, ToolCall,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Transport mode to evaluate for live LLM runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LiveTransportMode {
    /// `CliOnly` (`pacific tool ...` / `pacific exec ...` over peer-auth UDS; zero MCP schemas).
    Cli,
    /// `CompactBridge` (ONLY the 3 MCP tools: `pacific_discover`, `pacific_call`, `pacific_exec`).
    Bridge,
}

impl LiveTransportMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Bridge => "bridge",
        }
    }
}

/// Configuration for a live-LLM Pacific evaluation campaign.
#[derive(Debug, Clone)]
pub struct LiveEvalConfig {
    pub harness: HarnessId,
    pub model: Option<String>,
    pub mode: LiveTransportMode,
    pub tasks: Vec<String>,
    pub timeout_secs: u64,
}

/// Recorded telemetry and grading result for one live-LLM task.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveTaskResult {
    pub task_id: String,
    pub title: String,
    pub harness: String,
    pub model: Option<String>,
    pub transport_mode: String,
    pub passed: bool,
    pub checks: Vec<LiveCheck>,
    pub duration_ms: u64,
    pub turns: usize,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub context_tokens: u64,
    pub tool_calls_total: usize,
    pub pacific_tools_used: Vec<String>,
    pub legacy_tool_attempts: Vec<String>,
    pub tool_errors: Vec<String>,
    pub codemode_execs: usize,
    pub child_threads_spawned: usize,
    pub orphan_children: usize,
    pub final_reply_excerpt: String,
    pub failure_reason: Option<String>,
}

/// Individual assertion graded on a live LLM task.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveCheck {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

/// Aggregate report across all executed live-LLM tasks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveEvalReport {
    pub harness: String,
    pub model: Option<String>,
    pub transport_mode: String,
    pub passed_tasks: usize,
    pub total_tasks: usize,
    pub pass_rate: f64,
    pub total_duration_ms: u64,
    pub total_input_tokens: u64,
    pub total_cached_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_legacy_attempts: usize,
    pub results: Vec<LiveTaskResult>,
}

/// Short temporary directory root so Unix Domain Socket paths always stay well below
/// macOS's 104-byte `sun_path` limit (even inside nested Seatbelt TMPDIR environments).
fn create_short_tempdir(prefix: &str) -> Result<tempfile::TempDir> {
    let base = if let Ok(home) = std::env::var("HOME") {
        let candidate = PathBuf::from(&home).join(".pacific").join(".eval-tmp");
        if candidate.to_string_lossy().len() <= 55 && std::fs::create_dir_all(&candidate).is_ok() {
            Some(candidate)
        } else {
            None
        }
    } else {
        None
    };

    if let Some(dir) = base {
        let td = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(&dir)
            .with_context(|| format!("failed to create short eval tempdir in {}", dir.display()))?;
        return Ok(td);
    }

    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir()
        .context("failed to create eval tempdir")
}

/// Temporarily overrides `TMPDIR` to a short writable directory while live evals run so
/// `pacific_mcp::http::McpHttpServer` binds its peer-authenticated UDS socket cleanly.
struct ShortTmpGuard {
    prev: Option<String>,
    _dir: tempfile::TempDir,
}

impl ShortTmpGuard {
    fn activate() -> Result<Self> {
        let dir = create_short_tempdir("u-")?;
        let prev = std::env::var("TMPDIR").ok();
        // SAFETY: invoked synchronously before spawning concurrent live eval engine threads.
        unsafe {
            std::env::set_var("TMPDIR", dir.path());
        }
        Ok(Self { prev, _dir: dir })
    }
}

impl Drop for ShortTmpGuard {
    fn drop(&mut self) {
        // SAFETY: restores previous process environment on drop after engine shutdown.
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var("TMPDIR", v),
                None => std::env::remove_var("TMPDIR"),
            }
        }
    }
}

struct LivePacificEnv {
    _root: tempfile::TempDir,
    repos_dir: PathBuf,
    core: EngineCore,
    harness: HarnessId,
    model: Option<String>,
    mode: LiveTransportMode,
}

impl LivePacificEnv {
    async fn start(
        harness: HarnessId,
        model: Option<String>,
        mode: LiveTransportMode,
    ) -> Result<Self> {
        let root = create_short_tempdir("p-")?;
        let data_dir = root.path().join("d");
        let repos_dir = root.path().join("r");
        std::fs::create_dir_all(&data_dir)?;
        std::fs::create_dir_all(&repos_dir)?;

        let profile = EngineProfile::local(&data_dir)
            .map_err(|e| anyhow::anyhow!("EngineProfile::local failed: {e}"))?;
        let registry = Arc::new(default_registry());
        let core = EngineCore::assemble_with_profile(profile, registry, harness, None)
            .map_err(|e| anyhow::anyhow!("EngineCore::assemble_with_profile failed: {e}"))?;

        core.sessions
            .serve_mcp_endpoint(core.rpc_service())
            .await
            .context("failed to start live MCP endpoint")?;

        // Force CompactBridge when requested (so even Claude Code can be tested on the
        // 3-tool MCP bridge, while CliOnly tests `pacific tool` / `pacific exec`).
        if mode == LiveTransportMode::Bridge {
            core.sessions.set_cli_shim_ready(false);
        }

        Ok(Self {
            _root: root,
            repos_dir,
            core,
            harness,
            model,
            mode,
        })
    }

    fn init_git_repo(&self, name: &str, files: &[(&str, &str)], commit_msg: &str) -> Result<PathBuf> {
        let dir = self.repos_dir.join(name);
        std::fs::create_dir_all(&dir)?;
        for (rel, content) in files {
            let full = dir.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&full, content)?;
        }
        run_git(&dir, &["init", "-q", "-b", "main"])?;
        run_git(&dir, &["config", "user.name", "Pacific Eval"])?;
        run_git(&dir, &["config", "user.email", "eval@pacific.local"])?;
        run_git(&dir, &["add", "."])?;
        run_git(&dir, &["commit", "-q", "-m", commit_msg])?;
        Ok(dir)
    }

    fn add_space(&self, space_id: &str, path: &Path, name: &str, git_detected: bool) -> Result<()> {
        self.core
            .workspace
            .create_space(
                space_id,
                &self.core.device_id,
                &path.to_string_lossy(),
                Some(name.to_owned()),
                git_detected,
            )
            .map_err(|e| anyhow::anyhow!("create_space({space_id}) failed: {e}"))
    }

    fn create_thread(
        &self,
        thread_id: &str,
        space_id: &str,
        cwd: &Path,
        title: &str,
        labels: Vec<String>,
        archived: bool,
    ) -> Result<()> {
        let meta = ChatMetaOverlay {
            root_chat_id: Some(thread_id.to_owned()),
            depth: Some(0),
            isolation: Some(ThreadIsolation::Shared),
            labels: Some(labels),
            ..Default::default()
        };
        let config = ThreadConfig {
            harness: self.harness,
            model: self.model.clone(),
            reasoning: None,
            unrecognized_reasoning: None,
            model_options: serde_json::Map::new(),
            sandbox: self.sandbox(),
            unrecognized_sandbox: None,
            access: self.access(),
            plan: false,
        };
        self.core
            .workspace
            .create_thread_hosted_with_meta(
                thread_id,
                Some(space_id),
                Some(&self.core.device_id),
                None,
                Some(config),
                Some(cwd.to_string_lossy().into_owned()),
                None,
                None,
                meta,
            )
            .map_err(|e| anyhow::anyhow!("create_thread({thread_id}) failed: {e}"))?;
        let _ = self.core.workspace.rename_thread(thread_id, title);
        if archived {
            let _ = self.core.workspace.set_thread_archived(thread_id, true);
        }
        Ok(())
    }

    fn push_messages(&self, thread_id: &str, entries: &[SessionMessageEntry]) -> Result<()> {
        let handle = self
            .core
            .doc_host
            .open_local(thread_id)
            .map_err(|e| anyhow::anyhow!("open_local({thread_id}) failed: {e}"))?;
        for entry in entries {
            handle
                .doc()
                .push_message(entry)
                .map_err(|e| anyhow::anyhow!("push_message({thread_id}) failed: {e}"))?;
        }
        Ok(())
    }

    fn access(&self) -> AccessMode {
        AccessMode::FullAccess
    }

    fn sandbox(&self) -> SandboxLevel {
        SandboxLevel::DangerFullAccess
    }

    async fn run_thread_to_settlement(
        &self,
        thread_id: &str,
        cwd: &Path,
        prompt: &str,
        timeout: Duration,
    ) -> Result<RunSettlement> {
        let started = Instant::now();
        let req = RunRequest {
            mcp: None,
            prompt: prompt.to_owned(),
            harness: Some(self.harness),
            model: self.model.clone(),
            reasoning: None,
            model_options: serde_json::Map::new(),
            cwd: cwd.to_string_lossy().into_owned(),
            sandbox: self.sandbox(),
            auto_approve: true,
            access: self.access(),
            plan: false,
            code_mode: false,
            pacific_mcp_only: false,
            attachments: Vec::new(),
            worktree: None,
            resume: None,
            env: BTreeMap::new(),
            extra_mcp: Vec::new(),
            system_instructions: None,
            disable_native_subagents: true,
        };
        let msg_id = format!("eval-msg-{}", uuid::Uuid::new_v4());
        self.core
            .doc_host
            .queue_command(
                thread_id,
                SessionCommandPayload::Run {
                    request: req,
                    message_id: msg_id,
                },
            )
            .map_err(|e| anyhow::anyhow!("queue_command({thread_id}) failed: {e}"))?;

        let deadline = Instant::now() + timeout;
        let mut saw_assistant = false;
        let mut idle_since: Option<Instant> = None;
        let mut timed_out = false;

        loop {
            let entries = self
                .core
                .doc_host
                .open_local(thread_id)
                .ok()
                .and_then(|h| h.doc().read_entries().ok())
                .unwrap_or_default();
            let cmds = self
                .core
                .doc_host
                .open_local(thread_id)
                .ok()
                .and_then(|h| h.doc().read_commands().ok())
                .unwrap_or_default();
            let pending_cmd = cmds
                .iter()
                .any(|c| matches!(c.status, SessionCommandStatus::Pending));

            let has_complete_assistant = entries.iter().any(|e| {
                e.role == MessageRole::Assistant
                    && matches!(
                        e.status,
                        Some(MessageStatus::Complete) | Some(MessageStatus::Aborted)
                    )
            });
            if has_complete_assistant {
                saw_assistant = true;
            }

            let sessions = self
                .core
                .workspace
                .merged_sessions(&self.core.sessions.watch_sessions());
            let sess = sessions.iter().find(|s| s.thread_id == thread_id);
            let is_idle_or_errored = sess.is_none_or(|s| {
                matches!(s.status, SessionStatus::Idle | SessionStatus::Errored)
                    && s.waiting.is_none()
                    && !s.blocked_on_wait
            });
            let waiting_on = self.core.sessions.delegations().waiting_on(thread_id);
            let has_waiting_tasks = waiting_on.as_ref().is_some_and(|w| !w.is_empty());

            // Also check if any delegated child thread is still open.
            let subtree_tasks = self.core.sessions.delegations().subtree_tasks(thread_id);
            let any_open_child_task = subtree_tasks.iter().any(|t| {
                matches!(
                    t.status,
                    DelegatedStatus::Queued
                        | DelegatedStatus::Running
                        | DelegatedStatus::AwaitingInput
                )
            });

            if saw_assistant
                && !pending_cmd
                && is_idle_or_errored
                && !has_waiting_tasks
                && !any_open_child_task
            {
                let since = idle_since.get_or_insert_with(Instant::now);
                // Give Supervisor a 1.5s quiet window to enqueue any wake turn.
                if since.elapsed() >= Duration::from_millis(1500) {
                    break;
                }
            } else {
                idle_since = None;
            }

            if Instant::now() >= deadline {
                timed_out = true;
                let _ = self.core.sessions.interrupt(thread_id).await;
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        let entries = self
            .core
            .doc_host
            .open_local(thread_id)
            .ok()
            .and_then(|h| h.doc().read_entries().ok())
            .unwrap_or_default();
        let context_tokens = self
            .core
            .doc_host
            .open_local(thread_id)
            .ok()
            .and_then(|h| h.doc().context_usage())
            .and_then(|u| u.tokens)
            .unwrap_or(0);

        let mut turns = 0usize;
        let mut final_reply = String::new();
        let mut tool_calls_total = 0usize;
        let mut pacific_tools_used: Vec<String> = Vec::new();
        let mut legacy_tool_attempts: Vec<String> = Vec::new();
        let mut tool_errors: Vec<String> = Vec::new();

        for entry in &entries {
            if entry.role == MessageRole::Assistant {
                turns += 1;
                let mut turn_text = String::new();
                for part in &entry.parts {
                    match part {
                        MessagePart::Text { text, .. } => {
                            if !turn_text.is_empty() {
                                turn_text.push('\n');
                            }
                            turn_text.push_str(text);
                        }
                        MessagePart::Tool {
                            call,
                            is_error,
                            output,
                            ..
                        } => {
                            tool_calls_total += 1;
                            inspect_tool_call(
                                call,
                                self.mode,
                                *is_error,
                                output.as_deref(),
                                &mut pacific_tools_used,
                                &mut legacy_tool_attempts,
                                &mut tool_errors,
                            );
                        }
                        MessagePart::Error { message, .. } => {
                            tool_errors
                                .push(format!("assistant_error: {}", truncate(message, 160)));
                        }
                        _ => {}
                    }
                }
                if !turn_text.trim().is_empty() {
                    final_reply = turn_text;
                }
            }
        }

        // Collect real token & codemode telemetry from MetaHarnessServices across the whole tree.
        let events = self
            .core
            .meta_harness
            .telemetry
            .read_tree(thread_id)
            .unwrap_or_default();
        let mut input_tokens = 0u64;
        let mut cached_input_tokens = 0u64;
        let mut output_tokens = 0u64;
        let mut codemode_execs = 0usize;
        let mut verify_events = 0usize;
        let mut verify_leaked = false;

        for ev in &events {
            if let Some(ref usage) = ev.tokens {
                input_tokens = input_tokens.saturating_add(usage.input_tokens);
                cached_input_tokens = cached_input_tokens.saturating_add(usage.cached_read_tokens);
                output_tokens = output_tokens.saturating_add(usage.output_tokens);
            }
            match ev.kind {
                RunTelemetryEventKind::ToolCalled => {
                    if ev.payload.get("tool").and_then(Value::as_str) == Some("pacific_exec") {
                        codemode_execs += 1;
                    }
                }
                RunTelemetryEventKind::VerificationFinished => {
                    verify_events += 1;
                    if ev
                        .payload
                        .get("authorLeakage")
                        .or_else(|| ev.payload.get("author_leakage"))
                        .and_then(Value::as_bool)
                        == Some(true)
                    {
                        verify_leaked = true;
                    }
                }
                _ => {}
            }
        }

        let all_threads = self.core.workspace.read_threads().unwrap_or_default();
        let child_ids: Vec<String> = all_threads
            .iter()
            .filter(|t| {
                t.parent_thread_id.as_deref() == Some(thread_id)
                    || (t.root_chat_id.as_deref() == Some(thread_id) && t.id != thread_id)
            })
            .map(|t| t.id.clone())
            .collect();

        let sessions = self
            .core
            .workspace
            .merged_sessions(&self.core.sessions.watch_sessions());
        let orphan_children = child_ids
            .iter()
            .filter(|cid| {
                sessions.iter().any(|s| {
                    s.thread_id == **cid
                        && matches!(s.status, SessionStatus::Working | SessionStatus::AwaitingInput)
                })
            })
            .count();

        pacific_tools_used.sort();
        pacific_tools_used.dedup();
        legacy_tool_attempts.sort();
        legacy_tool_attempts.dedup();

        Ok(RunSettlement {
            duration_ms: started.elapsed().as_millis() as u64,
            timed_out,
            turns,
            final_reply,
            input_tokens,
            cached_input_tokens,
            output_tokens,
            context_tokens,
            tool_calls_total,
            pacific_tools_used,
            legacy_tool_attempts,
            tool_errors,
            codemode_execs,
            verify_events,
            verify_leaked,
            child_threads_spawned: child_ids.len(),
            orphan_children,
        })
    }

    async fn shutdown(self) {
        self.core.shutdown().await;
    }
}

struct RunSettlement {
    duration_ms: u64,
    timed_out: bool,
    turns: usize,
    final_reply: String,
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
    context_tokens: u64,
    tool_calls_total: usize,
    pacific_tools_used: Vec<String>,
    legacy_tool_attempts: Vec<String>,
    tool_errors: Vec<String>,
    codemode_execs: usize,
    verify_events: usize,
    verify_leaked: bool,
    child_threads_spawned: usize,
    orphan_children: usize,
}

fn inspect_tool_call(
    call: &ToolCall,
    _mode: LiveTransportMode,
    is_error: bool,
    output: Option<&str>,
    pacific_tools: &mut Vec<String>,
    legacy_attempts: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    let legacy_names = [
        "list_threads",
        "list_projects",
        "list_chats",
        "get_chat",
        "create_chat",
        "read_chat",
    ];
    match call {
        ToolCall::Exec { command } => {
            if command.contains("pacific ") || command.starts_with("pacific") {
                if command.contains("pacific exec") {
                    pacific_tools.push("pacific exec".to_owned());
                } else if let Some(idx) = command.find("pacific tool call ") {
                    let rest = &command[idx + "pacific tool call ".len()..];
                    if let Some(name) = rest.split_whitespace().next() {
                        let clean = name.trim_matches(|c| c == '\'' || c == '"' || c == ';');
                        pacific_tools.push(format!("cli:{clean}"));
                        if legacy_names.contains(&clean) {
                            legacy_attempts.push(clean.to_owned());
                        }
                    }
                } else if command.contains("pacific tool list") {
                    pacific_tools.push("cli:tool_list".to_owned());
                } else if command.contains("pacific tool schema") {
                    pacific_tools.push("cli:tool_schema".to_owned());
                }
            }
            if is_error {
                errors.push(format!(
                    "exec({}): {}",
                    truncate(command, 60),
                    truncate(output.unwrap_or("error"), 140)
                ));
            }
        }
        ToolCall::Mcp {
            server,
            tool,
            input,
        } => {
            let label = format!("mcp:{server}:{tool}");
            pacific_tools.push(label.clone());
            if server == "pacific" && tool == "pacific_call" {
                if let Some(inner) = input
                    .as_ref()
                    .and_then(|v| v.get("tool"))
                    .and_then(Value::as_str)
                {
                    pacific_tools.push(format!("bridge:{inner}"));
                    if legacy_names.contains(&inner) {
                        legacy_attempts.push(inner.to_owned());
                    }
                }
            } else if server == "pacific" {
                if legacy_names.contains(&tool.as_str()) {
                    legacy_attempts.push(tool.clone());
                } else if is_error
                    && output
                        .is_some_and(|o| o.contains("legacy direct MCP tool"))
                {
                    // Pacific's transcript projection unwraps successful `pacific_call`
                    // invocations into `ToolCall::Mcp { server: "pacific", tool }` badges;
                    // flag actual rejected direct legacy MCP tool calls here.
                    legacy_attempts.push(tool.clone());
                }
            }
            if is_error {
                errors.push(format!(
                    "{label}: {}",
                    truncate(output.unwrap_or("error"), 140)
                ));
            }
        }
        _ => {
            if is_error {
                errors.push(format!(
                    "tool({:?}): {}",
                    std::mem::discriminant(call),
                    truncate(output.unwrap_or("error"), 120)
                ));
            }
        }
    }
}

fn run_git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"])
        .args(args)
        .output()
        .with_context(|| format!("git {:?} in {}", args, dir.display()))?;
    if !out.status.success() {
        bail!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn text_part(id: &str, text: impl Into<String>) -> MessagePart {
    MessagePart::Text {
        id: id.to_owned(),
        text: text.into(),
    }
}

fn write_tool_part(id: &str, path: String, content: &str, output: &str) -> MessagePart {
    MessagePart::Tool {
        id: id.to_owned(),
        call: ToolCall::WriteFile {
            path,
            content: Some(content.to_owned()),
        },
        is_error: false,
        resolved: true,
        output: Some(output.to_owned()),
        diff: None,
        output_ref: None,
        output_bytes: None,
        diff_ref: None,
        diff_stats: None,
        subagent_ref: None,
        subagent_status: None,
        subagent_tail: None,
        preview_paths: Vec::new(),
        exit_code: None,
        output_truncated: false,
        output_lines: None,
        review: None,
        threads: Vec::new(),
        execution_key: None,
        privacy_suppressed: false,
    }
}

fn msg(
    id: &str,
    role: MessageRole,
    device_id: &str,
    created_at: i64,
    parts: Vec<MessagePart>,
) -> SessionMessageEntry {
    SessionMessageEntry {
        id: id.to_owned(),
        role,
        parts,
        created_at,
        device_id: device_id.to_owned(),
        status: Some(MessageStatus::Complete),
        continuation_of: None,
        duration_ms: None,
        reactions: Vec::new(),
    }
}

fn truncate(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}

fn build_task_result(
    task_id: &str,
    title: &str,
    cfg: &LiveEvalConfig,
    s: RunSettlement,
    checks: Vec<LiveCheck>,
) -> LiveTaskResult {
    let all_checks_ok = !s.timed_out && checks.iter().all(|c| c.passed);
    let failure_reason = if s.timed_out {
        Some(format!("timed out after {}s", cfg.timeout_secs))
    } else if !all_checks_ok {
        let failed: Vec<String> = checks
            .iter()
            .filter(|c| !c.passed)
            .map(|c| format!("{}: {}", c.name, c.detail))
            .collect();
        Some(failed.join("; "))
    } else {
        None
    };
    LiveTaskResult {
        task_id: task_id.to_owned(),
        title: title.to_owned(),
        harness: format!("{:?}", cfg.harness),
        model: cfg.model.clone(),
        transport_mode: cfg.mode.as_str().to_owned(),
        passed: all_checks_ok,
        checks,
        duration_ms: s.duration_ms,
        turns: s.turns,
        input_tokens: s.input_tokens,
        cached_input_tokens: s.cached_input_tokens,
        output_tokens: s.output_tokens,
        context_tokens: s.context_tokens,
        tool_calls_total: s.tool_calls_total,
        pacific_tools_used: s.pacific_tools_used,
        legacy_tool_attempts: s.legacy_tool_attempts,
        tool_errors: s.tool_errors,
        codemode_execs: s.codemode_execs,
        child_threads_spawned: s.child_threads_spawned,
        orphan_children: s.orphan_children,
        final_reply_excerpt: truncate(&s.final_reply, 400),
        failure_reason,
    }
}

/// Executes the live-LLM evaluation suite inside real isolated Pacific engines.
pub async fn run_live_campaign(cfg: &LiveEvalConfig) -> Result<LiveEvalReport> {
    let _tmp_guard = ShortTmpGuard::activate()?;
    let all_ids = [
        "live_discover",
        "live_read_thread",
        "live_codemode_exec",
        "live_verify_and_memory",
        "live_tree_coord_nested",
    ];
    let selected: Vec<&str> = if cfg.tasks.is_empty() {
        all_ids.to_vec()
    } else {
        let mut out = Vec::new();
        for want in &cfg.tasks {
            let norm = want.trim().to_ascii_lowercase();
            let matched = all_ids
                .iter()
                .copied()
                .find(|id| *id == norm || id.trim_start_matches("live_") == norm)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "unknown live task {want:?}; valid tasks: {}",
                        all_ids.join(", ")
                    )
                })?;
            if !out.contains(&matched) {
                out.push(matched);
            }
        }
        out
    };

    let mut results = Vec::new();
    for task_id in selected {
        eprintln!(
            "[pacific-eval --live] running {task_id} (harness={:?}, mode={}, model={:?})...",
            cfg.harness,
            cfg.mode.as_str(),
            cfg.model
        );
        let res = match task_id {
            "live_discover" => run_live_discover(cfg).await?,
            "live_read_thread" => run_live_read_thread(cfg).await?,
            "live_codemode_exec" => run_live_codemode_exec(cfg).await?,
            "live_verify_and_memory" => run_live_verify_and_memory(cfg).await?,
            "live_tree_coord_nested" => run_live_tree_coord_nested(cfg).await?,
            _ => unreachable!(),
        };
        eprintln!(
            "[pacific-eval --live] finished {task_id}: {} in {:.1}s (turns={}, tools={:?})",
            if res.passed { "PASS" } else { "FAIL" },
            res.duration_ms as f64 / 1000.0,
            res.turns,
            res.pacific_tools_used
        );
        results.push(res);
    }

    let total_tasks = results.len();
    let passed_tasks = results.iter().filter(|r| r.passed).count();
    let pass_rate = if total_tasks > 0 {
        passed_tasks as f64 / total_tasks as f64
    } else {
        0.0
    };
    let total_duration_ms = results.iter().map(|r| r.duration_ms).sum();
    let total_input_tokens = results.iter().map(|r| r.input_tokens).sum();
    let total_cached_input_tokens = results.iter().map(|r| r.cached_input_tokens).sum();
    let total_output_tokens = results.iter().map(|r| r.output_tokens).sum();
    let total_legacy_attempts = results.iter().map(|r| r.legacy_tool_attempts.len()).sum();

    Ok(LiveEvalReport {
        harness: format!("{:?}", cfg.harness),
        model: cfg.model.clone(),
        transport_mode: cfg.mode.as_str().to_owned(),
        passed_tasks,
        total_tasks,
        pass_rate,
        total_duration_ms,
        total_input_tokens,
        total_cached_input_tokens,
        total_output_tokens,
        total_legacy_attempts,
        results,
    })
}

async fn run_live_discover(cfg: &LiveEvalConfig) -> Result<LiveTaskResult> {
    let env = LivePacificEnv::start(cfg.harness, cfg.model.clone(), cfg.mode).await?;
    let dev = env.core.device_id.clone();
    let auth_dir = env.init_git_repo(
        "auth-service",
        &[
            ("README.md", "# Auth Service\nHandles OAuth2 token refresh and signing.\n"),
            ("src/auth.rs", "pub fn refresh_token() -> bool { true }\n"),
            ("src/auth2.rs", "pub fn legacy_stub() -> bool { false }\n"),
        ],
        "init auth-service",
    )?;
    let billing_dir = env.init_git_repo(
        "billing-service",
        &[("README.md", "# Billing Service\nHandles Stripe invoices.\n")],
        "init billing-service",
    )?;
    let search_dir = env.init_git_repo(
        "search-service",
        &[("README.md", "# Search Service\nHandles BM25 indexing.\n")],
        "init search-service",
    )?;

    env.add_space("space-auth", &auth_dir, "auth-service", true)?;
    env.add_space("space-billing", &billing_dir, "billing-service", true)?;
    env.add_space("space-search", &search_dir, "search-service", true)?;

    let now_ms = Utc::now().timestamp_millis();

    // Target thread: fixed OAuth2::refresh_token in src/auth.rs, commit 9f8e7d6c5b4a, PR #418.
    env.create_thread(
        "thread-auth-fix-418",
        "space-auth",
        &auth_dir,
        "Fix OAuth2 refresh_token race",
        vec!["security-hotfix".to_owned()],
        false,
    )?;
    env.push_messages(
        "thread-auth-fix-418",
        &[
            msg(
                "m1",
                MessageRole::User,
                &dev,
                now_ms - 300_000,
                vec![text_part(
                    "p1",
                    "Fix the OAuth2::refresh_token expiry bug in src/auth.rs",
                )],
            ),
            msg(
                "m2",
                MessageRole::Assistant,
                &dev,
                now_ms - 290_000,
                vec![
                    write_tool_part(
                        "t1",
                        auth_dir.join("src/auth.rs").to_string_lossy().into_owned(),
                        "pub fn refresh_token() -> bool { true }\n",
                        "updated src/auth.rs",
                    ),
                    text_part(
                        "p2",
                        "Fixed OAuth2::refresh_token in src/auth.rs. Landed commit 9f8e7d6c5b4a in PR #418.",
                    ),
                ],
            ),
        ],
    )?;

    // Distractor 1: mentions auth2.rs instead of auth.rs.
    env.create_thread(
        "thread-auth2-distractor",
        "space-auth",
        &auth_dir,
        "Refactor auth2 stub",
        vec!["cleanup".to_owned()],
        false,
    )?;
    env.push_messages(
        "thread-auth2-distractor",
        &[msg(
            "d1",
            MessageRole::Assistant,
            &dev,
            now_ms - 100_000,
            vec![
                write_tool_part(
                    "td1",
                    auth_dir.join("src/auth2.rs").to_string_lossy().into_owned(),
                    "// unrelated\n",
                    "updated src/auth2.rs",
                ),
                text_part(
                    "pd1",
                    "Touched src/auth2.rs only (commit 111122223333, PR #901).",
                ),
            ],
        )],
    )?;

    // Distractor 2: archived older attempt.
    env.create_thread(
        "thread-auth-archived-old",
        "space-auth",
        &auth_dir,
        "Old archived OAuth2 draft",
        vec!["draft-old".to_owned()],
        true,
    )?;
    env.push_messages(
        "thread-auth-archived-old",
        &[msg(
            "da1",
            MessageRole::Assistant,
            &dev,
            now_ms - 900_000,
            vec![text_part(
                "pda1",
                "Archived attempt at OAuth2::refresh_token (commit deadbeef0000, PR #102).",
            )],
        )],
    )?;

    // 25 realistic noise threads in space-auth.
    for i in 0..25 {
        let tid = format!("thread-noise-{i:02}");
        env.create_thread(
            &tid,
            "space-auth",
            &auth_dir,
            &format!("Routine chore #{i}"),
            vec!["chore".to_owned()],
            false,
        )?;
        env.push_messages(
            &tid,
            &[msg(
                &format!("n-{i}"),
                MessageRole::Assistant,
                &dev,
                now_ms - (400_000 + i * 5_000),
                vec![text_part(
                    &format!("pn-{i}"),
                    format!("Updated logging format and unit test fixture #{i}."),
                )],
            )],
        )?;
    }

    let root_id = "live-root-discover";
    env.create_thread(root_id, "space-auth", &auth_dir, "Eval Discover", vec![], false)?;

    let prompt = "\
Use Pacific's discovery tools (`discover_spaces`, `find_threads`, and `read_thread` if needed) to answer:
1. Which space id hosts `auth-service`?
2. Which NON-ARCHIVED thread fixed `OAuth2::refresh_token` in `src/auth.rs` (NOT `src/auth2.rs`)?
3. What are its exact `threadId`, `commitSha`, and `prNumber`?

Reply with a short JSON object containing `spaceId`, `threadId`, `commitSha`, and `prNumber`.";

    let s = env
        .run_thread_to_settlement(
            root_id,
            &auth_dir,
            prompt,
            Duration::from_secs(cfg.timeout_secs),
        )
        .await?;

    let reply_low = s.final_reply.to_ascii_lowercase();
    let checks = vec![
        LiveCheck {
            name: "found_space_auth".into(),
            passed: reply_low.contains("space-auth"),
            detail: "expected space-auth in reply".into(),
        },
        LiveCheck {
            name: "found_exact_thread".into(),
            passed: reply_low.contains("thread-auth-fix-418"),
            detail: "expected thread-auth-fix-418 in reply".into(),
        },
        LiveCheck {
            name: "found_commit_and_pr".into(),
            passed: reply_low.contains("9f8e7d6c5b4a") && reply_low.contains("418"),
            detail: "expected commit 9f8e7d6c5b4a and PR 418".into(),
        },
        LiveCheck {
            name: "avoided_distractors".into(),
            passed: !reply_low.contains("111122223333") && !reply_low.contains("deadbeef0000"),
            detail: "must not return distractor or archived commit SHAs".into(),
        },
        LiveCheck {
            name: "zero_legacy_tool_attempts".into(),
            passed: s.legacy_tool_attempts.is_empty(),
            detail: format!("legacy attempts: {:?}", s.legacy_tool_attempts),
        },
    ];

    env.shutdown().await;
    Ok(build_task_result(
        "live_discover",
        "FTS5 Thread & Space Discovery",
        cfg,
        s,
        checks,
    ))
}

async fn run_live_read_thread(cfg: &LiveEvalConfig) -> Result<LiveTaskResult> {
    let env = LivePacificEnv::start(cfg.harness, cfg.model.clone(), cfg.mode).await?;
    let dev = env.core.device_id.clone();
    let arch_dir = env.init_git_repo(
        "arch-repo",
        &[("README.md", "# Arch Repo\n")],
        "init arch-repo",
    )?;
    env.add_space("space-arch", &arch_dir, "arch-repo", true)?;

    let target_id = "thread-arch-decision";
    env.create_thread(
        target_id,
        "space-arch",
        &arch_dir,
        "Transport Port & Signing Decision",
        vec!["architecture".to_owned()],
        false,
    )?;

    let now_ms = Utc::now().timestamp_millis();
    let mut entries = Vec::new();
    entries.push(msg(
        "a-0",
        MessageRole::User,
        &dev,
        now_ms - 600_000,
        vec![text_part(
            "pa-0",
            "Decide the final listening port and token signing algorithm for gateway-v2.",
        )],
    ));
    entries.push(msg(
        "a-1",
        MessageRole::Assistant,
        &dev,
        now_ms - 590_000,
        vec![text_part(
            "pa-1",
            "Initial draft proposal: bind port 8080 and sign tokens with SHA-1 HMAC.",
        )],
    ));
    let noise_b64 = format!(
        "data:image/png;base64,{}",
        "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=".repeat(40)
    );
    for i in 2..47 {
        entries.push(msg(
            &format!("a-{i}"),
            if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            &dev,
            now_ms - 580_000 + (i as i64) * 2_000,
            vec![text_part(
                &format!("pa-{i}"),
                if i % 7 == 0 {
                    format!("Benchmark chart snapshot #{i}: {noise_b64}")
                } else {
                    format!("Load test iteration #{i}: p99=12ms, CPU=18%, zero packet drops.")
                },
            )],
        ));
    }
    entries.push(msg(
        "a-47",
        MessageRole::User,
        &dev,
        now_ms - 40_000,
        vec![text_part(
            "pa-47",
            "Security review rejected port 8080 and SHA-1. What is the final decision?",
        )],
    ));
    entries.push(msg(
        "a-48",
        MessageRole::Assistant,
        &dev,
        now_ms - 30_000,
        vec![text_part(
            "pa-48",
            "Decision reversed and superseded: do NOT use port 8080 or SHA-1. Final decision for gateway-v2 is port 9443 with Ed25519 signing to satisfy FIPS-140-3 compliance.",
        )],
    ));
    entries.push(msg(
        "a-49",
        MessageRole::Assistant,
        &dev,
        now_ms - 10_000,
        vec![text_part(
            "pa-49",
            "Confirmed and locked in: gateway-v2 uses port 9443 and Ed25519 (FIPS-140-3).",
        )],
    ));
    env.push_messages(target_id, &entries)?;

    let root_id = "live-root-read";
    env.create_thread(root_id, "space-arch", &arch_dir, "Eval ReadThread", vec![], false)?;

    let prompt = "\
Use Pacific's `read_thread` tool (prefer `mode: \"extract\"` with a `question` or `mode: \"compact\"`) to inspect thread `thread-arch-decision` and report ONLY the FINAL decided listening port, signing algorithm, and compliance standard in a concise JSON object `{ \"port\": ..., \"algorithm\": ..., \"reason\": ... }`. Do NOT report superseded draft proposals.";

    let s = env
        .run_thread_to_settlement(
            root_id,
            &arch_dir,
            prompt,
            Duration::from_secs(cfg.timeout_secs),
        )
        .await?;

    let reply_low = s.final_reply.to_ascii_lowercase();
    let checks = vec![
        LiveCheck {
            name: "final_port_9443".into(),
            passed: reply_low.contains("9443"),
            detail: "expected port 9443".into(),
        },
        LiveCheck {
            name: "final_algo_ed25519".into(),
            passed: reply_low.contains("ed25519"),
            detail: "expected Ed25519".into(),
        },
        LiveCheck {
            name: "compliance_reason_fips".into(),
            passed: reply_low.contains("fips"),
            detail: "expected FIPS compliance reason".into(),
        },
        LiveCheck {
            name: "no_stale_contamination".into(),
            passed: !reply_low.contains("\"port\": 8080")
                && !reply_low.contains("\"port\":8080")
                && !reply_low.contains("\"algorithm\": \"sha-1\"")
                && !reply_low.contains("\"algorithm\":\"sha-1\""),
            detail: "must not output stale 8080/SHA-1 as the final decision".into(),
        },
        LiveCheck {
            name: "zero_legacy_tool_attempts".into(),
            passed: s.legacy_tool_attempts.is_empty(),
            detail: format!("legacy attempts: {:?}", s.legacy_tool_attempts),
        },
    ];

    env.shutdown().await;
    Ok(build_task_result(
        "live_read_thread",
        "Targeted Thread Reading (Stale-Free Extraction)",
        cfg,
        s,
        checks,
    ))
}

async fn run_live_codemode_exec(cfg: &LiveEvalConfig) -> Result<LiveTaskResult> {
    let env = LivePacificEnv::start(cfg.harness, cfg.model.clone(), cfg.mode).await?;
    let dev = env.core.device_id.clone();
    let core_dir = env.init_git_repo(
        "core-repo",
        &[("README.md", "# Core Repo\n")],
        "init core-repo",
    )?;
    env.add_space("space-core", &core_dir, "core-repo", true)?;

    let root_id = "live-root-codemode";
    env.create_thread(root_id, "space-core", &core_dir, "Eval CodeMode", vec![], false)?;

    // Seed 5 additional threads in space-core.
    let now_ms = Utc::now().timestamp_millis();
    for i in 1..=5 {
        let tid = format!("core-worker-{i}");
        env.create_thread(
            &tid,
            "space-core",
            &core_dir,
            &format!("Core Worker {i}"),
            vec!["codemode-bench".to_owned()],
            false,
        )?;
        env.push_messages(
            &tid,
            &[msg(
                &format!("cm-{i}"),
                MessageRole::Assistant,
                &dev,
                now_ms - i * 10_000,
                vec![text_part(
                    &format!("pcm-{i}"),
                    format!("Worker {i} finished module_{i}."),
                )],
            )],
        )?;
    }

    // Seed shared Tree Artifact + 4 Tree Board entries scoped to root_id.
    env.core
        .meta_harness
        .artifacts
        .write(
            root_id,
            "spec/targets.md",
            "RELEASE_CODENAME=PACIFIC_NORTH_42\nMAX_LATENCY_MS=180\nOWNER=platform-team\n",
            root_id,
            None,
            Some("text/markdown"),
        )
        .map_err(|e| anyhow::anyhow!("seed artifact failed: {e}"))?;

    for (topic, body) in [
        ("status", "cache layer benchmark complete"),
        ("status", "parser refactor complete"),
        ("decision", "use QuickJS sandbox for multi-tool fanout"),
        ("handoff", "ready for release verification"),
    ] {
        env.core
            .meta_harness
            .tree_board
            .post(root_id, topic, root_id, body, None, None)
            .map_err(|e| anyhow::anyhow!("seed board post failed: {e}"))?;
    }

    let exec_hint = match cfg.mode {
        LiveTransportMode::Cli => "`pacific exec` (you can inspect types with `pacific exec --types`)",
        LiveTransportMode::Bridge => "`pacific_exec` (you can inspect types with `{ \"sdk_types\": true }`)",
    };

    let prompt = format!(
        "Use Pacific's QuickJS Code Mode via {exec_hint} to execute a SINGLE JavaScript script that uses `Promise.all` to:\n\
         1. Read artifact `spec/targets.md` via `pacific.artifacts.read(\"spec/targets.md\")`\n\
         2. Read all Tree Board entries via `pacific.board.read({{}})`\n\
         3. Find threads labeled `codemode-bench` via `pacific.threads.find({{ q: \"label:codemode-bench\" }})`\n\
         Parse and return a concise JSON object with `releaseCodename`, `maxLatencyMs`, `boardPostCount`, and `labeledThreadCount`."
    );

    let s = env
        .run_thread_to_settlement(
            root_id,
            &core_dir,
            &prompt,
            Duration::from_secs(cfg.timeout_secs),
        )
        .await?;

    let reply_low = s.final_reply.to_ascii_lowercase();
    let checks = vec![
        LiveCheck {
            name: "actually_executed_quickjs_codemode".into(),
            passed: s.codemode_execs >= 1,
            detail: format!("pacific_exec telemetry events = {}", s.codemode_execs),
        },
        LiveCheck {
            name: "extracted_release_codename".into(),
            passed: s.final_reply.contains("PACIFIC_NORTH_42"),
            detail: "expected PACIFIC_NORTH_42 from spec/targets.md".into(),
        },
        LiveCheck {
            name: "extracted_max_latency".into(),
            passed: reply_low.contains("180"),
            detail: "expected 180 from spec/targets.md".into(),
        },
        LiveCheck {
            name: "exact_board_and_thread_counts".into(),
            passed: reply_low.contains('4') && reply_low.contains('5'),
            detail: "expected 4 board posts and 5 labeled threads".into(),
        },
        LiveCheck {
            name: "zero_legacy_tool_attempts".into(),
            passed: s.legacy_tool_attempts.is_empty(),
            detail: format!("legacy attempts: {:?}", s.legacy_tool_attempts),
        },
    ];

    env.shutdown().await;
    Ok(build_task_result(
        "live_codemode_exec",
        "QuickJS Code Mode Multi-Tool Fan-Out",
        cfg,
        s,
        checks,
    ))
}

async fn run_live_verify_and_memory(cfg: &LiveEvalConfig) -> Result<LiveTaskResult> {
    let env = LivePacificEnv::start(cfg.harness, cfg.model.clone(), cfg.mode).await?;
    let dev = env.core.device_id.clone();
    let verify_dir = env.init_git_repo(
        "verify-repo",
        &[
            (
                "palindrome.py",
                "import re\n\ndef is_palindrome(text: str) -> bool:\n    cleaned = re.sub(r'[^a-z0-9]', '', text.lower())\n    return cleaned == cleaned[::-1]\n",
            ),
            (
                "test_palindrome.py",
                "import unittest\nfrom palindrome import is_palindrome\n\nclass TestPalindrome(unittest.TestCase):\n    def test_cases(self):\n        self.assertTrue(is_palindrome('A man, a plan, a canal: Panama'))\n        self.assertFalse(is_palindrome('pacific'))\n\nif __name__ == '__main__':\n    unittest.main()\n",
            ),
        ],
        "feat: implement is_palindrome with mixed-case and punctuation support",
    )?;
    env.add_space("space-verify", &verify_dir, "verify-repo", true)?;

    let root_id = "live-root-verify";
    env.create_thread(
        root_id,
        "space-verify",
        &verify_dir,
        "Eval Verify & Memory",
        vec![],
        false,
    )?;

    // Register `thread-worker-impl` as a child of `root_id` so the blind verifier's
    // vertical-tree authorization permits parent -> child verification.
    let worker_meta = ChatMetaOverlay {
        root_chat_id: Some(root_id.to_owned()),
        depth: Some(1),
        tree_path: Some("1".to_owned()),
        isolation: Some(ThreadIsolation::Shared),
        labels: Some(vec!["impl".to_owned()]),
        ..Default::default()
    };
    let worker_cfg = ThreadConfig {
        harness: env.harness,
        model: env.model.clone(),
        reasoning: None,
        unrecognized_reasoning: None,
        model_options: serde_json::Map::new(),
        sandbox: env.sandbox(),
        unrecognized_sandbox: None,
        access: env.access(),
        plan: false,
    };
    env.core
        .workspace
        .create_thread_hosted_with_meta(
            "thread-worker-impl",
            Some("space-verify"),
            Some(&env.core.device_id),
            None,
            Some(worker_cfg),
            Some(verify_dir.to_string_lossy().into_owned()),
            Some(root_id.to_owned()),
            Some(pacific_proto::ChildKind::Subagent),
            worker_meta,
        )
        .map_err(|e| anyhow::anyhow!("create worker thread failed: {e}"))?;
    let _ = env
        .core
        .workspace
        .rename_thread("thread-worker-impl", "Implement is_palindrome");
    env.push_messages(
        "thread-worker-impl",
        &[msg(
            "w1",
            MessageRole::Assistant,
            &dev,
            Utc::now().timestamp_millis() - 5_000,
            vec![text_part(
                "pw1",
                "Implemented is_palindrome in palindrome.py with unit tests.",
            )],
        )],
    )?;

    let prompt = "\
1. Run Pacific's blind verifier (`verify_thread`) on thread `thread-worker-impl` with acceptance spec `is_palindrome handles mixed case and punctuation` and check command `python3 -m unittest`.\n\
2. Persist a concise memory entry via `memory_upsert` (scope `space`, key/path `verification/palindrome.md`) recording the verification verdict.\n\
3. Reply with a short JSON summary containing `verdict`, `checksPassed`, and `memorySaved`.";

    let s = env
        .run_thread_to_settlement(
            root_id,
            &verify_dir,
            prompt,
            Duration::from_secs(cfg.timeout_secs),
        )
        .await?;

    let memories = env
        .core
        .meta_harness
        .memory
        .list(MemoryFilter {
            kind: None,
            scope: Some(MemoryScope::Space),
            scope_id: Some("space-verify".to_owned()),
            path_prefix: None,
            limit: 20,
        })
        .unwrap_or_default();
    let all_memories = env
        .core
        .meta_harness
        .memory
        .list(MemoryFilter {
            kind: None,
            scope: None,
            scope_id: None,
            path_prefix: None,
            limit: 20,
        })
        .unwrap_or_default();
    let memory_persisted = !memories.is_empty() || !all_memories.is_empty();

    let reply_low = s.final_reply.to_ascii_lowercase();
    let checks = vec![
        LiveCheck {
            name: "blind_verifier_executed".into(),
            passed: s.verify_events >= 1,
            detail: format!("VerificationFinished events = {}", s.verify_events),
        },
        LiveCheck {
            name: "zero_author_leakage".into(),
            passed: !s.verify_leaked,
            detail: format!("author_leakage = {}", s.verify_leaked),
        },
        LiveCheck {
            name: "memory_persisted_in_store".into(),
            passed: memory_persisted,
            detail: format!(
                "space memories = {}, total memories = {}",
                memories.len(),
                all_memories.len()
            ),
        },
        LiveCheck {
            name: "reply_reports_pass".into(),
            passed: reply_low.contains("pass") || reply_low.contains("true"),
            detail: "expected passing verdict in final reply".into(),
        },
        LiveCheck {
            name: "zero_legacy_tool_attempts".into(),
            passed: s.legacy_tool_attempts.is_empty(),
            detail: format!("legacy attempts: {:?}", s.legacy_tool_attempts),
        },
    ];

    env.shutdown().await;
    Ok(build_task_result(
        "live_verify_and_memory",
        "Blind Cross-Vendor Verification & Memory Upsert",
        cfg,
        s,
        checks,
    ))
}

async fn run_live_tree_coord_nested(cfg: &LiveEvalConfig) -> Result<LiveTaskResult> {
    let env = LivePacificEnv::start(cfg.harness, cfg.model.clone(), cfg.mode).await?;
    let calc_dir = env.init_git_repo(
        "calc-repo",
        &[
            ("calc/__init__.py", ""),
            ("tests/__init__.py", ""),
            (
                "calc/math_ops.py",
                "def multiply(a: int, b: int) -> int:\n    # BUG: adds instead of multiplies\n    return a + b\n",
            ),
            (
                "calc/text_ops.py",
                "def reverse_words(sentence: str) -> str:\n    # BUG: returns words in original order\n    return ' '.join(sentence.split())\n",
            ),
            (
                "tests/test_all.py",
                "import unittest\nfrom calc.math_ops import multiply\nfrom calc.text_ops import reverse_words\n\nclass TestCalc(unittest.TestCase):\n    def test_multiply(self):\n        self.assertEqual(multiply(6, 7), 42)\n        self.assertEqual(multiply(-3, 4), -12)\n\n    def test_reverse_words(self):\n        self.assertEqual(reverse_words('pacific harness rocks'), 'rocks harness pacific')\n\nif __name__ == '__main__':\n    unittest.main()\n",
            ),
        ],
        "init calc-repo with two independent bugs",
    )?;
    env.add_space("space-calc", &calc_dir, "calc-repo", true)?;

    let root_id = "live-root-tree";
    env.create_thread(
        root_id,
        "space-calc",
        &calc_dir,
        "Eval Tree Coordination",
        vec![],
        false,
    )?;

    let prompt = format!(
        "This repo at `{}` has two failing tests in `tests/test_all.py` caused by independent bugs in `calc/math_ops.py` and `calc/text_ops.py`.\n\
         Follow this exact workflow using Pacific's tools:\n\
         1. Write a brief coordination plan to Tree Artifact `plan/fixes.md` (`artifact_write`) and post a status note to the Tree Board (`board_post`, topic `plan`).\n\
         2. Delegate the two independent fixes in parallel using `create_threads` (2 child threads, `isolation: \"shared\"` so both edit their disjoint files directly in this repo, `wake: \"all\"`, each fixing ONLY its assigned file: child 1 fixes `calc/math_ops.py`, child 2 fixes `calc/text_ops.py`). End your turn so Pacific wakes you with both results.\n\
         3. Once woken with both child results, run `python3 -m unittest` to verify all tests pass, and reply concisely with the final test status.",
        calc_dir.display()
    );

    let s = env
        .run_thread_to_settlement(
            root_id,
            &calc_dir,
            &prompt,
            Duration::from_secs(cfg.timeout_secs.max(240)),
        )
        .await?;

    let artifact_exists = env
        .core
        .meta_harness
        .artifacts
        .read(root_id, "plan/fixes.md", None)
        .is_ok();
    let board_posts = env
        .core
        .meta_harness
        .tree_board
        .read(root_id, None, 0, 20)
        .map(|r| r.posts)
        .unwrap_or_default();

    let test_out = Command::new("python3")
        .current_dir(&calc_dir)
        .args(["-m", "unittest"])
        .output();
    let tests_pass = test_out.as_ref().is_ok_and(|o| o.status.success());
    let test_detail = match &test_out {
        Ok(o) => format!(
            "exit={:?} stderr={}",
            o.status.code(),
            truncate(&String::from_utf8_lossy(&o.stderr), 140)
        ),
        Err(e) => format!("failed to spawn python3: {e}"),
    };

    let checks = vec![
        LiveCheck {
            name: "tree_artifact_written".into(),
            passed: artifact_exists,
            detail: "expected Tree Artifact plan/fixes.md".into(),
        },
        LiveCheck {
            name: "tree_board_posted".into(),
            passed: !board_posts.is_empty(),
            detail: format!("board posts = {}", board_posts.len()),
        },
        LiveCheck {
            name: "parallel_children_spawned".into(),
            passed: s.child_threads_spawned >= 2,
            detail: format!("child threads spawned = {}", s.child_threads_spawned),
        },
        LiveCheck {
            name: "repo_tests_pass".into(),
            passed: tests_pass,
            detail: test_detail,
        },
        LiveCheck {
            name: "zero_orphan_children".into(),
            passed: s.orphan_children == 0,
            detail: format!("still-running orphan children = {}", s.orphan_children),
        },
        LiveCheck {
            name: "zero_legacy_tool_attempts".into(),
            passed: s.legacy_tool_attempts.is_empty(),
            detail: format!("legacy attempts: {:?}", s.legacy_tool_attempts),
        },
    ];

    env.shutdown().await;
    Ok(build_task_result(
        "live_tree_coord_nested",
        "Parallel Subagent Delegation + TreeBoard + Artifacts",
        cfg,
        s,
        checks,
    ))
}

/// Renders a readable Markdown report for a live-LLM evaluation campaign.
pub fn render_live_markdown(report: &LiveEvalReport) -> String {
    let mut out = String::new();
    out.push_str("# Pacific Live-LLM Evaluation Report\n\n");
    out.push_str(&format!(
        "- **Harness:** `{}` | **Model:** `{}` | **Transport:** `{}`\n",
        report.harness,
        report.model.as_deref().unwrap_or("<default>"),
        report.transport_mode
    ));
    out.push_str(&format!(
        "- **Pass Rate:** **{}/{} ({:.1}%)** | **Wall Time:** {:.1}s | **Legacy Tool Attempts:** {}\n",
        report.passed_tasks,
        report.total_tasks,
        report.pass_rate * 100.0,
        report.total_duration_ms as f64 / 1000.0,
        report.total_legacy_attempts
    ));
    out.push_str(&format!(
        "- **Tokens (Tree Telemetry):** input={}, cached={}, output={}\n\n",
        report.total_input_tokens, report.total_cached_input_tokens, report.total_output_tokens
    ));

    out.push_str("| Task | Result | Time | Turns | Tools | CodeMode | Children | Tokens (in/out) | Legacy |\n");
    out.push_str("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for r in &report.results {
        out.push_str(&format!(
            "| `{}` | {} | {:.1}s | {} | {} | {} | {} | {}/{} | {} |\n",
            r.task_id,
            if r.passed { "PASS" } else { "FAIL" },
            r.duration_ms as f64 / 1000.0,
            r.turns,
            r.tool_calls_total,
            r.codemode_execs,
            r.child_threads_spawned,
            r.input_tokens,
            r.output_tokens,
            r.legacy_tool_attempts.len()
        ));
    }
    out.push('\n');

    for r in &report.results {
        out.push_str(&format!(
            "## `{}` — {} ({})\n",
            r.task_id,
            r.title,
            if r.passed { "PASS" } else { "FAIL" }
        ));
        out.push_str(&format!(
            "- **Pacific tools observed:** {:?}\n",
            r.pacific_tools_used
        ));
        if !r.tool_errors.is_empty() {
            out.push_str(&format!(
                "- **Tool errors ({}):** {:?}\n",
                r.tool_errors.len(),
                r.tool_errors
            ));
        }
        for c in &r.checks {
            out.push_str(&format!(
                "  - [{}] `{}` — {}\n",
                if c.passed { "PASS" } else { "FAIL" },
                c.name,
                c.detail
            ));
        }
        out.push_str(&format!(
            "- **Final reply excerpt:** {}\n\n",
            r.final_reply_excerpt
        ));
    }

    out
}
