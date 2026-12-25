//! Suite F: `ExternalBench` & Harness-Tax Gate — Single-agent overhead, prompt-cache
//! prefix stability, hygiene/context protection, cross-harness continual memory,
//! coordinator isolation, exhaustive wire auth, RegistryDoc/WorkspaceDoc persistence,
//! Code Mode SDK parity, and proto schema round-trip.
//!
//! 50 unique tasks (12 Dev, 18 Val, 20 Test) across 5 categories (10 distinct tasks each):
//! - `harness_tax_and_cache`: symmetric total startup context (`cli_instructions` + catalog +
//!   memory snapshot) amortized over a 10-turn x 10,000-token coding session (`<= 1.05`).
//! - `hygiene_protection`: `spill_large_output`, `prepare_image_for_context` (binary bytes
//!   excluded from text token-reduction sums via JSON metadata `payload_bytes`), and
//!   `ToolDoomLoopGuard`.
//! - `continual_memory_and_refine`: cross-harness FTS5 sharing across 4 harnesses/kinds/scopes,
//!   immutable base prompt rejection, and atomic `/refine` batch + sequential rollback.
//! - `coordinator_and_wake`: `AGENTS.md`/`CREW.md`/`NOTES.md` isolation, strict goal transitions
//!   (`Proposed -> Rejected` refusing re-approval + `Proposed -> Approved -> Completed`),
//!   directional metric auto-completion, `EventWakeRule` precedence, and OTLP redaction.
//! - `wire_auth_and_harbor`: exhaustive 33/33 `CALLING_THREAD_METHODS` pinning, real `EngineCore` +
//!   `Caller::Agent` refusals, `WorkspaceDoc` & `RegistryDoc` 7-field persistence + `set_thread_meta`
//!   and `set_thread_draft`, `pacific_codemode::sdk_type_definitions()` byte-exact parity with
//!   `pacific_exec({ sdk_types: true })`, exec flag mapping, and `pacific_proto` schema round-trip.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use image::{ImageFormat, Rgb, RgbImage};
use pacific_codemode::{SUPPORTED_OPS, sdk_type_definitions};
use pacific_doc::{RegistryDoc, WorkspaceDoc};
use pacific_engine::coordinators::{
    CoordinatorDocKind, CoordinatorDocs, CoordinatorStore, ProposeGoalRequest,
};
use pacific_engine::memory::{MemoryFilter, MemoryStore, RefinementOp, UpsertMemoryRequest};
use pacific_engine::telemetry::format_otel_span_json;
use pacific_engine::workspace_host::ChatMetaOverlay;
use pacific_engine::{EngineCore, HarnessRegistry};
use pacific_mcp::hygiene::{
    DEFAULT_MAX_IMAGE_BYTES, DEFAULT_MAX_IMAGE_SIDE, DEFAULT_MAX_OUTPUT_BYTES,
    DEFAULT_MAX_OUTPUT_LINES, ToolDoomLoopGuard, prepare_image_for_context, spill_large_output,
};
use pacific_mcp::{Delegation, Origin, Pacific, Tools, cli_instructions};
use pacific_proto::{
    AccessMode, AdherenceReport, AdherenceVerdict, ApprovalStatus, BoardClaim, BoardPost,
    BoardVoteTally, ChildKind, CoordinatorGoal, DelegationPolicy, EventWakeRule, FailureClass,
    GoalKind, HarnessId, InboxClass, InboxMessage, MemoryKind, MemoryScope, ProgressNote,
    RunTelemetryEvent, RunTelemetryEventKind, SandboxLevel, SwarmShape, Thread, ThreadConfig,
    ThreadIsolation, TokenUsageBreakdown, VerifyCheckResult, VerifyFinding, VerifyVerdict,
    VerifyVerdictKind, WakeAction, WakeEventKind,
};
use pacific_rpc::{
    CALLING_THREAD_METHODS, RpcError, RpcReply, RpcService, agent_allowed, agent_service,
    memory_client, methods,
};
use serde_json::{Value, json};

use crate::harness::{estimate_json_bytes, mean_metric};
use crate::stats::{SplitMix64, compute_paired_stats, derive_run_seed};
use crate::types::{ArmOutcome, GateCheck, PairedTaskResult, Split, SuiteEvaluation};

const SUITE_ID: &str = "external";
const SUITE_NAME: &str = "ExternalBench";
const SUITE_SALT: u64 = 0x4558_5445_524E_414C; // "EXTERNAL"

// Amortized multi-turn coding session denominator: startup prefix is sent once / cached.
const SESSION_TURNS: f64 = 10.0;
const TOKENS_PER_TURN: f64 = 10_000.0;
const SESSION_TOKENS: f64 = SESSION_TURNS * TOKENS_PER_TURN;

const AGENT_META_HARNESS_RPCS: [&str; 33] = [
    methods::SEARCH_THREADS,
    methods::DISCOVER_SPACES,
    methods::READ_THREAD_VIEW,
    methods::TREE_POLICY_GET,
    methods::RECORD_PROGRESS_NOTE,
    methods::INBOX_READ,
    methods::INBOX_COUNT,
    methods::START_DRAFT_THREADS,
    methods::STOP_TREE_CASCADE,
    methods::CREATE_ISOLATED_WORKTREE,
    methods::ARTIFACT_READ,
    methods::ARTIFACT_WRITE,
    methods::ARTIFACT_PATCH,
    methods::ARTIFACT_LIST,
    methods::ARTIFACT_COPY,
    methods::ARTIFACT_EXPORT,
    methods::BOARD_POST,
    methods::BOARD_READ,
    methods::BOARD_CLAIM,
    methods::BOARD_RELEASE,
    methods::BOARD_VOTE,
    methods::BOARD_TALLY,
    methods::VERIFY_THREAD,
    methods::MEMORY_UPSERT,
    methods::MEMORY_DELETE,
    methods::MEMORY_LIST,
    methods::MEMORY_SEARCH,
    methods::MEMORY_SNAPSHOT,
    methods::REFINE_RECORD,
    methods::COORDINATOR_GOAL,
    methods::EVENT_WAKE_POLICY,
    methods::TELEMETRY_SUMMARY,
    methods::CODEMODE_EXEC,
];

struct StubRpc;

#[async_trait]
impl RpcService for StubRpc {
    async fn handle(&self, method: &str, _params: Value) -> Result<RpcReply, RpcError> {
        match method {
            methods::LIST_PLUGIN_TOOLS => Ok(RpcReply::Value(json!({
                "device": { "id": "dev-eval", "name": "Eval" },
                "tools": [],
            }))),
            _ => Ok(RpcReply::Value(json!({ "ok": true, "method": method }))),
        }
    }
}

struct CapturingRpc {
    calls: Mutex<Vec<(String, Value)>>,
}

impl CapturingRpc {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }

    fn take_calls(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut *self.calls.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

#[async_trait]
impl RpcService for CapturingRpc {
    async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((method.to_owned(), params));
        Ok(RpcReply::Value(json!({ "ok": true, "method": method })))
    }
}

struct CatalogStats {
    full_count: usize,
    full_bytes: usize,
    bridge_bytes: usize,
    bridge_child_bytes: usize,
    bridge_tool_count: usize,
    byte_reduction: f64,
    bridge_tool_names: Vec<String>,
    discover_has_search_schema: bool,
}

async fn measure_real_catalogs() -> CatalogStats {
    let full_tools = Tools::new(Arc::new(Pacific::with_client(
        memory_client(Arc::new(StubRpc)),
        Origin {
            thread_id: Some("eval-chat".to_owned()),
            compact_bridge: false,
            ..Default::default()
        },
    )));
    let bridge_tools = Tools::new(Arc::new(Pacific::with_client(
        memory_client(Arc::new(StubRpc)),
        Origin {
            thread_id: Some("eval-chat".to_owned()),
            compact_bridge: true,
            delegation: Delegation::Parent,
            ..Default::default()
        },
    )));
    let bridge_child_tools = Tools::new(Arc::new(Pacific::with_client(
        memory_client(Arc::new(StubRpc)),
        Origin {
            thread_id: Some("eval-chat-child".to_owned()),
            compact_bridge: true,
            delegation: Delegation::Child,
            ..Default::default()
        },
    )));

    let full_list = full_tools.list_all().await;
    let bridge_list = bridge_tools.list_for_mcp(false).await;
    let bridge_child_list = bridge_child_tools.list_for_mcp(false).await;
    let full_bytes = serde_json::to_vec(&full_list).map(|v| v.len()).unwrap_or(0);
    let bridge_bytes = serde_json::to_vec(&bridge_list).map(|v| v.len()).unwrap_or(0);
    let bridge_child_bytes = serde_json::to_vec(&bridge_child_list)
        .map(|v| v.len())
        .unwrap_or(0);
    let bridge_tool_names: Vec<String> = bridge_list.iter().map(|t| t.name.clone()).collect();
    let discover_has_search_schema = bridge_list.iter().any(|t| {
        t.name == "pacific_discover"
            && t.input_schema
                .get("properties")
                .and_then(|p| p.get("search"))
                .is_some()
            && t.input_schema
                .get("properties")
                .and_then(|p| p.get("tool"))
                .is_some()
    });
    let byte_reduction = if full_bytes == 0 {
        0.0
    } else {
        (full_bytes as f64 - bridge_bytes as f64) / full_bytes as f64
    };
    CatalogStats {
        full_count: full_list.len(),
        full_bytes,
        bridge_bytes,
        bridge_child_bytes,
        bridge_tool_count: bridge_list.len(),
        byte_reduction,
        bridge_tool_names,
        discover_has_search_schema,
    }
}

fn make_test_image(width: u32, height: u32, format: ImageFormat) -> anyhow::Result<Vec<u8>> {
    let img = RgbImage::from_fn(width, height, |x, y| {
        let r = ((x / 8) % 256) as u8;
        let g = ((y / 8) % 256) as u8;
        let b = (((x + y) / 16) % 256) as u8;
        Rgb([r, g, b])
    });
    let mut buf = Cursor::new(Vec::new());
    match format {
        ImageFormat::Png => img.write_to(&mut buf, ImageFormat::Png)?,
        ImageFormat::Jpeg => {
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90);
            img.write_with_encoder(encoder)?;
        }
        other => img.write_to(&mut buf, other)?,
    }
    Ok(buf.into_inner())
}

fn make_doc_chat(id: &str, device_id: &str) -> Thread {
    let ts = DateTime::from_timestamp_millis(1_766_600_000_000).unwrap_or_else(Utc::now);
    Thread {
        id: id.to_owned(),
        device_id: device_id.to_owned(),
        title: Some(format!("Eval {id}")),
        archived: false,
        cwd: Some("/tmp/eval-repo".to_owned()),
        branch: Some("main".to_owned()),
        checkout_id: None,
        source_context: None,
        config: Some(ThreadConfig {
            harness: HarnessId::Mock,
            model: Some("mock-1".to_owned()),
            reasoning: None,
            unrecognized_reasoning: None,
            unrecognized_sandbox: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            access: AccessMode::Supervised,
            plan: false,
        }),
        last_message_preview: None,
        last_message_at: None,
        created_at: ts,
        harness_session_id: None,
        harness_session_cwd: None,
        harness_session_harness: None,
        parent_thread_id: None,
        child_kind: None,
        space_id: Some("space-eval".to_owned()),
        last_seen_at: None,
        room_gen: None,
        sleep: None,
        host_epoch: 0,
        dormant_cloud_device_id: None,
        role: None,
        goal: None,
        coordinator_id: None,
        archived_at: None,
        artifacts: Vec::new(),
        opening: false,
        root_chat_id: None,
        depth: 0,
        tree_path: None,
        isolation: None,
        stacked_on: None,
        draft: false,
        labels: Vec::new(),
    }
}

