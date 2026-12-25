//! Structured run telemetry ledger, OpenCollab 6-axis adherence evaluation,
//! doom-loop detection, and privacy-safe OTLP span formatting.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, anyhow, bail};
use pacific_proto::{
    AdherenceReport, AdherenceVerdict, FailureClass, RunMetricsSummary, RunTelemetryEvent,
    RunTelemetryEventKind, TokenUsageBreakdown,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Default consecutive repetition count before [`DoomLoopDetector`] fires.
pub const DEFAULT_DOOM_LOOP_THRESHOLD: usize = 3;

const TELEMETRY_DIR: &str = "telemetry";
const MAX_RUN_ID_BYTES: usize = 128;
const MAX_NEXT_SEQ_ENTRIES: usize = 1_024;

/// Expected multi-agent protocol constraints used to compute an OpenCollab
/// six-axis [`AdherenceReport`] over a recorded run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExpectedTopology {
    pub required_roles: Vec<String>,
    pub require_delegation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
    pub enforce_vertical_only: bool,
    pub enforce_frozen_prefix: bool,
}

/// Actionable warning emitted by [`DoomLoopDetector`] when a tool call repeats
/// consecutively past the configured threshold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoomLoopWarning {
    pub tool_name: String,
    pub args_hash: String,
    pub consecutive_count: usize,
    pub failed_streak: bool,
    pub nudge: String,
}

/// Stateful per-run tracker implementing the OpenCode `doom_loop` pattern.
///
/// Fires when the same `(tool_name, canonical_args_hash)` repeats at least
/// `threshold` consecutive times, or when the same failing signature repeats at
/// least `threshold` consecutive times.
#[derive(Debug, Clone)]
pub struct DoomLoopDetector {
    threshold: usize,
    last_call: Option<(String, String)>,
    identical_count: usize,
    last_failing: Option<(String, String)>,
    failing_count: usize,
}

impl Default for DoomLoopDetector {
    fn default() -> Self {
        Self::new(DEFAULT_DOOM_LOOP_THRESHOLD)
    }
}

impl DoomLoopDetector {
    /// Creates a new detector with the given repetition threshold (minimum 1).
    pub fn new(threshold: usize) -> Self {
        Self {
            threshold: threshold.max(1),
            last_call: None,
            identical_count: 0,
            last_failing: None,
            failing_count: 0,
        }
    }

    /// Returns the configured consecutive repetition threshold.
    pub fn threshold(&self) -> usize {
        self.threshold
    }

    /// Clears all tracked streaks.
    pub fn reset(&mut self) {
        self.last_call = None;
        self.identical_count = 0;
        self.last_failing = None;
        self.failing_count = 0;
    }

    /// Records a tool call observation and returns a [`DoomLoopWarning`] when a
    /// doom loop streak hits or exceeds `threshold`.
    pub fn observe_tool_call(
        &mut self,
        tool_name: &str,
        canonical_args_hash: &str,
        failed: bool,
    ) -> Option<DoomLoopWarning> {
        let same_call = self
            .last_call
            .as_ref()
            .is_some_and(|(t, h)| t == tool_name && h == canonical_args_hash);
        if same_call {
            self.identical_count = self.identical_count.saturating_add(1);
        } else {
            self.last_call = Some((tool_name.to_owned(), canonical_args_hash.to_owned()));
            self.identical_count = 1;
        }

        if failed {
            let same_failing = self
                .last_failing
                .as_ref()
                .is_some_and(|(t, h)| t == tool_name && h == canonical_args_hash);
            if same_failing {
                self.failing_count = self.failing_count.saturating_add(1);
            } else {
                self.last_failing = Some((tool_name.to_owned(), canonical_args_hash.to_owned()));
                self.failing_count = 1;
            }
        } else {
            self.last_failing = None;
            self.failing_count = 0;
        }

        let failed_streak = self.failing_count >= self.threshold;
        let identical_streak = self.identical_count >= self.threshold;

        if failed_streak || identical_streak {
            let consecutive_count = if failed_streak {
                self.failing_count
            } else {
                self.identical_count
            };
            let nudge = if failed_streak {
                format!(
                    "Doom loop detected: `{tool_name}` failed {consecutive_count} times in a row with identical arguments (hash `{canonical_args_hash}`). Stop retrying the same call; inspect the error output, change your arguments or strategy, or escalate to the parent/user."
                )
            } else {
                format!(
                    "Doom loop detected: `{tool_name}` was called {consecutive_count} consecutive times with identical arguments (hash `{canonical_args_hash}`). Reuse the prior result, change your approach, or move on to the next step."
                )
            };
            Some(DoomLoopWarning {
                tool_name: tool_name.to_owned(),
                args_hash: canonical_args_hash.to_owned(),
                consecutive_count,
                failed_streak,
                nudge,
            })
        } else {
            None
        }
    }
}

/// Validates and rejects path-unsafe or malformed run identifiers.
pub fn sanitize_run_id(run_id: &str) -> Result<String> {
    let trimmed = run_id.trim();
    if trimmed.is_empty() {
        bail!("invalid run_id: must not be empty");
    }
    if trimmed != run_id {
        bail!("invalid run_id {run_id:?}: must not have leading or trailing whitespace");
    }
    if trimmed.len() > MAX_RUN_ID_BYTES {
        bail!("invalid run_id: exceeds {MAX_RUN_ID_BYTES} bytes");
    }
    if matches!(trimmed, "." | "..") {
        bail!("invalid run_id {run_id:?}: path traversal segment rejected");
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        bail!("invalid run_id {run_id:?}: only ASCII alphanumeric, '-', '_', and '.' are allowed");
    }
    Ok(trimmed.to_owned())
}

struct SeqCache {
    map: HashMap<String, u64>,
    order: VecDeque<String>,
}

impl SeqCache {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, key: &str) -> Option<u64> {
        self.map.get(key).copied()
    }

    fn insert(&mut self, key: String, value: u64) {
        if self.map.contains_key(&key) {
            self.map.insert(key, value);
            return;
        }
        while self.map.len() >= MAX_NEXT_SEQ_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.map.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
    }
}

enum Backend {
    Disk {
        dir: PathBuf,
        next_seqs: SeqCache,
    },
    Memory {
        runs: HashMap<String, Vec<RunTelemetryEvent>>,
        next_seqs: SeqCache,
    },
}

/// Thread-safe append-only JSONL ledger for structured [`RunTelemetryEvent`]s.
#[derive(Clone)]
pub struct TelemetryStore {
    inner: Arc<Mutex<Backend>>,
}

impl TelemetryStore {
    /// Opens a persistent telemetry store rooted at `{store_root}/telemetry/`.
    pub fn open(store_root: &Path) -> Result<Self> {
        let dir = store_root.join(TELEMETRY_DIR);
        create_private_dir(&dir)
            .with_context(|| format!("failed to create telemetry directory {}", dir.display()))?;
        tighten_dir_mode_0700(&dir);
        Ok(Self {
            inner: Arc::new(Mutex::new(Backend::Disk {
                dir,
                next_seqs: SeqCache::new(),
            })),
        })
    }

    /// Creates an ephemeral in-memory telemetry store for unit tests.
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Backend::Memory {
                runs: HashMap::new(),
                next_seqs: SeqCache::new(),
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Backend> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Appends a single telemetry event durably, assigning a monotonic `seq` if
    /// `event.seq == 0`.
    pub fn record(&self, mut event: RunTelemetryEvent) -> Result<()> {
        let run_id = sanitize_run_id(&event.run_id)?;
        event.run_id = run_id.clone();

        let mut backend = self.lock();
        match &mut *backend {
            Backend::Disk { dir, next_seqs } => {
                let path = dir.join(format!("{run_id}.jsonl"));
                let next = match next_seqs.get(&run_id) {
                    Some(n) => n,
                    None => scan_next_seq(&path)?,
                };
                if event.seq == 0 {
                    event.seq = next;
                    next_seqs.insert(run_id, next.saturating_add(1));
                } else {
                    next_seqs.insert(run_id, next.max(event.seq.saturating_add(1)));
                }

                let mut file = open_private_jsonl_append(&path)
                    .with_context(|| format!("failed to open telemetry ledger {}", path.display()))?;
                let mut line = serde_json::to_vec(&event)
                    .context("failed to serialize telemetry event")?;
                line.push(b'\n');
                file.write_all(&line)
                    .with_context(|| format!("failed to write telemetry event to {}", path.display()))?;
                file.flush()
                    .with_context(|| format!("failed to flush telemetry ledger {}", path.display()))?;
                file.sync_data()
                    .with_context(|| format!("failed to sync telemetry ledger {}", path.display()))?;
                Ok(())
            }
            Backend::Memory { runs, next_seqs } => {
                let next = match next_seqs.get(&run_id) {
                    Some(n) => n,
                    None => runs
                        .get(&run_id)
                        .and_then(|evts| evts.iter().map(|e| e.seq).max())
                        .unwrap_or(0)
                        .saturating_add(1),
                };
                if event.seq == 0 {
                    event.seq = next;
                    next_seqs.insert(run_id.clone(), next.saturating_add(1));
                } else {
                    next_seqs.insert(run_id.clone(), next.max(event.seq.saturating_add(1)));
                }
                runs.entry(run_id).or_default().push(event);
                Ok(())
            }
        }
    }

    /// Reads all events recorded for `run_id` in ledger order.
    pub fn read_run(&self, run_id: &str) -> Result<Vec<RunTelemetryEvent>> {
        let run_id = sanitize_run_id(run_id)?;
        let backend = self.lock();
        match &*backend {
            Backend::Disk { dir, .. } => read_jsonl_file(&dir.join(format!("{run_id}.jsonl"))),
            Backend::Memory { runs, .. } => Ok(runs.get(&run_id).cloned().unwrap_or_default()),
        }
    }

    /// Reads all events belonging to the thread tree rooted at `root_chat_id`
    /// (including events whose `chat_id == root_chat_id` or `root_chat_id == Some(root_chat_id)`),
    /// sorted deterministically by `(timestamp, seq, run_id)`.
    pub fn read_tree(&self, root_chat_id: &str) -> Result<Vec<RunTelemetryEvent>> {
        enum TreeSnapshot {
            Disk(PathBuf),
            Memory(Vec<RunTelemetryEvent>),
        }

        // Snapshot directory path or in-memory matches and release the mutex before disk I/O.
        let snapshot = {
            let backend = self.lock();
            match &*backend {
                Backend::Disk { dir, .. } => TreeSnapshot::Disk(dir.clone()),
                Backend::Memory { runs, .. } => {
                    let mut matched = Vec::new();
                    for events in runs.values() {
                        for event in events {
                            if belongs_to_tree(event, root_chat_id) {
                                matched.push(event.clone());
                            }
                        }
                    }
                    TreeSnapshot::Memory(matched)
                }
            }
        };

        let mut matched = match snapshot {
            TreeSnapshot::Disk(dir) => {
                let mut out = Vec::new();
                for entry in std::fs::read_dir(&dir)
                    .with_context(|| format!("failed to read telemetry dir {}", dir.display()))?
                {
                    let entry = entry?;
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                        continue;
                    }
                    for event in read_jsonl_file(&path)? {
                        if belongs_to_tree(&event, root_chat_id) {
                            out.push(event);
                        }
                    }
                }
                out
            }
            TreeSnapshot::Memory(events) => events,
        };
        matched.sort_by(|a, b| {
            a.timestamp
                .cmp(&b.timestamp)
                .then_with(|| a.seq.cmp(&b.seq))
                .then_with(|| a.run_id.cmp(&b.run_id))
        });
        Ok(matched)
    }