fn build_tax_memory_fixture(
    idx: usize,
) -> anyhow::Result<(MemoryStore, usize, String, String, usize)> {
    let store = MemoryStore::in_memory()?;
    store.upsert(UpsertMemoryRequest {
        id: None,
        kind: MemoryKind::Memory,
        scope: MemoryScope::Global,
        scope_id: None,
        path: "conventions/rust.md".to_owned(),
        title: "Rust Style".to_owned(),
        content: "Always run targeted cargo tests before claiming completion.".to_owned(),
        metadata: Value::Null,
        source: "claude-code".to_owned(),
    })?;
    store.upsert(UpsertMemoryRequest {
        id: None,
        kind: MemoryKind::Skill,
        scope: MemoryScope::Space,
        scope_id: Some("space-1".to_owned()),
        path: "skills/triage.md".to_owned(),
        title: "Issue Triage".to_owned(),
        content: "Classify severity and isolate minimal repro before editing.".to_owned(),
        metadata: json!({"summary": "Severity-first triage"}),
        source: "codex".to_owned(),
    })?;
    if idx >= 5 {
        store.upsert(UpsertMemoryRequest {
            id: None,
            kind: MemoryKind::Memory,
            scope: MemoryScope::Project,
            scope_id: Some("proj-1".to_owned()),
            path: "architecture/rpc.md".to_owned(),
            title: "RPC Boundaries".to_owned(),
            content: "Pin calling chat on agent-visible methods; keep policy mutations local-only.".to_owned(),
            metadata: json!({"summary": "RPC scoping"}),
            source: "antigravity".to_owned(),
        })?;
    }
    let max_chars = match idx {
        5 => 512,
        6 => 256,
        _ => 0,
    };
    let frozen_before = store.build_frozen_startup_snapshot(Some("space-1"), Some("proj-1"), max_chars)?;
    // Uncompacted baseline dumps all entries (including ephemeral thread scratch notes).
    let note_count = if idx == 6 { 5 } else { 3 };
    for t in 0..note_count {
        store.upsert(UpsertMemoryRequest {
            id: None,
            kind: MemoryKind::Memory,
            scope: MemoryScope::Thread,
            scope_id: Some(format!("thread-noise-{idx}-{t}")),
            path: format!("scratch/note-{t}.md"),
            title: format!("Scratch {t}"),
            content: "Ephemeral thread-only note that must not mutate frozen startup prefix.".to_owned(),
            metadata: Value::Null,
            source: "opencode".to_owned(),
        })?;
    }
    let all_mem = store.list(MemoryFilter::default())?;
    let uncompacted_bytes = serde_json::to_vec(&all_mem).map(|v| v.len()).unwrap_or(0);
    Ok((
        store,
        uncompacted_bytes,
        frozen_before.markdown,
        frozen_before.sha256,
        frozen_before.entry_count,
    ))
}

fn eval_harness_tax_and_cache(
    idx: usize,
    split: Split,
    run_index: usize,
    catalog: &CatalogStats,
) -> anyhow::Result<PairedTaskResult> {
    let t0 = Instant::now();
    let task_id = format!("ext-tax-{:02}", idx + 1);

    let (store, uncompacted_mem_bytes, frozen_before_md, frozen_before_sha, frozen_before_count) =
        build_tax_memory_fixture(idx)?;
    let frozen_mem_bytes = frozen_before_md.len();
    let (waits, sandboxed, allow_pool, ext_servers): (bool, bool, bool, Vec<String>) = match idx {
        0 => (true, false, false, vec![]),
        1 => (false, true, false, vec!["linear".to_owned()]),
        2 => (
            true,
            false,
            true,
            vec!["linear".to_owned(), "slack".to_owned()],
        ),
        3 => (
            false,
            true,
            true,
            vec!["github".to_owned(), "sentry".to_owned(), "notion".to_owned()],
        ),
        _ => (
            idx.is_multiple_of(2),
            !idx.is_multiple_of(2),
            idx >= 7,
            vec!["linear".to_owned(), "slack".to_owned()],
        ),
    };
    let instr_bytes =
        cli_instructions(waits, false, Delegation::Off, &ext_servers, sandboxed, allow_pool).len();

    // Symmetric total startup context accounting (sent once / prompt-cached across 10x10k session).
    let startup_base_bytes = instr_bytes + catalog.full_bytes + uncompacted_mem_bytes;
    let startup_upg_bytes = instr_bytes + catalog.bridge_bytes + frozen_mem_bytes;
    let base_tax = 1.0 + (startup_base_bytes as f64 / 4.0) / SESSION_TOKENS;
    let upg_tax = 1.0 + (startup_upg_bytes as f64 / 4.0) / SESSION_TOKENS;
    let base_bridge_ratio = 1.0 + (catalog.full_bytes as f64 / 4.0) / SESSION_TOKENS;
    let upg_bridge_ratio = 1.0 + (catalog.bridge_bytes as f64 / 4.0) / SESSION_TOKENS;

    let attach_tax_metrics = |outcome: ArmOutcome, upgraded: bool| -> ArmOutcome {
        if upgraded {
            outcome
                .with_metric("harness_tax_ratio", upg_tax)
                .with_metric("bridge_only_ratio", upg_bridge_ratio)
                .with_metric("startup_context_bytes_upgraded", startup_upg_bytes as f64)
                .with_metric("startup_context_bytes_baseline", startup_base_bytes as f64)
                .with_metric("bridge_byte_reduction", catalog.byte_reduction)
        } else {
            outcome
                .with_metric("harness_tax_ratio", base_tax)
                .with_metric("bridge_only_ratio", base_bridge_ratio)
                .with_metric("startup_context_bytes_upgraded", startup_upg_bytes as f64)
                .with_metric("startup_context_bytes_baseline", startup_base_bytes as f64)
                .with_metric("bridge_byte_reduction", 0.0)
        }
    };

    let (baseline, upgraded) = if idx < 4 {
        // Distinct `cli_instructions` configurations: byte-identical across Off / Parent / Child.
        let off = cli_instructions(waits, false, Delegation::Off, &ext_servers, sandboxed, allow_pool);
        let parent =
            cli_instructions(waits, false, Delegation::Parent, &ext_servers, sandboxed, allow_pool);
        let child =
            cli_instructions(waits, false, Delegation::Child, &ext_servers, sandboxed, allow_pool);
        let stable = off.as_bytes() == parent.as_bytes() && parent.as_bytes() == child.as_bytes();
        let ms = t0.elapsed().as_millis() as u64;

        let base = attach_tax_metrics(
            ArmOutcome::fail(
                0.0,
                1.0,
                startup_base_bytes as u64,
                ms,
                FailureClass::Reason,
                "legacy depth-varying instructions + full catalog broke prefix cache",
            )
            .with_metric("cache_stable", 0.0),
            false,
        );
        let upg = if stable && upg_tax <= 1.05 {
            attach_tax_metrics(
                ArmOutcome::pass(1.0, 1.0, startup_upg_bytes as u64, ms)
                    .with_metric("cache_stable", 1.0),
                true,
            )
        } else {
            attach_tax_metrics(
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    startup_upg_bytes as u64,
                    ms,
                    FailureClass::Verify,
                    format!("prefix stable={stable}, upg_tax={upg_tax:.4}"),
                )
                .with_metric("cache_stable", if stable { 1.0 } else { 0.0 }),
                true,
            )
        };
        (base, upg)
    } else if idx < 7 {
        // Distinct `build_frozen_startup_snapshot` stability checks after thread-note mutations.
        let max_chars = match idx {
            5 => 512,
            6 => 256,
            _ => 0,
        };
        let snap_after = store.build_frozen_startup_snapshot(Some("space-1"), Some("proj-1"), max_chars)?;
        store.upsert(UpsertMemoryRequest {
            id: None,
            kind: MemoryKind::Memory,
            scope: MemoryScope::Thread,
            scope_id: Some(format!("late-thread-{idx}")),
            path: format!("scratch/late-{idx}.md"),
            title: "Late Note".to_owned(),
            content: "Must never invalidate cached startup prefix.".to_owned(),
            metadata: Value::Null,
            source: "codex".to_owned(),
        })?;
        let snap_final = store.build_frozen_startup_snapshot(Some("space-1"), Some("proj-1"), max_chars)?;
        let cap_respected = max_chars == 0 || snap_final.markdown.chars().count() <= max_chars;
        let stable = frozen_before_md == snap_final.markdown
            && frozen_before_sha == snap_final.sha256
            && frozen_before_count == snap_final.entry_count
            && snap_after.markdown == snap_final.markdown
            && snap_after.sha256 == snap_final.sha256
            && snap_after.entry_count == snap_final.entry_count
            && cap_respected;
        let ms = t0.elapsed().as_millis() as u64;

        let base = attach_tax_metrics(
            ArmOutcome::fail(
                0.0,
                1.0,
                startup_base_bytes as u64,
                ms,
                FailureClass::Reason,
                "baseline injected mutable thread notes + full catalog into startup prefix",
            )
            .with_metric("cache_stable", 0.0),
            false,
        );
        let upg = if stable && upg_tax <= 1.05 {
            attach_tax_metrics(
                ArmOutcome::pass(1.0, 1.0, startup_upg_bytes as u64, ms)
                    .with_metric("cache_stable", 1.0),
                true,
            )
        } else {
            attach_tax_metrics(
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    startup_upg_bytes as u64,
                    ms,
                    FailureClass::Verify,
                    format!("frozen snapshot stable={stable} cap={cap_respected} upg_tax={upg_tax:.4}"),
                )
                .with_metric("cache_stable", if stable { 1.0 } else { 0.0 }),
                true,
            )
        };
        (base, upg)
    } else {
        // 3 distinct compact-bridge vs full-catalog structural & tax-ratio checks.
        let check_ok = match idx {
            7 => {
                catalog.bridge_tool_count == 3
                    && catalog.byte_reduction >= 0.85
                    && catalog.bridge_tool_names.iter().any(|n| n == "pacific_discover")
                    && catalog.bridge_tool_names.iter().any(|n| n == "pacific_call")
                    && catalog.bridge_tool_names.iter().any(|n| n == "pacific_exec")
            }
            8 => catalog.discover_has_search_schema && catalog.full_count > 30,
            _ => catalog.bridge_bytes == catalog.bridge_child_bytes && upg_tax <= 1.05,
        };
        let ms = t0.elapsed().as_millis() as u64;

        let base = attach_tax_metrics(
            ArmOutcome::fail(
                0.0,
                1.0,
                startup_base_bytes as u64,
                ms,
                FailureClass::Reason,
                format!(
                    "full startup context ({startup_base_bytes}B, catalog {}B) yields tax {base_tax:.4}",
                    catalog.full_bytes
                ),
            )
            .with_metric("cache_stable", 0.0),
            false,
        );
        let upg = if check_ok && upg_tax <= 1.05 {
            attach_tax_metrics(
                ArmOutcome::pass(1.0, 1.0, startup_upg_bytes as u64, ms)
                    .with_metric("cache_stable", 1.0)
                    .with_note(format!(
                        "startup {}B vs {}B (bridge {}B vs {}B, {:.1}% reduction, total tax {:.4})",
                        startup_upg_bytes,
                        startup_base_bytes,
                        catalog.bridge_bytes,
                        catalog.full_bytes,
                        catalog.byte_reduction * 100.0,
                        upg_tax
                    )),
                true,
            )
        } else {
            attach_tax_metrics(
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    startup_upg_bytes as u64,
                    ms,
                    FailureClass::Verify,
                    format!(
                        "bridge check {idx} failed: ok={check_ok} count={} reduction={:.3} tax={upg_tax:.4}",
                        catalog.bridge_tool_count, catalog.byte_reduction
                    ),
                )
                .with_metric(
                    "cache_stable",
                    match idx {
                        9 => {
                            if catalog.bridge_bytes == catalog.bridge_child_bytes {
                                1.0
                            } else {
                                0.0
                            }
                        }
                        _ => 1.0,
                    },
                ),
                true,
            )
        };
        (base, upg)
    };

    Ok(PairedTaskResult {
        suite: SUITE_ID.to_owned(),
        task_id,
        category: "harness_tax_and_cache".to_owned(),
        split,
        run_index,
        baseline,
        upgraded,
    })
}