    /// Computes aggregate metrics (and optional OpenCollab 6-axis adherence) for `run_id`.
    pub fn summarize_run(
        &self,
        run_id: &str,
        expected_topology: Option<&ExpectedTopology>,
    ) -> Result<RunMetricsSummary> {
        let events = self.read_run(run_id)?;
        let mut total_steps = 0u64;
        let mut no_action_turns = 0u64;
        let mut total_tokens = TokenUsageBreakdown::default();
        let mut total_cost_usd = 0.0f64;
        let mut tool_calls = 0u64;
        let mut refused_actions = 0u64;
        let mut doom_loops = 0u64;
        let mut last_failure: Option<FailureClass> = None;
        let mut terminated_failure: Option<FailureClass> = None;

        for event in &events {
            match event.kind {
                RunTelemetryEventKind::StepCompleted => total_steps = total_steps.saturating_add(1),
                RunTelemetryEventKind::ToolCalled => tool_calls = tool_calls.saturating_add(1),
                RunTelemetryEventKind::ToolRefused => {
                    refused_actions = refused_actions.saturating_add(1);
                }
                RunTelemetryEventKind::DoomLoopDetected => {
                    doom_loops = doom_loops.saturating_add(1);
                }
                _ => {}
            }
            if event.no_action_turn {
                no_action_turns = no_action_turns.saturating_add(1);
            }
            if let Some(tokens) = &event.tokens {
                total_tokens.accumulate(tokens);
            }
            if let Some(cost) = event.cost_usd
                && cost.is_finite()
                && cost >= 0.0
            {
                total_cost_usd += cost;
            }
            if let Some(fc) = event.failure_class {
                last_failure = Some(fc);
                if event.kind == RunTelemetryEventKind::RunTerminated {
                    terminated_failure = Some(fc);
                }
            }
        }

        let failure_class = terminated_failure.or(last_failure);
        let cache_hit_rate = total_tokens.cache_hit_rate();
        let adherence =
            expected_topology.map(|topo| compute_adherence(&events, total_cost_usd, topo));

        Ok(RunMetricsSummary {
            total_steps,
            no_action_turns,
            total_tokens,
            cache_hit_rate,
            total_cost_usd,
            tool_calls,
            refused_actions,
            doom_loops,
            failure_class,
            adherence,
        })
    }
}

/// Evaluates the six OpenCollab adherence dimensions for a run against `expected`.
pub fn compute_adherence(
    events: &[RunTelemetryEvent],
    total_cost_usd: f64,
    expected: &ExpectedTopology,
) -> AdherenceReport {
    // 1. Participation: every required role appeared in at least one event.
    let participation = if expected.required_roles.is_empty() {
        AdherenceVerdict::Unverifiable
    } else {
        let observed: BTreeSet<String> = events
            .iter()
            .filter(|e| !e.role.trim().is_empty())
            .map(|e| e.role.trim().to_ascii_lowercase())
            .collect();
        let all_present = expected
            .required_roles
            .iter()
            .all(|r| observed.contains(&r.trim().to_ascii_lowercase()));
        if all_present {
            AdherenceVerdict::Adherent
        } else {
            AdherenceVerdict::Deviant
        }
    };

    // 2. Delegation: delegation presence & max_depth bound.
    let max_depth_exceeded = expected
        .max_depth
        .is_some_and(|max_d| events.iter().any(|e| e.depth > max_d));
    let saw_delegation = events
        .iter()
        .any(|e| e.kind == RunTelemetryEventKind::DelegationSpawned || e.depth > 0);
    let delegation = if expected.require_delegation {
        if saw_delegation && !max_depth_exceeded {
            AdherenceVerdict::Adherent
        } else {
            AdherenceVerdict::Deviant
        }
    } else if expected.max_depth.is_some() {
        if max_depth_exceeded {
            AdherenceVerdict::Deviant
        } else {
            AdherenceVerdict::Adherent
        }
    } else {
        AdherenceVerdict::Unverifiable
    };

    // 3. Role boundary: no depth/boundary violations and no unexpected roles when constrained.
    let has_boundary_violation_flag = events.iter().any(|e| {
        payload_flag(&e.payload, "roleViolation")
            || payload_flag(&e.payload, "boundaryViolation")
            || payload_flag(&e.payload, "depthExceeded")
            || (e.kind == RunTelemetryEventKind::ToolRefused
                && payload_str(&e.payload, "reason").is_some_and(|r| {
                    let lower = r.to_ascii_lowercase();
                    lower.contains("role") || lower.contains("boundary") || lower.contains("depth")
                }))
    });
    let unexpected_role = if expected.required_roles.is_empty() {
        false
    } else {
        let allowed: BTreeSet<String> = expected
            .required_roles
            .iter()
            .map(|r| r.trim().to_ascii_lowercase())
            .collect();
        events.iter().any(|e| {
            let role = e.role.trim().to_ascii_lowercase();
            !role.is_empty() && !allowed.contains(&role)
        })
    };
    let role_boundary = if has_boundary_violation_flag || max_depth_exceeded || unexpected_role {
        AdherenceVerdict::Deviant
    } else if !expected.required_roles.is_empty() || expected.max_depth.is_some() {
        if events.is_empty() {
            AdherenceVerdict::Unverifiable
        } else {
            AdherenceVerdict::Adherent
        }
    } else {
        AdherenceVerdict::Unverifiable
    };

    // 4. Budget sharing: hard tree/run USD cap.
    let budget_exceeded_flag = events
        .iter()
        .any(|e| payload_flag(&e.payload, "budgetExceeded"));
    let budget_sharing = match expected.budget_usd {
        Some(budget) if budget.is_finite() && budget >= 0.0 => {
            if !budget_exceeded_flag && total_cost_usd <= budget {
                AdherenceVerdict::Adherent
            } else {
                AdherenceVerdict::Deviant
            }
        }
        _ if budget_exceeded_flag => AdherenceVerdict::Deviant,
        _ => AdherenceVerdict::Unverifiable,
    };

    // 5. Information flow: vertical parent-child only when enforced.
    let has_horizontal_violation = events.iter().any(|e| {
        if payload_flag(&e.payload, "siblingMessage")
            || payload_flag(&e.payload, "lateralViolation")
            || payload_flag(&e.payload, "horizontalViolation")
        {
            return true;
        }
        if e.kind == RunTelemetryEventKind::MessageDelivered {
            if e.payload.get("vertical").and_then(|v| v.as_bool()) == Some(false) {
                return true;
            }
            if payload_str(&e.payload, "scope")
                .is_some_and(|s| s.eq_ignore_ascii_case("sibling") || s.eq_ignore_ascii_case("peer"))
            {
                return true;
            }
            if let (Some(from_d), Some(to_d)) = (
                e.payload.get("fromDepth").and_then(|v| v.as_u64()),
                e.payload.get("toDepth").and_then(|v| v.as_u64()),
            ) && from_d > 0
                && from_d == to_d
            {
                return true;
            }
        }
        false
    });
    let information_flow = if expected.enforce_vertical_only {
        if has_horizontal_violation {
            AdherenceVerdict::Deviant
        } else if events.is_empty() {
            AdherenceVerdict::Unverifiable
        } else {
            AdherenceVerdict::Adherent
        }
    } else {
        AdherenceVerdict::Unverifiable
    };

    // 6. Context policy: frozen prompt prefix discipline.
    let has_prefix_violation = events.iter().any(|e| {
        payload_flag(&e.payload, "prefixMutated")
            || payload_flag(&e.payload, "cacheBroken")
            || payload_flag(&e.payload, "frozenPrefixViolated")
    });
    let context_policy = if expected.enforce_frozen_prefix {
        if has_prefix_violation {
            AdherenceVerdict::Deviant
        } else if events.is_empty() {
            AdherenceVerdict::Unverifiable
        } else {
            AdherenceVerdict::Adherent
        }
    } else {
        AdherenceVerdict::Unverifiable
    };

    AdherenceReport {
        participation,
        delegation,
        role_boundary,
        budget_sharing,
        information_flow,
        context_policy,
    }
}