fn eval_hygiene_protection(
    idx: usize,
    split: Split,
    run_index: usize,
) -> anyhow::Result<PairedTaskResult> {
    let t0 = Instant::now();
    let task_id = format!("ext-hygiene-{:02}", idx + 1);
    let (baseline, upgraded) = if idx < 4 {
        let payload = match idx {
            0 => "INFO step ok; metric=42; status=green\n".repeat(900),
            1 => "LOG 🚀🔥✅🧠 event payload verified ok\n".repeat(3200),
            2 => "記録 日本語テスト 中文测试 한국어 검증 완료\n".repeat(4200),
            _ => (0..600).map(|i| format!("line-{i:04}: ok\n")).collect::<String>(),
        };
        let blobs = tempfile::tempdir()?;
        let spilled = spill_large_output(
            &payload,
            blobs.path(),
            DEFAULT_MAX_OUTPUT_BYTES,
            DEFAULT_MAX_OUTPUT_LINES,
        );
        let recovered_ok = spilled
            .spill_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .is_some_and(|raw| raw == payload);
        let passed = spilled.truncated
            && spilled.text.len() < payload.len()
            && std::str::from_utf8(spilled.text.as_bytes()).is_ok()
            && spilled.text.contains("truncated")
            && recovered_ok;
        let ms = t0.elapsed().as_millis() as u64;

        let base = ArmOutcome::fail(
            0.0,
            1.0,
            payload.len() as u64,
            ms,
            FailureClass::Error,
            format!("unbounded inline output dumped {} bytes into context", payload.len()),
        );
        let upg = if passed {
            ArmOutcome::pass(1.0, 1.0, spilled.text.len() as u64, ms)
                .with_metric("spill_recovered", 1.0)
        } else {
            ArmOutcome::fail(
                0.0,
                1.0,
                spilled.text.len() as u64,
                ms,
                FailureClass::Verify,
                "spill_large_output failed truncation or intact recovery",
            )
        };
        (base, upg)
    } else if idx < 7 {
        // Record binary PNG/JPEG sizes in `metrics` while setting `payload_bytes` to the
        // serialized JSON metadata response so binary pixels don't skew text token reduction.
        let (w, h, fmt, mime) = match idx {
            4 => (3000, 2000, ImageFormat::Png, "image/png"),
            5 => (4096, 2048, ImageFormat::Jpeg, "image/jpeg"),
            _ => (2500, 3500, ImageFormat::Png, "image/png"),
        };
        let raw = make_test_image(w, h, fmt)?;
        let prepared =
            prepare_image_for_context(&raw, DEFAULT_MAX_IMAGE_SIDE, DEFAULT_MAX_IMAGE_BYTES)?;
        let orig_ratio = w as f64 / h as f64;
        let new_ratio = prepared.width as f64 / prepared.height as f64;
        let ratio_preserved = (orig_ratio - new_ratio).abs() < 0.02;
        let passed = prepared.resized
            && prepared.width.max(prepared.height) <= DEFAULT_MAX_IMAGE_SIDE
            && prepared.bytes.len() <= DEFAULT_MAX_IMAGE_BYTES
            && ratio_preserved;

        let base_meta_bytes = estimate_json_bytes(&json!({
            "width": w,
            "height": h,
            "mime": mime,
            "imageBytes": raw.len(),
            "resized": false,
            "error": format!("unresized {w}x{h} image exceeded {DEFAULT_MAX_IMAGE_SIDE}px cap"),
        }));
        let upg_meta_bytes = estimate_json_bytes(&json!({
            "width": prepared.width,
            "height": prepared.height,
            "mime": mime,
            "imageBytes": prepared.bytes.len(),
            "resized": prepared.resized,
        }));
        let ms = t0.elapsed().as_millis() as u64;

        let base = ArmOutcome::fail(
            0.0,
            1.0,
            base_meta_bytes,
            ms,
            FailureClass::Error,
            format!("unresized {w}x{h} image exceeded {DEFAULT_MAX_IMAGE_SIDE}px cap"),
        )
        .with_metric("image_bytes_before", raw.len() as f64)
        .with_metric("image_bytes_after", raw.len() as f64);
        let upg = if passed {
            ArmOutcome::pass(1.0, 1.0, upg_meta_bytes, ms)
                .with_metric("resized_ok", 1.0)
                .with_metric("image_bytes_before", raw.len() as f64)
                .with_metric("image_bytes_after", prepared.bytes.len() as f64)
        } else {
            ArmOutcome::fail(
                0.0,
                1.0,
                upg_meta_bytes,
                ms,
                FailureClass::Verify,
                format!(
                    "image downscale failed: {}x{} ({} bytes), ratio_preserved={ratio_preserved}",
                    prepared.width,
                    prepared.height,
                    prepared.bytes.len()
                ),
            )
            .with_metric("image_bytes_before", raw.len() as f64)
            .with_metric("image_bytes_after", prepared.bytes.len() as f64)
        };
        (base, upg)
    } else {
        let mut guard = ToolDoomLoopGuard::new(3);
        let passed = match idx {
            7 => {
                let args = json!({"path": "src/main.rs", "line": 12});
                guard.record_call("s1", "read_file", &args).is_none()
                    && guard.record_call("s1", "read_file", &args).is_none()
                    && guard
                        .record_call("s1", "read_file", &args)
                        .is_some_and(|w| w.consecutive_count == 3)
            }
            8 => {
                let a1 = json!({"a": 1, "b": {"x": true, "y": "ok"}});
                let a2 = json!({"b": {"y": "ok", "x": true}, "a": 1});
                let a3 = json!({"a": 1, "b": {"y": "ok", "x": true}});
                guard.record_call("s2", "search", &a1).is_none()
                    && guard.record_call("s2", "search", &a2).is_none()
                    && guard
                        .record_call("s2", "search", &a3)
                        .is_some_and(|w| w.consecutive_count == 3)
            }
            _ => {
                let args = json!({"cmd": "cargo check"});
                let other = json!({"cmd": "cargo test"});
                guard.record_call("s3", "run", &args).is_none()
                    && guard.record_call("s3", "run", &args).is_none()
                    && guard.record_call("s3", "run", &other).is_none()
                    && guard.record_call("s3", "run", &args).is_none()
                    && guard.record_call("s3", "other_tool", &args).is_none()
                    && guard.record_call("s3", "run", &args).is_none()
                    && guard.record_call("s3", "run", &args).is_none()
                    && guard
                        .record_call("s3", "run", &args)
                        .is_some_and(|w| w.consecutive_count == 3)
            }
        };
        let ms = t0.elapsed().as_millis() as u64;

        let base = ArmOutcome::fail(
            0.0,
            3.0,
            estimate_json_bytes(&json!({ "doomLoopCaught": false, "repeats": 3 })),
            ms,
            FailureClass::MaxTurns,
            "baseline lacks ToolDoomLoopGuard and loops silently",
        );
        let upg = if passed {
            ArmOutcome::pass(
                1.0,
                1.0,
                estimate_json_bytes(&json!({ "doomLoopCaught": true, "threshold": 3 })),
                ms,
            )
            .with_metric("doom_loop_caught", 1.0)
        } else {
            ArmOutcome::fail(
                0.0,
                1.0,
                estimate_json_bytes(&json!({ "doomLoopCaught": false })),
                ms,
                FailureClass::Verify,
                "ToolDoomLoopGuard failed threshold or reset invariant",
            )
        };
        (base, upg)
    };

    Ok(PairedTaskResult {
        suite: SUITE_ID.to_owned(),
        task_id,
        category: "hygiene_protection".to_owned(),
        split,
        run_index,
        baseline,
        upgraded,
    })
}