/// Formats a [`RunTelemetryEvent`] as an OTLP-compatible span JSON object.
///
/// Matches `codex-otel` privacy discipline: `event.payload` is omitted unless
/// `include_payload` is explicitly `true`.
pub fn format_otel_span_json(event: &RunTelemetryEvent, include_payload: bool) -> serde_json::Value {
    let trace_seed = event.root_chat_id.as_deref().unwrap_or(&event.run_id);
    let trace_id = short_hex_digest(trace_seed, 32);
    let span_id = short_hex_digest(&format!("{}:{}", event.run_id, event.seq), 16);
    let time_ns = event
        .timestamp
        .timestamp_nanos_opt()
        .unwrap_or_else(|| event.timestamp.timestamp_millis().saturating_mul(1_000_000));

    let kind_name = event_kind_label(event.kind);
    let mut attributes = vec![
        otel_attr_string("pacific.run_id", &event.run_id),
        otel_attr_string("pacific.chat_id", &event.chat_id),
        otel_attr_int("pacific.seq", event.seq as i64),
        otel_attr_int("pacific.depth", event.depth as i64),
        otel_attr_string("pacific.event.kind", kind_name),
        otel_attr_bool("pacific.no_action_turn", event.no_action_turn),
    ];
    if let Some(root) = &event.root_chat_id {
        attributes.push(otel_attr_string("pacific.root_chat_id", root));
    }
    if !event.role.is_empty() {
        attributes.push(otel_attr_string("pacific.role", &event.role));
    }
    if let Some(harness) = &event.harness {
        attributes.push(otel_attr_string(
            "pacific.harness",
            &serde_json::to_value(harness)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("{harness:?}")),
        ));
    }
    if let Some(model) = &event.model {
        attributes.push(otel_attr_string("gen_ai.request.model", model));
    }
    if let Some(tokens) = &event.tokens {
        attributes.push(otel_attr_int("gen_ai.usage.input_tokens", tokens.input_tokens as i64));
        attributes.push(otel_attr_int(
            "gen_ai.usage.cached_read_tokens",
            tokens.cached_read_tokens as i64,
        ));
        attributes.push(otel_attr_int(
            "gen_ai.usage.cache_write_tokens",
            tokens.cache_write_tokens as i64,
        ));
        attributes.push(otel_attr_int(
            "gen_ai.usage.output_tokens",
            tokens.output_tokens as i64,
        ));
    }
    if let Some(cost) = event.cost_usd
        && cost.is_finite()
    {
        attributes.push(otel_attr_double("pacific.cost_usd", cost));
    }
    if let Some(fc) = event.failure_class {
        attributes.push(otel_attr_string("pacific.failure_class", failure_class_label(fc)));
    }
    if include_payload && !event.payload.is_null() {
        attributes.push(otel_attr_string(
            "pacific.event.payload",
            &event.payload.to_string(),
        ));
    }

    let status_code = if event.failure_class.is_some()
        || event.kind == RunTelemetryEventKind::ToolRefused
    {
        "STATUS_CODE_ERROR"
    } else {
        "STATUS_CODE_OK"
    };

    serde_json::json!({
        "traceId": trace_id,
        "spanId": span_id,
        "name": format!("pacific.run.{kind_name}"),
        "kind": "SPAN_KIND_INTERNAL",
        "startTimeUnixNano": time_ns.to_string(),
        "endTimeUnixNano": time_ns.to_string(),
        "attributes": attributes,
        "status": {
            "code": status_code,
        }
    })
}

fn belongs_to_tree(event: &RunTelemetryEvent, root_chat_id: &str) -> bool {
    event.chat_id == root_chat_id || event.root_chat_id.as_deref() == Some(root_chat_id)
}

fn payload_flag(payload: &serde_json::Value, key: &str) -> bool {
    payload.get(key).and_then(|v| v.as_bool()) == Some(true)
}

fn payload_str<'a>(payload: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    payload.get(key).and_then(|v| v.as_str())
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

fn tighten_dir_mode_0700(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
            tracing::warn!(
                path = %dir.display(),
                error = %err,
                "failed to set 0o700 permissions on telemetry directory"
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

fn open_private_jsonl_append(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = file.metadata()
            && meta.permissions().mode() & 0o777 != 0o600
            && let Err(err) = file.set_permissions(std::fs::Permissions::from_mode(0o600))
        {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to set 0o600 permissions on telemetry ledger"
            );
        }
    }
    Ok(file)
}

fn scan_next_seq(path: &Path) -> Result<u64> {
    if !path.exists() {
        return Ok(1);
    }
    let file = File::open(path)
        .with_context(|| format!("failed to open telemetry ledger {}", path.display()))?;
    let mut max_seq = 0u64;
    for line in BufReader::new(file).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let event: RunTelemetryEvent = serde_json::from_str(&line)
            .with_context(|| format!("corrupt JSONL line in {}", path.display()))?;
        max_seq = max_seq.max(event.seq);
    }
    Ok(max_seq.saturating_add(1))
}

fn read_jsonl_file(path: &Path) -> Result<Vec<RunTelemetryEvent>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let file = File::open(path)
        .with_context(|| format!("failed to open telemetry ledger {}", path.display()))?;
    let mut events = Vec::new();
    for (idx, line) in BufReader::new(file).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let event: RunTelemetryEvent = serde_json::from_str(&line).map_err(|err| {
            anyhow!(
                "failed to parse telemetry line {} in {}: {err}",
                idx + 1,
                path.display()
            )
        })?;
        events.push(event);
    }
    Ok(events)
}

fn short_hex_digest(input: &str, hex_len: usize) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex.truncate(hex_len);
    hex
}

fn otel_attr_string(key: &str, value: &str) -> serde_json::Value {
    serde_json::json!({ "key": key, "value": { "stringValue": value } })
}

fn otel_attr_int(key: &str, value: i64) -> serde_json::Value {
    serde_json::json!({ "key": key, "value": { "intValue": value.to_string() } })
}

fn otel_attr_double(key: &str, value: f64) -> serde_json::Value {
    serde_json::json!({ "key": key, "value": { "doubleValue": value } })
}

fn otel_attr_bool(key: &str, value: bool) -> serde_json::Value {
    serde_json::json!({ "key": key, "value": { "boolValue": value } })
}

fn event_kind_label(kind: RunTelemetryEventKind) -> &'static str {
    match kind {
        RunTelemetryEventKind::StepCompleted => "stepCompleted",
        RunTelemetryEventKind::ToolCalled => "toolCalled",
        RunTelemetryEventKind::ToolRefused => "toolRefused",
        RunTelemetryEventKind::DelegationSpawned => "delegationSpawned",
        RunTelemetryEventKind::MessageDelivered => "messageDelivered",
        RunTelemetryEventKind::BoardMutated => "boardMutated",
        RunTelemetryEventKind::ArtifactMutated => "artifactMutated",
        RunTelemetryEventKind::VerificationFinished => "verificationFinished",
        RunTelemetryEventKind::CompactionTriggered => "compactionTriggered",
        RunTelemetryEventKind::DoomLoopDetected => "doomLoopDetected",
        RunTelemetryEventKind::RunTerminated => "runTerminated",
    }
}