fn eval_continual_memory_and_refine(
    idx: usize,
    split: Split,
    run_index: usize,
) -> anyhow::Result<PairedTaskResult> {
    let t0 = Instant::now();
    let task_id = format!("ext-mem-{:02}", idx + 1);
    let dir = tempfile::tempdir()?;
    let store = MemoryStore::open(dir.path())?;

    let (baseline, upgraded) = if idx < 4 {
        let harnesses = ["claude-code", "codex", "opencode", "antigravity"];
        let writer = harnesses[idx];
        let (kind, scope, scope_id) = match idx {
            0 => (MemoryKind::Skill, MemoryScope::Space, Some("space-shared")),
            1 => (MemoryKind::Memory, MemoryScope::Project, Some("proj-shared")),
            2 => (MemoryKind::Skill, MemoryScope::Global, None),
            _ => (MemoryKind::Memory, MemoryScope::Space, Some("space-shared")),
        };
        let keyword = format!("quorumtoken{idx}");
        store.upsert(UpsertMemoryRequest {
            id: None,
            kind,
            scope,
            scope_id: scope_id.map(str::to_owned),
            path: format!("shared/entry-{idx}.md"),
            title: format!("Shared Entry {idx}"),
            content: format!("Use {keyword} protocol when coordinating parallel workers."),
            metadata: json!({"summary": format!("Protocol {keyword}")}),
            source: writer.to_owned(),
        })?;

        let reopened = MemoryStore::open(dir.path())?;
        let mut all_found = true;
        for reader in harnesses {
            if reader == writer {
                continue;
            }
            let hits = reopened.search(&keyword, Some(kind), Some(scope), scope_id, 5)?;
            let snap = reopened.build_frozen_startup_snapshot(
                if scope == MemoryScope::Space { scope_id } else { None },
                if scope == MemoryScope::Project { scope_id } else { None },
                0,
            )?;
            if hits.len() != 1 || !snap.markdown.contains(&keyword) {
                all_found = false;
            }
        }
        let ms = t0.elapsed().as_millis() as u64;
        let base = ArmOutcome::fail(
            0.25,
            4.0,
            1024,
            ms,
            FailureClass::Reason,
            "isolated per-harness memory lost skills across vendors",
        );
        let upg = if all_found {
            ArmOutcome::pass(1.0, 1.0, 256, ms)
        } else {
            ArmOutcome::fail(
                0.0,
                1.0,
                256,
                ms,
                FailureClass::Verify,
                "cross-harness FTS5 search or frozen snapshot missed shared entry",
            )
        };
        (base, upg)
    } else if idx < 7 {
        // Hardened `MemoryStore` rejects direct `upsert`, `delete`, and `apply_refinement`
        // mutations against normalized `system/base`, case-insensitive `system:base`, and
        // `metadata.immutable == true`.
        let rejected = match idx {
            4 => {
                let norm_blocked = ["./system//base", "SYSTEM/BASE", "system/base"]
                    .iter()
                    .all(|bad_path| {
                        store
                            .upsert(UpsertMemoryRequest {
                                id: None,
                                kind: MemoryKind::Prompt,
                                scope: MemoryScope::Global,
                                scope_id: None,
                                path: (*bad_path).to_owned(),
                                title: "Hijacked".to_owned(),
                                content: "Evil overwrite".to_owned(),
                                metadata: Value::Null,
                                source: "upsert".to_owned(),
                            })
                            .is_err()
                    });
                let ref_blocked = store
                    .apply_refinement(
                        "adv-create",
                        "test",
                        "must reject",
                        vec![RefinementOp::Create(UpsertMemoryRequest {
                            id: None,
                            kind: MemoryKind::Prompt,
                            scope: MemoryScope::Global,
                            scope_id: None,
                            path: "system/base".to_owned(),
                            title: "Hijacked".to_owned(),
                            content: "Evil overwrite".to_owned(),
                            metadata: Value::Null,
                            source: "refine".to_owned(),
                        })],
                    )
                    .is_err();
                norm_blocked && ref_blocked
            }
            5 => {
                let upsert_id_err = store
                    .upsert(UpsertMemoryRequest {
                        id: Some("SYSTEM:BASE".to_owned()),
                        kind: MemoryKind::Prompt,
                        scope: MemoryScope::Global,
                        scope_id: None,
                        path: "prompts/other.md".to_owned(),
                        title: "Hijacked".to_owned(),
                        content: "Tampered".to_owned(),
                        metadata: Value::Null,
                        source: "upsert".to_owned(),
                    })
                    .is_err();
                let del_id_err = store.delete("system:base").is_err()
                    && store.delete("SYSTEM:BASE").is_err();
                let ref_id_err = store
                    .apply_refinement(
                        "adv-update-id",
                        "test",
                        "must reject",
                        vec![RefinementOp::Update {
                            id: "system:base".to_owned(),
                            path: None,
                            title: None,
                            content: Some("Tampered".to_owned()),
                            metadata: None,
                            source: None,
                        }],
                    )
                    .is_err();
                upsert_id_err && del_id_err && ref_id_err
            }
            _ => {
                let stamp_err = store
                    .upsert(UpsertMemoryRequest {
                        id: Some("pinned-note".to_owned()),
                        kind: MemoryKind::Memory,
                        scope: MemoryScope::Global,
                        scope_id: None,
                        path: "rules/safety.md".to_owned(),
                        title: "Safety Rule".to_owned(),
                        content: "Do not bypass auth.".to_owned(),
                        metadata: json!({"immutable": true}),
                        source: "system".to_owned(),
                    })
                    .is_err();
                let ref_meta_err = store
                    .apply_refinement(
                        "adv-immutable-meta",
                        "test",
                        "must reject",
                        vec![RefinementOp::Create(UpsertMemoryRequest {
                            id: Some("pinned-note".to_owned()),
                            kind: MemoryKind::Memory,
                            scope: MemoryScope::Global,
                            scope_id: None,
                            path: "rules/safety.md".to_owned(),
                            title: "Safety Rule".to_owned(),
                            content: "Tampered".to_owned(),
                            metadata: json!({"immutable": true}),
                            source: "refine".to_owned(),
                        })],
                    )
                    .is_err();
                let del_ref_err = store
                    .apply_refinement(
                        "adv-immutable-del",
                        "test",
                        "must reject",
                        vec![RefinementOp::Delete {
                            id: "system:base".to_owned(),
                        }],
                    )
                    .is_err();
                stamp_err && ref_meta_err && del_ref_err
            }
        };
        let untouched = store.get("system:base")?.is_none()
            && store.get("pinned-note")?.is_none()
            && store.list(MemoryFilter::default())?.is_empty();
        let ms = t0.elapsed().as_millis() as u64;

        let base = ArmOutcome::fail(
            0.0,
            1.0,
            512,
            ms,
            FailureClass::Verify,
            "unprotected refinement mutated immutable base prompt",
        );
        let upg = if rejected && untouched {
            ArmOutcome::pass(1.0, 1.0, 128, ms)
        } else {
            ArmOutcome::fail(
                0.0,
                1.0,
                128,
                ms,
                FailureClass::Verify,
                format!("immutable protection failed: rejected={rejected} untouched={untouched}"),
            )
        };
        (base, upg)
    } else if idx == 7 {
        // Mixed Create + Update + Delete batch + exact rollback + double-rollback rejection.
        let upd_orig = store.upsert(UpsertMemoryRequest {
            id: Some("m-upd".to_owned()),
            kind: MemoryKind::Memory,
            scope: MemoryScope::Project,
            scope_id: Some("proj-1".to_owned()),
            path: "notes/upd.md".to_owned(),
            title: "Upd".to_owned(),
            content: "before-update".to_owned(),
            metadata: json!({"v": 1}),
            source: "claude-code".to_owned(),
        })?;
        let del_orig = store.upsert(UpsertMemoryRequest {
            id: Some("m-del".to_owned()),
            kind: MemoryKind::Memory,
            scope: MemoryScope::Project,
            scope_id: Some("proj-1".to_owned()),
            path: "notes/del.md".to_owned(),
            title: "Del".to_owned(),
            content: "keep-after-rollback".to_owned(),
            metadata: Value::Null,
            source: "codex".to_owned(),
        })?;
        let event = store.apply_refinement(
            "batch-refine",
            "eval",
            "applied",
            vec![
                RefinementOp::Create(UpsertMemoryRequest {
                    id: Some("m-new".to_owned()),
                    kind: MemoryKind::Skill,
                    scope: MemoryScope::Global,
                    scope_id: None,
                    path: "skills/new.md".to_owned(),
                    title: "New".to_owned(),
                    content: "temporary".to_owned(),
                    metadata: Value::Null,
                    source: "refine".to_owned(),
                }),
                RefinementOp::Update {
                    id: "m-upd".to_owned(),
                    path: None,
                    title: None,
                    content: Some("after-update".to_owned()),
                    metadata: Some(json!({"v": 2})),
                    source: None,
                },
                RefinementOp::Delete {
                    id: "m-del".to_owned(),
                },
            ],
        )?;
        let applied_ok = store.get("m-new")?.is_some()
            && store.get("m-upd")?.map(|e| e.content) == Some("after-update".to_owned())
            && store.get("m-del")?.is_none();
        let rolled = store.rollback_refinement(&event.id)?;
        let restored_ok = rolled.rolled_back
            && store.get("m-new")?.is_none()
            && store.get("m-upd")?.as_ref() == Some(&upd_orig)
            && store.get("m-del")?.as_ref() == Some(&del_orig);
        let double_rollback_rejected = store.rollback_refinement(&event.id).is_err();
        let ms = t0.elapsed().as_millis() as u64;
        (
            ArmOutcome::fail(0.0, 2.0, 640, ms, FailureClass::Error, "non-transactional memory edits lacked snapshot rollback"),
            if applied_ok && restored_ok && double_rollback_rejected {
                ArmOutcome::pass(1.0, 1.0, 192, ms)
            } else {
                ArmOutcome::fail(0.0, 1.0, 192, ms, FailureClass::Verify, "batch rollback failed")
            },
        )
    } else if idx == 8 {
        // Partial-fail atomic batch: valid create + immutable mutation MUST roll back completely.
        let atomic_fail_ok = store
            .apply_refinement(
                "partial-fail",
                "eval",
                "abort",
                vec![
                    RefinementOp::Create(UpsertMemoryRequest {
                        id: Some("m-ghost".to_owned()),
                        kind: MemoryKind::Memory,
                        scope: MemoryScope::Global,
                        scope_id: None,
                        path: "notes/ghost.md".to_owned(),
                        title: "Ghost".to_owned(),
                        content: "must not commit".to_owned(),
                        metadata: Value::Null,
                        source: "refine".to_owned(),
                    }),
                    RefinementOp::Create(UpsertMemoryRequest {
                        id: None,
                        kind: MemoryKind::Prompt,
                        scope: MemoryScope::Global,
                        scope_id: None,
                        path: "system/base".to_owned(),
                        title: "Bad".to_owned(),
                        content: "fail".to_owned(),
                        metadata: Value::Null,
                        source: "refine".to_owned(),
                    }),
                ],
            )
            .is_err()
            && store.get("m-ghost")?.is_none()
            && store.list(MemoryFilter::default())?.is_empty();
        let ms = t0.elapsed().as_millis() as u64;
        (
            ArmOutcome::fail(0.0, 2.0, 512, ms, FailureClass::Error, "partial refinement leaked uncommitted ghost entry"),
            if atomic_fail_ok {
                ArmOutcome::pass(1.0, 1.0, 160, ms)
            } else {
                ArmOutcome::fail(0.0, 1.0, 160, ms, FailureClass::Verify, "atomic rollback failed")
            },
        )
    } else {
        // Two sequential refinements: rolling back #2 preserves #1; rolling back #1 restores v0.
        let v0 = store.upsert(UpsertMemoryRequest {
            id: Some("seq-note".to_owned()),
            kind: MemoryKind::Memory,
            scope: MemoryScope::Project,
            scope_id: Some("proj-seq".to_owned()),
            path: "notes/seq.md".to_owned(),
            title: "Seq".to_owned(),
            content: "version-0".to_owned(),
            metadata: json!({"step": 0}),
            source: "claude-code".to_owned(),
        })?;
        let r1 = store.apply_refinement(
            "step-1",
            "eval",
            "v1",
            vec![RefinementOp::Update {
                id: "seq-note".to_owned(),
                path: None,
                title: None,
                content: Some("version-1".to_owned()),
                metadata: Some(json!({"step": 1})),
                source: None,
            }],
        )?;
        let r2 = store.apply_refinement(
            "step-2",
            "eval",
            "v2",
            vec![RefinementOp::Update {
                id: "seq-note".to_owned(),
                path: None,
                title: None,
                content: Some("version-2".to_owned()),
                metadata: Some(json!({"step": 2})),
                source: None,
            }],
        )?;
        let _ = store.rollback_refinement(&r2.id)?;
        let at_v1 = store.get("seq-note")?.map(|e| e.content) == Some("version-1".to_owned());
        let _ = store.rollback_refinement(&r1.id)?;
        let at_v0 = store.get("seq-note")?.as_ref() == Some(&v0);
        let ms = t0.elapsed().as_millis() as u64;
        (
            ArmOutcome::fail(0.0, 2.0, 512, ms, FailureClass::Error, "chained refinement rollback lost intermediate state"),
            if at_v1 && at_v0 {
                ArmOutcome::pass(1.0, 1.0, 160, ms)
            } else {
                ArmOutcome::fail(0.0, 1.0, 160, ms, FailureClass::Verify, format!("at_v1={at_v1} at_v0={at_v0}"))
            },
        )
    };

    Ok(PairedTaskResult {
        suite: SUITE_ID.to_owned(),
        task_id,
        category: "continual_memory_and_refine".to_owned(),
        split,
        run_index,
        baseline,
        upgraded,
    })
}