fn failure_class_label(fc: FailureClass) -> &'static str {
    match fc {
        FailureClass::Reason => "reason",
        FailureClass::Verify => "verify",
        FailureClass::Time => "time",
        FailureClass::MaxTurns => "max_turns",
        FailureClass::Hang => "hang",
        FailureClass::Error => "error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use pacific_proto::HarnessId;

    fn make_event(
        run_id: &str,
        chat_id: &str,
        root_chat_id: Option<&str>,
        depth: u8,
        role: &str,
        kind: RunTelemetryEventKind,
    ) -> RunTelemetryEvent {
        RunTelemetryEvent {
            seq: 0,
            timestamp: DateTime::from_timestamp_millis(1_766_600_000_000).unwrap(),
            run_id: run_id.into(),
            chat_id: chat_id.into(),
            root_chat_id: root_chat_id.map(str::to_owned),
            depth,
            role: role.into(),
            harness: Some(HarnessId::ClaudeCode),
            model: Some("claude-sonnet".into()),
            kind,
            tokens: None,
            cost_usd: None,
            no_action_turn: false,
            failure_class: None,
            payload: serde_json::Value::Null,
        }
    }

    #[test]
    fn sanitize_run_id_rejects_traversal_and_unsafe_chars() {
        assert_eq!(sanitize_run_id("run-42_ok.1").unwrap(), "run-42_ok.1");
        for bad in ["", "  ", ".", "..", "../evil", "a/b", "a\\b", "bad id", "a\0b"] {
            assert!(sanitize_run_id(bad).is_err(), "expected {bad:?} to fail");
        }
        let too_long = "a".repeat(MAX_RUN_ID_BYTES + 1);
        assert!(sanitize_run_id(&too_long).is_err());
    }

    #[test]
    fn disk_jsonl_round_trip_monotonic_seq_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();

        let mut e1 = make_event("run-1", "root", None, 0, "lead", RunTelemetryEventKind::StepCompleted);
        e1.tokens = Some(TokenUsageBreakdown {
            input_tokens: 100,
            cached_read_tokens: 900,
            cache_write_tokens: 0,
            output_tokens: 50,
        });
        e1.cost_usd = Some(0.05);
        store.record(e1).unwrap();

        let mut e2 = make_event(
            "run-1",
            "child-1",
            Some("root"),
            1,
            "worker",
            RunTelemetryEventKind::ToolCalled,
        );
        e2.timestamp = DateTime::from_timestamp_millis(1_766_600_001_000).unwrap();
        store.record(e2).unwrap();

        // Reopen store to confirm durability and continued monotonic seq assignment.
        drop(store);
        let reopened = TelemetryStore::open(dir.path()).unwrap();
        let mut e3 = make_event(
            "run-1",
            "root",
            None,
            0,
            "lead",
            RunTelemetryEventKind::RunTerminated,
        );
        e3.timestamp = DateTime::from_timestamp_millis(1_766_600_002_000).unwrap();
        e3.cost_usd = Some(0.03);
        reopened.record(e3).unwrap();

        let events = reopened.read_run("run-1").unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2, 3]);

        // Add another run in the same tree and verify read_tree merges deterministically.
        let mut other = make_event(
            "run-2",
            "child-2",
            Some("root"),
            1,
            "worker",
            RunTelemetryEventKind::StepCompleted,
        );
        other.timestamp = DateTime::from_timestamp_millis(1_766_600_001_500).unwrap();
        reopened.record(other).unwrap();

        let unrelated = make_event(
            "run-3",
            "other-root",
            None,
            0,
            "lead",
            RunTelemetryEventKind::StepCompleted,
        );
        reopened.record(unrelated).unwrap();

        let tree = reopened.read_tree("root").unwrap();
        assert_eq!(tree.len(), 4);
        assert_eq!(tree[2].run_id, "run-2");
    }

    #[test]
    fn summarize_run_computes_cache_hit_rate_counts_and_failure_class() {
        let store = TelemetryStore::in_memory();

        let mut e1 = make_event("r1", "root", None, 0, "lead", RunTelemetryEventKind::StepCompleted);
        e1.tokens = Some(TokenUsageBreakdown {
            input_tokens: 150,
            cached_read_tokens: 800,
            cache_write_tokens: 50,
            output_tokens: 100,
        });
        e1.cost_usd = Some(0.10);
        e1.no_action_turn = true;
        store.record(e1).unwrap();

        let mut e2 = make_event("r1", "root", None, 0, "lead", RunTelemetryEventKind::ToolCalled);
        e2.tokens = Some(TokenUsageBreakdown {
            input_tokens: 50,
            cached_read_tokens: 950,
            cache_write_tokens: 0,
            output_tokens: 40,
        });
        e2.cost_usd = Some(0.05);
        store.record(e2).unwrap();

        store
            .record(make_event(
                "r1",
                "root",
                None,
                0,
                "lead",
                RunTelemetryEventKind::ToolRefused,
            ))
            .unwrap();
        store
            .record(make_event(
                "r1",
                "root",
                None,
                0,
                "lead",
                RunTelemetryEventKind::DoomLoopDetected,
            ))
            .unwrap();

        let mut term = make_event("r1", "root", None, 0, "lead", RunTelemetryEventKind::RunTerminated);
        term.failure_class = Some(FailureClass::Verify);
        store.record(term).unwrap();

        let summary = store.summarize_run("r1", None).unwrap();
        assert_eq!(summary.total_steps, 1);
        assert_eq!(summary.no_action_turns, 1);
        assert_eq!(summary.tool_calls, 1);
        assert_eq!(summary.refused_actions, 1);
        assert_eq!(summary.doom_loops, 1);
        assert_eq!(summary.failure_class, Some(FailureClass::Verify));
        assert!((summary.total_cost_usd - 0.15).abs() < 1e-12);
        // total_input = (150+800+50) + (50+950+0) = 2000; cached_read = 1750 => 0.875
        assert!((summary.cache_hit_rate - 0.875).abs() < 1e-12);
        assert_eq!(summary.adherence, None);
    }

    #[test]
    fn adherence_passes_when_all_six_axes_satisfied() {
        let store = TelemetryStore::in_memory();
        let topo = ExpectedTopology {
            required_roles: vec!["lead".into(), "worker".into()],
            require_delegation: true,
            max_depth: Some(2),
            budget_usd: Some(1.0),
            enforce_vertical_only: true,
            enforce_frozen_prefix: true,
        };

        let mut s = make_event("ok", "root", None, 0, "lead", RunTelemetryEventKind::DelegationSpawned);
        s.cost_usd = Some(0.25);
        store.record(s).unwrap();

        let mut w = make_event(
            "ok",
            "child-1",
            Some("root"),
            1,
            "worker",
            RunTelemetryEventKind::MessageDelivered,
        );
        w.cost_usd = Some(0.30);
        w.payload = serde_json::json!({ "fromDepth": 1, "toDepth": 0, "vertical": true });
        store.record(w).unwrap();

        let summary = store.summarize_run("ok", Some(&topo)).unwrap();
        let report = summary.adherence.unwrap();
        assert!(report.is_adherent(), "expected full adherence, got {report:?}");
    }

    #[test]
    fn adherence_flags_deviations_on_each_axis() {
        let store = TelemetryStore::in_memory();
        let topo = ExpectedTopology {
            required_roles: vec!["lead".into(), "worker".into()],
            require_delegation: true,
            max_depth: Some(1),
            budget_usd: Some(0.50),
            enforce_vertical_only: true,
            enforce_frozen_prefix: true,
        };

        let mut e1 = make_event("bad", "root", None, 0, "lead", RunTelemetryEventKind::StepCompleted);
        e1.cost_usd = Some(0.75);
        e1.payload = serde_json::json!({ "prefixMutated": true });
        store.record(e1).unwrap();

        let mut e2 = make_event(
            "bad",
            "grandchild",
            Some("root"),
            2,
            "rogue",
            RunTelemetryEventKind::MessageDelivered,
        );
        e2.payload = serde_json::json!({ "fromDepth": 2, "toDepth": 2, "scope": "sibling" });
        store.record(e2).unwrap();

        let report = store.summarize_run("bad", Some(&topo)).unwrap().adherence.unwrap();
        assert!(!report.is_adherent());
        assert_eq!(report.participation, AdherenceVerdict::Deviant);
        assert_eq!(report.delegation, AdherenceVerdict::Deviant);
        assert_eq!(report.role_boundary, AdherenceVerdict::Deviant);
        assert_eq!(report.budget_sharing, AdherenceVerdict::Deviant);
        assert_eq!(report.information_flow, AdherenceVerdict::Deviant);
        assert_eq!(report.context_policy, AdherenceVerdict::Deviant);
    }

    #[test]
    fn doom_loop_detector_fires_on_three_identical_and_resets_on_distinct() {
        let mut detector = DoomLoopDetector::default();
        assert_eq!(detector.threshold(), 3);

        assert!(detector.observe_tool_call("bash", "h1", false).is_none());
        assert!(detector.observe_tool_call("bash", "h1", false).is_none());
        let w = detector.observe_tool_call("bash", "h1", false).unwrap();
        assert_eq!(w.consecutive_count, 3);
        assert!(!w.failed_streak);
        assert!(w.nudge.contains("bash"));

        // Distinct call resets streak.
        assert!(detector.observe_tool_call("read_file", "h2", false).is_none());
        assert!(detector.observe_tool_call("bash", "h1", false).is_none());
        assert!(detector.observe_tool_call("bash", "h1", false).is_none());

        // Failing streak sets failed_streak = true and includes actionable guidance.
        assert!(detector.observe_tool_call("edit", "h3", true).is_none());
        assert!(detector.observe_tool_call("edit", "h3", true).is_none());
        let fail_warn = detector.observe_tool_call("edit", "h3", true).unwrap();
        assert_eq!(fail_warn.consecutive_count, 3);
        assert!(fail_warn.failed_streak);
        assert!(fail_warn.nudge.contains("failed"));
    }

    #[test]
    fn otel_span_hides_payload_by_default_and_includes_when_opted_in() {
        let mut ev = make_event(
            "run-otel",
            "chat-1",
            Some("root-1"),
            1,
            "worker",
            RunTelemetryEventKind::ToolCalled,
        );
        ev.timestamp = Utc::now();
        ev.tokens = Some(TokenUsageBreakdown {
            input_tokens: 10,
            cached_read_tokens: 90,
            cache_write_tokens: 0,
            output_tokens: 20,
        });
        ev.cost_usd = Some(0.01);
        ev.payload = serde_json::json!({ "secretPrompt": "top-secret" });

        let redacted = format_otel_span_json(&ev, false);
        let attrs = redacted["attributes"].as_array().unwrap();
        assert!(!attrs.iter().any(|a| a["key"] == "pacific.event.payload"));

        let full = format_otel_span_json(&ev, true);
        let full_attrs = full["attributes"].as_array().unwrap();
        assert!(full_attrs.iter().any(|a| a["key"] == "pacific.event.payload"));
    }

    #[test]
    fn next_seqs_is_capped_and_rescans_disk_on_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();

        for i in 0..(MAX_NEXT_SEQ_ENTRIES + 10) {
            let run_id = format!("run-{i:04}");
            store
                .record(make_event(
                    &run_id,
                    "root",
                    None,
                    0,
                    "lead",
                    RunTelemetryEventKind::StepCompleted,
                ))
                .unwrap();
        }

        // Verify map stayed bounded at MAX_NEXT_SEQ_ENTRIES.
        {
            let backend = store.lock();
            match &*backend {
                Backend::Disk { next_seqs, .. } => {
                    assert_eq!(next_seqs.map.len(), MAX_NEXT_SEQ_ENTRIES);
                    assert_eq!(next_seqs.order.len(), MAX_NEXT_SEQ_ENTRIES);
                    assert!(next_seqs.get("run-0000").is_none());
                }
                Backend::Memory { .. } => unreachable!(),
            }
        }

        // Recording to the evicted run must rescan disk and continue at seq 2.
        store
            .record(make_event(
                "run-0000",
                "root",
                None,
                0,
                "lead",
                RunTelemetryEventKind::StepCompleted,
            ))
            .unwrap();
        let events = store.read_run("run-0000").unwrap();
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);
    }

    #[cfg(unix)]
    #[test]
    fn open_and_record_set_private_telemetry_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(dir.path()).unwrap();
        let telemetry_dir = dir.path().join(TELEMETRY_DIR);
        assert_eq!(
            std::fs::metadata(&telemetry_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );

        store
            .record(make_event(
                "run-perms",
                "root",
                None,
                0,
                "lead",
                RunTelemetryEventKind::StepCompleted,
            ))
            .unwrap();
        let jsonl = telemetry_dir.join("run-perms.jsonl");
        assert_eq!(
            std::fs::metadata(&jsonl).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