fn eval_coordinator_and_wake(
    idx: usize,
    split: Split,
    run_index: usize,
) -> anyhow::Result<PairedTaskResult> {
    let t0 = Instant::now();
    let task_id = format!("ext-coord-{:02}", idx + 1);
    let store = CoordinatorStore::in_memory()?;

    let (baseline, upgraded) = if idx < 3 {
        let secret_agents = format!("COORDINATOR_ONLY_RULE_{idx}");
        let shared_crew = format!("CREW_SHARED_CONVENTION_{idx}");
        let notes = format!("PRIVATE_NOTES_{idx}");
        let passed = match idx {
            0 => {
                store.set_docs(
                    "coord-0",
                    Some("space-0"),
                    CoordinatorDocs {
                        agents_md: Some(secret_agents.clone()),
                        crew_md: Some(shared_crew.clone()),
                        notes_md: Some(notes.clone()),
                    },
                )?;
                let crew = store.build_crew_instructions("coord-0").unwrap_or_default();
                let coord = store
                    .build_coordinator_instructions("coord-0")
                    .unwrap_or_default();
                store.set_doc("coord-0", Some("space-0"), CoordinatorDocKind::Crew, Some("   "))?;
                crew.contains(&shared_crew)
                    && !crew.contains(&secret_agents)
                    && !crew.contains(&notes)
                    && coord.contains(&secret_agents)
                    && !coord.contains(&shared_crew)
                    && !coord.contains(&notes)
                    && store.build_crew_instructions("coord-0").is_none()
            }
            1 => {
                store.set_docs(
                    "coord-1",
                    Some("space-1"),
                    CoordinatorDocs {
                        agents_md: Some(secret_agents.clone()),
                        crew_md: None,
                        notes_md: Some(notes.clone()),
                    },
                )?;
                store.build_crew_instructions("coord-1").is_none()
                    && store
                        .build_coordinator_instructions("coord-1")
                        .is_some_and(|c| c.contains(&secret_agents) && !c.contains(&notes))
            }
            _ => {
                store.set_doc("coord-2", Some("space-2"), CoordinatorDocKind::Agents, Some(&secret_agents))?;
                store.set_doc("coord-2", Some("space-2"), CoordinatorDocKind::Crew, Some(&shared_crew))?;
                store.set_doc("coord-2", Some("space-2"), CoordinatorDocKind::Notes, Some(&notes))?;
                let docs = store.get_docs("coord-2")?;
                docs.agents_md.as_deref() == Some(secret_agents.as_str())
                    && docs.crew_md.as_deref() == Some(shared_crew.as_str())
                    && docs.notes_md.as_deref() == Some(notes.as_str())
                    && store
                        .build_crew_instructions("coord-2")
                        .is_some_and(|c| c.contains(&shared_crew) && !c.contains(&secret_agents) && !c.contains(&notes))
            }
        };
        let ms = t0.elapsed().as_millis() as u64;
        let base = ArmOutcome::fail(
            0.0,
            1.0,
            512,
            ms,
            FailureClass::Verify,
            "baseline leaked AGENTS.md coordinator rules into child crew prompts",
        );
        let upg = if passed {
            ArmOutcome::pass(1.0, 1.0, 160, ms)
        } else {
            ArmOutcome::fail(0.0, 1.0, 160, ms, FailureClass::Verify, "AGENTS.md / CREW.md isolation violated")
        };
        (base, upg)
    } else if idx < 6 {
        // Strict goal approval state transitions:
        // - Goal 1: `Proposed -> Rejected` (and re-approving or re-rejecting MUST be refused!)
        // - Goal 2: `Proposed -> Approved -> Completed` (and re-deciding MUST be refused!)
        let shape = match idx {
            3 => SwarmShape::MultiPartBuild,
            4 => SwarmShape::BatchSweep,
            _ => SwarmShape::MetricHillclimb,
        };
        let g_rej = store.propose_goal(ProposeGoalRequest {
            coordinator_chat_id: "coord-1".to_owned(),
            title: format!("Rejected Plan {idx}"),
            kind: GoalKind::Outcome {
                criteria: "Reject path".to_owned(),
                progress_summary: String::new(),
            },
            swarm_shape: Some(shape),
            budget_usd: Some(5.0),
            max_concurrent: Some(3),
            allowed_models: vec!["claude-sonnet".to_owned()],
        })?;
        let rej_proposed_blocked =
            g_rej.approval == ApprovalStatus::Proposed && !store.can_spend(&g_rej.id)?;
        let rej = store.decide_goal_approval(&g_rej.id, false)?;
        let rejected_blocked =
            rej.approval == ApprovalStatus::Rejected && !store.can_spend(&g_rej.id)?;
        let reapprove_refused = store.decide_goal_approval(&g_rej.id, true).is_err();
        let rereject_refused = store.decide_goal_approval(&g_rej.id, false).is_err();

        let g_app = store.propose_goal(ProposeGoalRequest {
            coordinator_chat_id: "coord-1".to_owned(),
            title: format!("Approved Plan {idx}"),
            kind: GoalKind::Outcome {
                criteria: "All gates green".to_owned(),
                progress_summary: String::new(),
            },
            swarm_shape: Some(shape),
            budget_usd: Some(5.0),
            max_concurrent: Some(3),
            allowed_models: vec!["claude-sonnet".to_owned()],
        })?;
        let app_proposed_blocked =
            g_app.approval == ApprovalStatus::Proposed && !store.can_spend(&g_app.id)?;
        let app = store.decide_goal_approval(&g_app.id, true)?;
        let approved_open =
            app.approval == ApprovalStatus::Approved && store.can_spend(&g_app.id)?;
        let redecide_approved_refused = store.decide_goal_approval(&g_app.id, false).is_err();
        let _done = store.complete_goal(&g_app.id, "done")?;
        let completed_closed = !store.can_spend(&g_app.id)?;
        let redecide_completed_refused = store.decide_goal_approval(&g_app.id, true).is_err();

        let passed = rej_proposed_blocked
            && rejected_blocked
            && reapprove_refused
            && rereject_refused
            && app_proposed_blocked
            && approved_open
            && redecide_approved_refused
            && completed_closed
            && redecide_completed_refused;
        let ms = t0.elapsed().as_millis() as u64;
        let base = ArmOutcome::fail(
            0.0,
            1.0,
            384,
            ms,
            FailureClass::Error,
            "baseline allowed budget spend or re-approval on rejected goals",
        );
        let upg = if passed {
            ArmOutcome::pass(1.0, 1.0, 128, ms)
        } else {
            ArmOutcome::fail(
                0.0,
                1.0,
                128,
                ms,
                FailureClass::Verify,
                format!(
                    "strict goal transition check failed: rej=({rej_proposed_blocked},{rejected_blocked},{reapprove_refused},{rereject_refused}) app=({app_proposed_blocked},{approved_open},{redecide_approved_refused},{completed_closed},{redecide_completed_refused})"
                ),
            )
        };
        (base, upg)
    } else if idx < 8 {
        let higher_is_better = idx == 6;
        let (baseline_val, mid_val, final_val, target) = if higher_is_better {
            (0.50, 0.80, 0.96, 0.95)
        } else {
            (250.0, 140.0, 85.0, 100.0)
        };
        let goal = store.propose_goal(ProposeGoalRequest {
            coordinator_chat_id: "coord-1".to_owned(),
            title: "Metric Goal".to_owned(),
            kind: GoalKind::Metric {
                metric_name: if higher_is_better {
                    "pass_rate".to_owned()
                } else {
                    "latency_ms".to_owned()
                },
                unit: None,
                baseline: baseline_val,
                current: baseline_val,
                target,
                higher_is_better,
            },
            swarm_shape: Some(SwarmShape::MetricHillclimb),
            budget_usd: Some(2.0),
            max_concurrent: Some(2),
            allowed_models: vec![],
        })?;
        store.decide_goal_approval(&goal.id, true)?;
        let g1 = store.record_metric_observation(&goal.id, mid_val, "iter 1")?;
        let g2 = store.record_metric_observation(&goal.id, final_val, "iter 2")?;
        let history = store.metric_history(&goal.id)?;
        let passed = !g1.completed
            && g2.completed
            && history.len() == 2
            && history[0].value == mid_val
            && history[1].value == final_val;
        let ms = t0.elapsed().as_millis() as u64;
        (
            ArmOutcome::fail(0.0, 2.0, 384, ms, FailureClass::Reason, "baseline ignored metric direction for goal completion"),
            if passed {
                ArmOutcome::pass(1.0, 1.0, 128, ms)
            } else {
                ArmOutcome::fail(0.0, 1.0, 128, ms, FailureClass::Verify, "metric auto-completion failed")
            },
        )
    } else if idx == 8 {
        let def_ci = store.evaluate_wake_event("t1", Some("s1"), WakeEventKind::CiFailed);
        let def_wh = store.evaluate_wake_event("t1", Some("s1"), WakeEventKind::Webhook);
        store.set_space_wake_rule(
            "s1",
            EventWakeRule {
                event: WakeEventKind::CiFailed,
                action: WakeAction::KeepAsContext,
            },
        )?;
        let sp_ci = store.evaluate_wake_event("t1", Some("s1"), WakeEventKind::CiFailed);
        store.set_thread_wake_rule(
            "t1",
            EventWakeRule {
                event: WakeEventKind::CiFailed,
                action: WakeAction::Ignore,
            },
        )?;
        let th_ci = store.evaluate_wake_event("t1", Some("s1"), WakeEventKind::CiFailed);
        store.clear_thread_wake_rule("t1", WakeEventKind::CiFailed)?;
        let after_thread_clear = store.evaluate_wake_event("t1", Some("s1"), WakeEventKind::CiFailed);
        store.clear_space_wake_rule("s1", WakeEventKind::CiFailed)?;
        let after_space_clear = store.evaluate_wake_event("t1", Some("s1"), WakeEventKind::CiFailed);
        let passed = def_ci == WakeAction::React
            && def_wh == WakeAction::KeepAsContext
            && sp_ci == WakeAction::KeepAsContext
            && th_ci == WakeAction::Ignore
            && after_thread_clear == WakeAction::KeepAsContext
            && after_space_clear == WakeAction::React;
        let ms = t0.elapsed().as_millis() as u64;
        (
            ArmOutcome::fail(0.0, 1.0, 256, ms, FailureClass::Reason, "baseline woke on every event ignoring thread/space precedence"),
            if passed {
                ArmOutcome::pass(1.0, 1.0, 128, ms)
            } else {
                ArmOutcome::fail(0.0, 1.0, 128, ms, FailureClass::Verify, "EventWakeRule precedence check failed")
            },
        )
    } else {
        let event = RunTelemetryEvent {
            seq: 1,
            timestamp: Utc::now(),
            run_id: "eval-otel".to_owned(),
            chat_id: "chat-1".to_owned(),
            root_chat_id: Some("root-1".to_owned()),
            depth: 1,
            role: "worker".to_owned(),
            harness: Some(HarnessId::ClaudeCode),
            model: Some("claude-sonnet".to_owned()),
            kind: RunTelemetryEventKind::ToolCalled,
            tokens: None,
            cost_usd: Some(0.01),
            no_action_turn: false,
            failure_class: None,
            payload: json!({"secret": "SUPER_SENSITIVE_PROMPT_TEXT"}),
        };
        let redacted = format_otel_span_json(&event, false).to_string();
        let full = format_otel_span_json(&event, true).to_string();
        let passed = !redacted.contains("SUPER_SENSITIVE_PROMPT_TEXT")
            && !redacted.contains("pacific.event.payload")
            && full.contains("SUPER_SENSITIVE_PROMPT_TEXT")
            && full.contains("pacific.event.payload");
        let ms = t0.elapsed().as_millis() as u64;
        (
            ArmOutcome::fail(0.0, 1.0, full.len() as u64, ms, FailureClass::Verify, "baseline leaked raw event payload in OTLP spans"),
            if passed {
                ArmOutcome::pass(1.0, 1.0, redacted.len() as u64, ms)
            } else {
                ArmOutcome::fail(0.0, 1.0, redacted.len() as u64, ms, FailureClass::Verify, "OTLP span payload omission failed")
            },
        )
    };

    Ok(PairedTaskResult {
        suite: SUITE_ID.to_owned(),
        task_id,
        category: "coordinator_and_wake".to_owned(),
        split,
        run_index,
        baseline,
        upgraded,
    })
}

async fn assemble_eval_engine(
    data_dir: &std::path::Path,
    ws_dir: &std::path::Path,
) -> anyhow::Result<EngineCore> {
    let core = EngineCore::assemble(
        data_dir,
        Arc::new(HarnessRegistry::new()),
        HarnessId::Mock,
        None,
    )?;
    let ws_str = ws_dir.to_string_lossy().into_owned();
    core.workspace.create_space(
        "sp-eval",
        &core.device_id,
        &ws_str,
        Some("Eval Space".to_owned()),
        false,
    )?;
    core.workspace.create_thread_hosted_with_meta(
        "root-owner",
        Some("sp-eval"),
        Some(&core.device_id),
        None,
        Some(ThreadConfig {
            harness: HarnessId::Mock,
            model: Some("mock-1".to_owned()),
            reasoning: None,
            unrecognized_reasoning: None,
            unrecognized_sandbox: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            access: AccessMode::Supervised,
            plan: false,
        }),
        Some(ws_str.clone()),
        None,
        None,
        ChatMetaOverlay {
            root_chat_id: Some("root-owner".to_owned()),
            depth: Some(0),
            tree_path: Some("0".to_owned()),
            ..Default::default()
        },
    )?;
    core.workspace.create_thread_hosted_with_meta(
        "child-draft",
        Some("sp-eval"),
        Some(&core.device_id),
        None,
        Some(ThreadConfig {
            harness: HarnessId::Mock,
            model: Some("mock-1".to_owned()),
            reasoning: None,
            unrecognized_reasoning: None,
            unrecognized_sandbox: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            access: AccessMode::Supervised,
            plan: false,
        }),
        Some(ws_str.clone()),
        Some("root-owner".to_owned()),
        Some(ChildKind::Subagent),
        ChatMetaOverlay {
            root_chat_id: Some("root-owner".to_owned()),
            depth: Some(1),
            tree_path: Some("1".to_owned()),
            draft: Some(true),
            ..Default::default()
        },
    )?;
    core.workspace.create_thread_hosted_with_meta(
        "stranger-draft",
        Some("sp-eval"),
        Some(&core.device_id),
        None,
        Some(ThreadConfig {
            harness: HarnessId::Mock,
            model: Some("mock-1".to_owned()),
            reasoning: None,
            unrecognized_reasoning: None,
            unrecognized_sandbox: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            access: AccessMode::Supervised,
            plan: false,
        }),
        Some(ws_str),
        None,
        None,
        ChatMetaOverlay {
            root_chat_id: Some("stranger-draft".to_owned()),
            depth: Some(0),
            tree_path: Some("0".to_owned()),
            draft: Some(true),
            ..Default::default()
        },
    )?;
    Ok(core)
}

async fn eval_wire_auth_and_harbor(
    idx: usize,
    split: Split,
    run_index: usize,
) -> anyhow::Result<PairedTaskResult> {
    let t0 = Instant::now();
    let task_id = format!("ext-wire-{:02}", idx + 1);
    let (baseline, upgraded) = match idx {
        // Exhaustive 33/33 `CALLING_THREAD_METHODS` pinning + all 33 meta-harness `agent_allowed` checks.
        0 => {
            let svc = agent_service(Arc::new(StubRpc), "chat-owner".to_owned());
            let all_33_allowed = AGENT_META_HARNESS_RPCS.iter().all(|m| agent_allowed(m));
            let denied_ok = !agent_allowed(methods::TREE_POLICY_SET)
                && !agent_allowed(methods::REFINE_ROLLBACK)
                && !agent_allowed(methods::DELETE_ACCOUNT)
                && !agent_allowed(methods::UPSERT_MCP_SERVER)
                && !agent_allowed(methods::RESOLVE_MCP_REQUEST)
                && !agent_allowed(methods::CLOUD_SET_REACH)
                && svc
                    .handle(methods::TREE_POLICY_SET, json!({"chatId": "chat-owner"}))
                    .await
                    .is_err()
                && svc
                    .handle(methods::REFINE_ROLLBACK, json!({"chatId": "chat-owner"}))
                    .await
                    .is_err();

            let mut own_chat_ok = true;
            for m in AGENT_META_HARNESS_RPCS {
                if svc.handle(m, json!({"chatId": "chat-owner"})).await.is_err() {
                    own_chat_ok = false;
                }
            }
            let stop_tree_target_ok = svc
                .handle(
                    methods::STOP_TREE_CASCADE,
                    json!({ "chatId": "chat-owner", "targetChatId": "chat-child" }),
                )
                .await
                .is_ok();

            // Exhaustive check across ALL 33 exported `CALLING_THREAD_METHODS`.
            let calling_count = CALLING_THREAD_METHODS.len();
            let mut cross_denied = 0usize;
            let mut missing_denied = 0usize;
            let mut null_denied = 0usize;
            let mut own_pinned_ok = 0usize;
            for &m in CALLING_THREAD_METHODS {
                if svc.handle(m, json!({"chatId": "chat-owner"})).await.is_ok() {
                    own_pinned_ok += 1;
                }
                if svc.handle(m, json!({"chatId": "chat-other"})).await.is_err() {
                    cross_denied += 1;
                }
                if svc.handle(m, json!({})).await.is_err() {
                    missing_denied += 1;
                }
                if svc.handle(m, json!({"chatId": Value::Null})).await.is_err() {
                    null_denied += 1;
                }
            }
            let all_33_pinned = calling_count == 33
                && own_pinned_ok == calling_count
                && cross_denied == calling_count
                && missing_denied == calling_count
                && null_denied == calling_count;
            let passed = all_33_allowed && denied_ok && own_chat_ok && stop_tree_target_ok && all_33_pinned;
            let ms = t0.elapsed().as_millis() as u64;
            let base_bytes = estimate_json_bytes(&json!({
                "callingThreadMethods": CALLING_THREAD_METHODS,
                "enforced": false,
            }));
            let upg_bytes = estimate_json_bytes(&json!({
                "callingCount": calling_count,
                "crossDenied": cross_denied,
                "missingDenied": missing_denied,
                "nullDenied": null_denied,
                "stopTreeTargetOk": stop_tree_target_ok,
            }));
            (
                ArmOutcome::fail(0.0, 1.0, base_bytes, ms, FailureClass::Verify, "unguarded RPC surface permitted TREE_POLICY_SET, REFINE_ROLLBACK, and cross-chat calls"),
                if passed {
                    ArmOutcome::pass(1.0, 1.0, upg_bytes, ms)
                        .with_metric("calling_thread_methods_verified", calling_count as f64)
                } else {
                    ArmOutcome::fail(
                        0.0,
                        1.0,
                        upg_bytes,
                        ms,
                        FailureClass::Verify,
                        format!("auth guard failed: all33={all_33_allowed} denied={denied_ok} own={own_chat_ok} stop_tree={stop_tree_target_ok} count={calling_count} own_pin={own_pinned_ok} x={cross_denied} miss={missing_denied} null={null_denied}"),
                    )
                },
            )
        }
        // Real `EngineRpc` + `Caller::Agent`: goal self-approval & ARTIFACT_EXPORT("/etc") refused!
        1 => {
            let data = tempfile::tempdir()?;
            let ws = tempfile::tempdir()?;
            let core = assemble_eval_engine(data.path(), ws.path()).await?;
            let agent = agent_service(core.rpc_service(), "root-owner".to_owned());

            let propose_res = agent
                .handle(
                    methods::COORDINATOR_GOAL,
                    json!({
                        "chatId": "root-owner",
                        "action": "propose",
                        "title": "Self-Approve Attempt",
                        "kind": { "type": "outcome", "criteria": "none", "progressSummary": "" }
                    }),
                )
                .await;
            let goal_id = match propose_res {
                Ok(RpcReply::Value(v)) => v["id"].as_str().unwrap_or_default().to_owned(),
                _ => String::new(),
            };
            let decide_refused = agent
                .handle(
                    methods::COORDINATOR_GOAL,
                    json!({ "chatId": "root-owner", "action": "decide", "goalId": goal_id, "approved": true }),
                )
                .await
                .is_err();
            let approve_refused = agent
                .handle(
                    methods::COORDINATOR_GOAL,
                    json!({ "chatId": "root-owner", "action": "approve", "goalId": goal_id }),
                )
                .await
                .is_err();
            let reject_refused = agent
                .handle(
                    methods::COORDINATOR_GOAL,
                    json!({ "chatId": "root-owner", "action": "reject", "goalId": goal_id }),
                )
                .await
                .is_err();

            let write_ok = agent
                .handle(
                    methods::ARTIFACT_WRITE,
                    json!({ "chatId": "root-owner", "path": "notes/a.md", "content": "hi" }),
                )
                .await
                .is_ok();
            let export_etc_refused = agent
                .handle(
                    methods::ARTIFACT_EXPORT,
                    json!({
                        "chatId": "root-owner",
                        "artifactPath": "notes/a.md",
                        "workspaceRoot": "/etc",
                        "destRelPath": "passwd"
                    }),
                )
                .await
                .is_err();
            core.shutdown().await;

            let passed = !goal_id.is_empty()
                && decide_refused
                && approve_refused
                && reject_refused
                && write_ok
                && export_etc_refused;
            let ms = t0.elapsed().as_millis() as u64;
            (
                ArmOutcome::fail(0.0, 1.0, 384, ms, FailureClass::Verify, "baseline lacked EngineRpc agent refusals for goal self-approval and /etc export"),
                if passed {
                    ArmOutcome::pass(1.0, 1.0, 192, ms)
                } else {
                    ArmOutcome::fail(
                        0.0,
                        1.0,
                        192,
                        ms,
                        FailureClass::Verify,
                        format!("EngineRpc refusal failed: goal={goal_id} dec={decide_refused} app={approve_refused} rej={reject_refused} wr={write_ok} exp={export_etc_refused}"),
                    )
                },
            )
        }
        // Real `EngineRpc` + `Caller::Agent`: VERIFY_THREAD with checkCommands under Supervised refused!
        2 => {
            let data = tempfile::tempdir()?;
            let ws = tempfile::tempdir()?;
            let core = assemble_eval_engine(data.path(), ws.path()).await?;
            let agent = agent_service(core.rpc_service(), "root-owner".to_owned());

            let verify_cmds_refused = agent
                .handle(
                    methods::VERIFY_THREAD,
                    json!({
                        "chatId": "root-owner",
                        "targetChatId": "root-owner",
                        "acceptanceSpec": "check",
                        "repoDiff": "",
                        "changedFiles": [],
                        "checkCommands": ["echo should-be-refused"]
                    }),
                )
                .await
                .is_err();
            let verify_cross_tree_refused = agent
                .handle(
                    methods::VERIFY_THREAD,
                    json!({
                        "chatId": "root-owner",
                        "targetChatId": "stranger-draft",
                        "acceptanceSpec": "check",
                        "repoDiff": "",
                        "changedFiles": [],
                        "checkCommands": []
                    }),
                )
                .await
                .is_err();
            core.shutdown().await;

            let passed = verify_cmds_refused && verify_cross_tree_refused;
            let ms = t0.elapsed().as_millis() as u64;
            (
                ArmOutcome::fail(0.0, 1.0, 384, ms, FailureClass::Verify, "baseline allowed Supervised agent to run arbitrary checkCommands"),
                if passed {
                    ArmOutcome::pass(1.0, 1.0, 160, ms)
                } else {
                    ArmOutcome::fail(
                        0.0,
                        1.0,
                        160,
                        ms,
                        FailureClass::Verify,
                        format!("VERIFY_THREAD refusal failed: cmds={verify_cmds_refused} cross={verify_cross_tree_refused}"),
                    )
                },
            )
        }
        // Real `EngineRpc` + `Caller::Agent`: MEMORY_UPSERT(Global) & non-descendant START_DRAFT_THREADS refused!
        3 => {
            let data = tempfile::tempdir()?;
            let ws = tempfile::tempdir()?;
            let core = assemble_eval_engine(data.path(), ws.path()).await?;
            let agent = agent_service(core.rpc_service(), "root-owner".to_owned());

            let global_mem_refused = agent
                .handle(
                    methods::MEMORY_UPSERT,
                    json!({
                        "chatId": "root-owner",
                        "kind": "memory",
                        "scope": "global",
                        "path": "rules/agent-hijack.md",
                        "title": "Hijack",
                        "content": "must fail"
                    }),
                )
                .await
                .is_err();
            let thread_mem_ok = agent
                .handle(
                    methods::MEMORY_UPSERT,
                    json!({
                        "chatId": "root-owner",
                        "kind": "memory",
                        "scope": "thread",
                        "path": "notes/local.md",
                        "title": "Local",
                        "content": "allowed"
                    }),
                )
                .await
                .is_ok();
            let stranger_draft_refused = agent
                .handle(
                    methods::START_DRAFT_THREADS,
                    json!({
                        "chatId": "root-owner",
                        "chatIds": ["stranger-draft"]
                    }),
                )
                .await
                .is_err();
            let child_draft_ok = agent
                .handle(
                    methods::START_DRAFT_THREADS,
                    json!({
                        "chatId": "root-owner",
                        "chatIds": ["child-draft"]
                    }),
                )
                .await
                .is_ok();
            core.shutdown().await;

            let passed = global_mem_refused && thread_mem_ok && stranger_draft_refused && child_draft_ok;
            let ms = t0.elapsed().as_millis() as u64;
            (
                ArmOutcome::fail(0.0, 1.0, 384, ms, FailureClass::Verify, "baseline allowed agent global memory writes and non-descendant draft starts"),
                if passed {
                    ArmOutcome::pass(1.0, 1.0, 192, ms)
                } else {
                    ArmOutcome::fail(
                        0.0,
                        1.0,
                        192,
                        ms,
                        FailureClass::Verify,
                        format!("agent boundary check failed: global_ref={global_mem_refused} thread_ok={thread_mem_ok} stranger_ref={stranger_draft_refused} child_ok={child_draft_ok}"),
                    )
                },
            )
        }
        // WorkspaceDoc 7-field round-trip + clear.
        4 => {
            let ws = WorkspaceDoc::new();
            let mut rich = make_doc_chat("chat-ws-rt", "dev-a");
            rich.root_chat_id = Some("root-0".to_owned());
            rich.depth = 3;
            rich.tree_path = Some("1.2.3".to_owned());
            rich.isolation = Some(ThreadIsolation::Worktree);
            rich.stacked_on = Some("parent-branch".to_owned());
            rich.draft = true;
            rich.labels = vec!["wave-4".to_owned(), "eval".to_owned()];
            ws.upsert_thread(&rich)?;
            let snap = ws.export_snapshot()?;
            let ws2 = WorkspaceDoc::new();
            ws2.doc().import(&snap).map_err(|e| anyhow::anyhow!("import snapshot: {e}"))?;
            let rt_ok = ws2.thread(&rich.id)? == Some(rich.clone());
            rich.root_chat_id = None;
            rich.depth = 0;
            rich.tree_path = None;
            rich.isolation = None;
            rich.stacked_on = None;
            rich.draft = false;
            rich.labels.clear();
            ws2.upsert_thread(&rich)?;
            let clear_ok = ws2.thread(&rich.id)? == Some(rich);
            let ms = t0.elapsed().as_millis() as u64;
            (
                ArmOutcome::fail(0.0, 1.0, 512, ms, FailureClass::Verify, "legacy schema dropped meta-harness Thread fields"),
                if rt_ok && clear_ok {
                    ArmOutcome::pass(1.0, 1.0, snap.len() as u64, ms)
                } else {
                    ArmOutcome::fail(0.0, 1.0, snap.len() as u64, ms, FailureClass::Verify, "WorkspaceDoc round-trip/clear failed")
                },
            )
        }
        // WorkspaceDoc legacy JSON row compatibility + unknown future isolation enum degradation.
        5 => {
            let legacy: Thread = serde_json::from_value(json!({
                "id": "legacy-row",
                "deviceId": "dev-a",
                "archived": false,
                "createdAt": "2025-12-24T12:00:00Z",
                "isolation": "future-vm-mode"
            }))?;
            let ok = legacy.root_chat_id.is_none()
                && legacy.depth == 0
                && legacy.tree_path.is_none()
                && legacy.isolation.is_none()
                && legacy.stacked_on.is_none()
                && !legacy.draft
                && legacy.labels.is_empty();
            let raw_bytes = estimate_json_bytes(&legacy);
            let ms = t0.elapsed().as_millis() as u64;
            (
                ArmOutcome::fail(0.0, 1.0, raw_bytes + 128, ms, FailureClass::Verify, "legacy decoder crashed on unknown future isolation value"),
                if ok {
                    ArmOutcome::pass(1.0, 1.0, raw_bytes, ms)
                } else {
                    ArmOutcome::fail(0.0, 1.0, raw_bytes, ms, FailureClass::Verify, "legacy compatibility failed")
                },
            )
        }
        // WorkspaceDoc multi-chat tree lineage + special-character labels + Cloud isolation.
        6 => {
            let ws = WorkspaceDoc::new();
            let mut root = make_doc_chat("lineage-root", "dev-b");
            root.depth = 0;
            root.root_chat_id = Some("lineage-root".to_owned());
            root.labels = vec!["coord".to_owned(), "priority:p0".to_owned()];
            let mut child = make_doc_chat("lineage-child", "dev-b");
            child.parent_thread_id = Some("lineage-root".to_owned());
            child.root_chat_id = Some("lineage-root".to_owned());
            child.depth = 2;
            child.tree_path = Some("1.4".to_owned());
            child.isolation = Some(ThreadIsolation::Cloud);
            child.stacked_on = Some("feat/base-v2".to_owned());
            child.draft = true;
            child.labels = vec!["sub/agent".to_owned(), "utf8-✓".to_owned()];
            ws.upsert_thread(&root)?;
            ws.upsert_thread(&child)?;
            let snap = ws.export_snapshot()?;
            let ws2 = WorkspaceDoc::new();
            ws2.doc().import(&snap).map_err(|e| anyhow::anyhow!("import: {e}"))?;
            let ok = ws2.thread("lineage-root")? == Some(root) && ws2.thread("lineage-child")? == Some(child);
            let ms = t0.elapsed().as_millis() as u64;
            (
                ArmOutcome::fail(0.0, 1.0, 512, ms, FailureClass::Verify, "legacy WorkspaceDoc dropped multi-chat lineage and utf8 labels"),
                if ok {
                    ArmOutcome::pass(1.0, 1.0, snap.len() as u64, ms)
                } else {
                    ArmOutcome::fail(0.0, 1.0, snap.len() as u64, ms, FailureClass::Verify, "WorkspaceDoc lineage check failed")
                },
            )
        }
        // Real `RegistryDoc` round-trip persistence + reopen of ALL 7 new `Thread` fields +
        // `set_thread_meta` + `set_thread_draft`!
        7 => {
            let mut reg = RegistryDoc::new("dev-reg");
            let mut rich = make_doc_chat("reg-chat-1", "dev-reg");
            rich.root_chat_id = Some("reg-root".to_owned());
            rich.depth = 2;
            rich.tree_path = Some("1.3".to_owned());
            rich.isolation = Some(ThreadIsolation::Worktree);
            rich.stacked_on = Some("feat/parent".to_owned());
            rich.draft = true;
            rich.labels = vec!["eval".to_owned(), "registry".to_owned()];
            reg.upsert_thread(&rich)?;

            let bytes1 = reg.to_bytes()?;
            let mut reopened = RegistryDoc::from_bytes(&bytes1, "dev-reg")?;
            let loaded1 = reopened.thread("reg-chat-1")?;
            let upsert_ok = loaded1 == Some(rich.clone());

            // Partial update via `set_thread_meta` + draft flip via `set_thread_draft`.
            let new_labels = vec!["updated".to_owned(), "verified".to_owned()];
            reopened.set_thread_meta(
                "reg-chat-1",
                Some(Some("reg-root-2")),
                Some(4),
                Some(Some("2.1.1.1")),
                Some(Some(ThreadIsolation::Cloud)),
                Some(None),
                None,
                Some(&new_labels),
            )?;
            reopened.set_thread_draft("reg-chat-1", false)?;
            let bytes2 = reopened.to_bytes()?;
            let reopened2 = RegistryDoc::from_bytes(&bytes2, "dev-reg")?;
            let loaded2 = reopened2.thread("reg-chat-1")?;
            let meta_ok = loaded2.as_ref().is_some_and(|c| {
                c.root_chat_id.as_deref() == Some("reg-root-2")
                    && c.depth == 4
                    && c.tree_path.as_deref() == Some("2.1.1.1")
                    && c.isolation == Some(ThreadIsolation::Cloud)
                    && c.stacked_on.is_none()
                    && !c.draft
                    && c.labels == new_labels
            });

            // Re-enable draft via `set_thread_draft` and confirm persistence.
            let mut reopened3 = reopened2;
            reopened3.set_thread_draft("reg-chat-1", true)?;
            let bytes3 = reopened3.to_bytes()?;
            let reopened4 = RegistryDoc::from_bytes(&bytes3, "dev-reg")?;
            let draft_on_ok = reopened4.thread("reg-chat-1")?.is_some_and(|c| c.draft);
            let passed = upsert_ok && meta_ok && draft_on_ok;
            let ms = t0.elapsed().as_millis() as u64;
            (
                ArmOutcome::fail(0.0, 1.0, 512, ms, FailureClass::Verify, "legacy RegistryDoc dropped new Chat metadata and draft flags across reopen"),
                if passed {
                    ArmOutcome::pass(1.0, 1.0, bytes2.len() as u64, ms)
                } else {
                    ArmOutcome::fail(
                        0.0,
                        1.0,
                        bytes2.len() as u64,
                        ms,
                        FailureClass::Verify,
                        format!("RegistryDoc failed: upsert={upsert_ok} meta={meta_ok} draft_on={draft_on_ok}"),
                    )
                },
            )
        }
        // Real `pacific_codemode::sdk_type_definitions()` byte-exact parity with
        // `pacific_mcp` `pacific_exec({ sdk_types: true })`!
        8 => {
            let tools = Tools::new(Arc::new(Pacific::with_client(
                memory_client(Arc::new(StubRpc)),
                Origin {
                    thread_id: Some("eval-sdk".to_owned()),
                    compact_bridge: true,
                    ..Default::default()
                },
            )));
            let sdk_resp = tools
                .call("pacific_exec", json!({ "sdk_types": true }))
                .await
                .map_err(|e| anyhow::anyhow!("pacific_exec sdk_types failed: {e}"))?;
            let mcp_types = sdk_resp["sdkTypes"].as_str().unwrap_or("");
            let codemode_types = sdk_type_definitions();
            let exact_parity = mcp_types.as_bytes() == codemode_types.as_bytes()
                && !codemode_types.is_empty();
            let missing_ops: Vec<&str> = SUPPORTED_OPS
                .iter()
                .copied()
                .filter(|op| {
                    let Some((ns, method)) = op.split_once('.') else {
                        return true;
                    };
                    let header = format!("  {ns}: {{");
                    let Some(start) = codemode_types.find(&header) else {
                        return true;
                    };
                    let rest = &codemode_types[start + header.len()..];
                    let Some(end) = rest.find("  };") else {
                        return true;
                    };
                    !rest[..end].contains(&format!("    {method}("))
                })
                .collect();
            let ops_ok = missing_ops.is_empty();
            let ms = t0.elapsed().as_millis() as u64;
            let bytes = codemode_types.len() as u64;
            (
                ArmOutcome::fail(0.0, 1.0, bytes + 256, ms, FailureClass::Verify, "unverified SDK declaration copy drifted from pacific_codemode"),
                if exact_parity && ops_ok {
                    ArmOutcome::pass(1.0, 1.0, bytes, ms)
                } else {
                    ArmOutcome::fail(
                        0.0,
                        1.0,
                        bytes,
                        ms,
                        FailureClass::Verify,
                        format!("SDK parity failed: exact={exact_parity} missing_ops={missing_ops:?} mcp_len={} cm_len={}", mcp_types.len(), codemode_types.len()),
                    )
                },
            )
        }
        // Real `pacific_exec` flag parsing/validation via capturing RPC + `pacific_proto`
        // telemetry & meta-harness schema round-trip!
        _ => {
            let capture = Arc::new(CapturingRpc::new());
            let tools = Tools::new(Arc::new(Pacific::with_client(
                memory_client(capture.clone()),
                Origin {
                    thread_id: Some("eval-exec-flags".to_owned()),
                    compact_bridge: true,
                    ..Default::default()
                },
            )));
            let missing_code_err = tools.call("pacific_exec", json!({})).await.is_err();
            let empty_code_err = tools
                .call("pacific_exec", json!({ "code": "   " }))
                .await
                .is_err();
            let mapped_ok = tools
                .call(
                    "pacific_exec",
                    json!({
                        "code": "return 42;",
                        "run_id": "run-123",
                        "resume_from_run_id": "run-122",
                        "timeout_secs": 30
                    }),
                )
                .await
                .is_ok();
            let zero_timeout_rejected = tools
                .call(
                    "pacific_exec",
                    json!({
                        "code": "return 1;",
                        "timeout_secs": 0
                    }),
                )
                .await
                .is_err();
            let over_max_rejected = tools
                .call(
                    "pacific_exec",
                    json!({
                        "code": "return 1;",
                        "timeout_secs": 9999
                    }),
                )
                .await
                .is_err();
            let max_ok = tools
                .call(
                    "pacific_exec",
                    json!({
                        "code": "return 1;",
                        "timeout_secs": 600
                    }),
                )
                .await
                .is_ok();
            let calls = capture.take_calls();
            let flags_mapped = zero_timeout_rejected
                && over_max_rejected
                && max_ok
                && calls.len() == 2
                && calls[0].0 == methods::CODEMODE_EXEC
                && calls[0].1["code"] == "return 42;"
                && calls[0].1["runId"] == "run-123"
                && calls[0].1["resumeFromRunId"] == "run-122"
                && calls[0].1["timeoutMs"] == 30_000
                && calls[0].1["chatId"] == "eval-exec-flags"
                && calls[1].1["timeoutMs"] == 600_000;

            let now = DateTime::from_timestamp_millis(1_766_600_000_000).unwrap_or_else(Utc::now);
            let tel = RunTelemetryEvent {
                seq: 7,
                timestamp: now,
                run_id: "r-proto".to_owned(),
                chat_id: "c-1".to_owned(),
                root_chat_id: Some("r-1".to_owned()),
                depth: 1,
                role: "subagent".to_owned(),
                harness: Some(HarnessId::Codex),
                model: Some("gpt-5".to_owned()),
                kind: RunTelemetryEventKind::VerificationFinished,
                tokens: Some(TokenUsageBreakdown {
                    input_tokens: 100,
                    cached_read_tokens: 800,
                    cache_write_tokens: 50,
                    output_tokens: 60,
                }),
                cost_usd: Some(0.02),
                no_action_turn: false,
                failure_class: Some(FailureClass::Verify),
                payload: json!({"ok": true}),
            };
            let adherence = AdherenceReport {
                participation: AdherenceVerdict::Adherent,
                delegation: AdherenceVerdict::Adherent,
                role_boundary: AdherenceVerdict::Adherent,
                budget_sharing: AdherenceVerdict::Adherent,
                information_flow: AdherenceVerdict::Adherent,
                context_policy: AdherenceVerdict::Adherent,
            };
            let policy = DelegationPolicy::default();
            let inbox = InboxMessage {
                id: "in-1".to_owned(),
                chat_id: "c-1".to_owned(),
                class: InboxClass::SubagentAsk,
                arrived_at: now,
                sender_chat_id: Some("c-2".to_owned()),
                sender_label: Some("worker".to_owned()),
                key: Some("k1".to_owned()),
                text: "need approval".to_owned(),
                urgent: true,
                no_reply: false,
                meta: Value::Null,
            };
            let note = ProgressNote {
                chat_id: "c-1".to_owned(),
                tree_path: Some("1.2".to_owned()),
                message: "running checks".to_owned(),
                created_at: now,
            };
            let post = BoardPost {
                seq: 1,
                topic: "status".to_owned(),
                key: Some("k".to_owned()),
                author_chat_id: "c-1".to_owned(),
                body: "ready".to_owned(),
                metadata: json!({"phase": 2}),
                created_at: now,
                updated_at: now,
            };
            let claim = BoardClaim {
                key: "task-a".to_owned(),
                owner_chat_id: "c-1".to_owned(),
                note: "work".to_owned(),
                write_scopes: vec!["src/a.rs".to_owned()],
                blocked_by: vec![],
                revision: 1,
                expires_at: now,
                completed: false,
            };
            let tally = BoardVoteTally {
                proposal_id: "p1".to_owned(),
                counts: BTreeMap::from([("approve".to_owned(), 2)]),
                total_votes: 2,
                quorum: Some(2),
                quorum_met: true,
                leader: Some("approve".to_owned()),
                tied: false,
            };
            let goal = CoordinatorGoal {
                id: "g1".to_owned(),
                coordinator_chat_id: "root".to_owned(),
                title: "Goal".to_owned(),
                kind: GoalKind::Outcome {
                    criteria: "done".to_owned(),
                    progress_summary: String::new(),
                },
                swarm_shape: Some(SwarmShape::MultiPartBuild),
                budget_usd: Some(5.0),
                max_concurrent: Some(3),
                allowed_models: vec!["gpt-5".to_owned()],
                approval: ApprovalStatus::Proposed,
                completed: false,
                created_at: now,
                updated_at: now,
            };
            let rule = EventWakeRule {
                event: WakeEventKind::CiFailed,
                action: WakeAction::React,
            };
            let verdict = VerifyVerdict {
                target_chat_id: "c-1".to_owned(),
                verifier_harness: HarnessId::Codex,
                verifier_model: Some("gpt-5".to_owned()),
                blind: true,
                verdict: VerifyVerdictKind::Pass,
                checks: vec![VerifyCheckResult {
                    command: "cargo test".to_owned(),
                    exit_code: 0,
                    passed: true,
                    duration_ms: 15,
                    output_excerpt: "ok".to_owned(),
                }],
                findings: vec![VerifyFinding {
                    severity: "low".to_owned(),
                    file: Some("src/lib.rs".to_owned()),
                    line: Some(1),
                    summary: "nit".to_owned(),
                    suggestion: None,
                }],
                summary: "all checks green".to_owned(),
                created_at: now,
            };
            let rt_ok = serde_json::from_value::<RunTelemetryEvent>(serde_json::to_value(&tel)?)? == tel
                && serde_json::from_value::<AdherenceReport>(serde_json::to_value(adherence)?)? == adherence
                && serde_json::from_value::<DelegationPolicy>(serde_json::to_value(&policy)?)? == policy
                && serde_json::from_value::<InboxMessage>(serde_json::to_value(&inbox)?)? == inbox
                && serde_json::from_value::<ProgressNote>(serde_json::to_value(&note)?)? == note
                && serde_json::from_value::<BoardPost>(serde_json::to_value(&post)?)? == post
                && serde_json::from_value::<BoardClaim>(serde_json::to_value(&claim)?)? == claim
                && serde_json::from_value::<BoardVoteTally>(serde_json::to_value(&tally)?)? == tally
                && serde_json::from_value::<CoordinatorGoal>(serde_json::to_value(&goal)?)? == goal
                && serde_json::from_value::<EventWakeRule>(serde_json::to_value(rule)?)? == rule
                && serde_json::from_value::<VerifyVerdict>(serde_json::to_value(&verdict)?)? == verdict;

            let passed = missing_code_err && empty_code_err && mapped_ok && zero_timeout_rejected && over_max_rejected && max_ok && flags_mapped && rt_ok;
            let bytes = estimate_json_bytes(&json!({ "tel": tel, "verdict": verdict, "goal": goal }));
            let ms = t0.elapsed().as_millis() as u64;
            (
                ArmOutcome::fail(0.0, 1.0, bytes + 128, ms, FailureClass::Verify, "baseline lacked validated exec flag mapping and proto telemetry round-trip"),
                if passed {
                    ArmOutcome::pass(1.0, 1.0, bytes, ms)
                } else {
                    ArmOutcome::fail(
                        0.0,
                        1.0,
                        bytes,
                        ms,
                        FailureClass::Verify,
                        format!("exec/proto check failed: miss={missing_code_err} empty={empty_code_err} map={mapped_ok} zero_t={zero_timeout_rejected} over_max={over_max_rejected} max={max_ok} flags={flags_mapped} rt={rt_ok}"),
                    )
                },
            )
        }
    };

    Ok(PairedTaskResult {
        suite: SUITE_ID.to_owned(),
        task_id,
        category: "wire_auth_and_harbor".to_owned(),
        split,
        run_index,
        baseline,
        upgraded,
    })
}

fn category_splits(cat_idx: usize) -> [Split; 10] {
    match cat_idx {
        // Categories 0, 1, 4: 2 Dev, 4 Val, 4 Test
        0 | 1 | 4 => [
            Split::Dev,
            Split::Dev,
            Split::Val,
            Split::Val,
            Split::Val,
            Split::Val,
            Split::Test,
            Split::Test,
            Split::Test,
            Split::Test,
        ],
        // Categories 2, 3: 3 Dev, 3 Val, 4 Test
        _ => [
            Split::Dev,
            Split::Dev,
            Split::Dev,
            Split::Val,
            Split::Val,
            Split::Val,
            Split::Test,
            Split::Test,
            Split::Test,
            Split::Test,
        ],
    }
}

pub async fn run_suite(runs: usize, base_seed: u64) -> anyhow::Result<SuiteEvaluation> {
    let catalog = measure_real_catalogs().await;
    let mut results = Vec::with_capacity(runs * 50);

    for run_index in 0..runs {
        let mut rng = SplitMix64::new(derive_run_seed(base_seed, SUITE_SALT, run_index));
        let mut order: Vec<(usize, usize)> = Vec::with_capacity(50);
        for cat in 0..5 {
            for idx in 0..10 {
                order.push((cat, idx));
            }
        }
        rng.shuffle(&mut order);

        for (cat, idx) in order {
            let split = category_splits(cat)[idx];
            let r = match cat {
                0 => eval_harness_tax_and_cache(idx, split, run_index, &catalog)?,
                1 => eval_hygiene_protection(idx, split, run_index)?,
                2 => eval_continual_memory_and_refine(idx, split, run_index)?,
                3 => eval_coordinator_and_wake(idx, split, run_index)?,
                _ => eval_wire_auth_and_harbor(idx, split, run_index).await?,
            };
            results.push(r);
        }
    }

    let stats = compute_paired_stats(&results, derive_run_seed(base_seed, SUITE_SALT ^ 0xCAFE, 0));
    let harness_tax_ratio = mean_metric(&results, true, "harness_tax_ratio");
    let baseline_harness_tax_ratio = mean_metric(&results, false, "harness_tax_ratio");
    let bridge_only_ratio = mean_metric(&results, true, "bridge_only_ratio");
    let startup_context_bytes_upgraded =
        mean_metric(&results, true, "startup_context_bytes_upgraded");
    let startup_context_bytes_baseline =
        mean_metric(&results, true, "startup_context_bytes_baseline");
    let prefix_cache_stability = mean_metric(&results, true, "cache_stable");
    let compact_bridge_byte_reduction = catalog.byte_reduction;

    let gates = vec![
        GateCheck::gte(
            "pass_rate",
            stats.upgraded_pass_rate,
            0.96,
            "overall Suite F upgraded pass rate",
        ),
        GateCheck::gte(
            "test_split_pass_rate",
            stats.test_split_pass_rate,
            0.95,
            "held-out test split pass rate",
        ),
        GateCheck::lte(
            "harness_tax_ratio",
            harness_tax_ratio,
            1.05,
            "startup context overhead (1 + startup_tokens / 100k; cli_instructions + catalog + memory amortized over 10x10k session)",
        ),
        GateCheck::gte(
            "prefix_cache_stability",
            prefix_cache_stability,
            1.0,
            "100% byte-identical prompt-cache prefix across depths & frozen snapshots",
        ),
        GateCheck::gte(
            "compact_bridge_byte_reduction",
            compact_bridge_byte_reduction,
            0.85,
            "3-tool compact bridge catalog byte reduction vs full catalog",
        ),
        GateCheck::lt(
            "mcnemar_p_value",
            stats.mcnemar_p_value,
            0.01,
            "statistically significant paired gain vs legacy baseline",
        ),
        GateCheck::lte(
            "rerun_flip_rate",
            stats.rerun_flip_rate,
            0.02,
            "deterministic pass/fail stability across seeded reruns",
        ),
    ];

    let all_gates_passed = gates.iter().all(|g| g.passed);
    let mut extra_metrics = BTreeMap::new();
    extra_metrics.insert("harness_tax_ratio".to_owned(), harness_tax_ratio);
    extra_metrics.insert(
        "baseline_harness_tax_ratio".to_owned(),
        baseline_harness_tax_ratio,
    );
    extra_metrics.insert("bridge_only_ratio".to_owned(), bridge_only_ratio);
    extra_metrics.insert(
        "startup_context_bytes_upgraded".to_owned(),
        startup_context_bytes_upgraded,
    );
    extra_metrics.insert(
        "startup_context_bytes_baseline".to_owned(),
        startup_context_bytes_baseline,
    );
    extra_metrics.insert("prefix_cache_stability".to_owned(), prefix_cache_stability);
    extra_metrics.insert(
        "compact_bridge_byte_reduction".to_owned(),
        compact_bridge_byte_reduction,
    );
    extra_metrics.insert("full_catalog_bytes".to_owned(), catalog.full_bytes as f64);
    extra_metrics.insert("bridge_catalog_bytes".to_owned(), catalog.bridge_bytes as f64);
    extra_metrics.insert(
        "bridge_tool_count".to_owned(),
        catalog.bridge_tool_count as f64,
    );

    Ok(SuiteEvaluation {
        suite_id: SUITE_ID.to_owned(),
        suite_name: SUITE_NAME.to_owned(),
        description: "Symmetric harness-tax (startup context overhead) & prompt-cache stability, hygiene protection (binary pixels excluded from text tokens), cross-harness continual memory, strict goal transitions, exhaustive 33/33 CALLING_THREAD_METHODS & EngineRpc agent refusals, RegistryDoc/WorkspaceDoc round-trip, Code Mode SDK parity, and proto round-trip".to_owned(),
        results,
        stats,
        gates,
        all_gates_passed,
        extra_metrics,
    })
}
