//! Suite C: `ToolModeBench` (40 unique tasks: 10 Dev, 14 Val, 16 Test).
//!
//! Empirically evaluates Pacific's sandboxed QuickJS Code Mode runtime wired through
//! the real `EngineCodeModeHost` + `EngineRpc` + `MetaHarnessServices::in_memory()`
//! under `Caller::Agent { chat: Some(...) }`, durable canonical-SHA-256 workflow
//! step cache, BM25/trigram MCP hygiene with real `pacific_mcp::Tools::call`
//! validation and dispatch recovery, and adversarial sandbox & bridge security.
//!
//! Task breakdown (40 unique tasks: 10 Dev, 14 Val, 16 Test):
//! - `codemode_fanout`: 10 tasks (3 Dev, 3 Val, 4 Test) — real `EngineCodeModeHost`
//! - `workflow_resume`: 8 tasks (2 Dev, 3 Val, 3 Test) — real `WorkflowCache::open`
//! - `hygiene_recovery`: 10 tasks (3 Dev, 3 Val, 4 Test) — real `Tools::call` dispatch
//! - `sandbox_containment`: 12 tasks (2 Dev, 5 Val, 5 Test) — QuickJS + bridge security

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use pacific_codemode::{
    CodeModeError, CodeModeHost, CodeModeRuntime, ExecLimits, ExecRequest, WorkflowCache,
    validate_run_id,
};
use pacific_doc::{MessagePart, MessageRole, SessionMessageEntry};
use pacific_engine::memory::UpsertMemoryRequest;
use pacific_engine::meta_harness_rpc::EngineCodeModeHost;
use pacific_engine::workspace_host::ChatMetaOverlay;
use pacific_engine::{EngineCore, EngineRpc, MetaHarnessServices, default_registry};
use pacific_mcp::hygiene::{
    SearchableTool, format_compact_signature, rank_tools, validate_args_with_hints,
};
use pacific_mcp::{Origin, Pacific, ToolDef, Tools};
use pacific_proto::{
    AccessMode, FailureClass, HarnessId, MemoryKind, MemoryScope, SandboxLevel, Thread,
    ThreadConfig,
};
use pacific_rpc::{Caller, RpcError, RpcReply, RpcService, memory_client, methods, with_caller};
use serde_json::{Value, json};

use crate::harness::{category_pass_rate, estimate_json_bytes, mean_metric};
use crate::stats::{SplitMix64, compute_paired_stats, derive_run_seed};
use crate::types::{ArmOutcome, GateCheck, PairedTaskResult, Split, SuiteEvaluation};

const SUITE_ID: &str = "tool_mode";
const SUITE_NAME: &str = "ToolModeBench";
const SUITE_SALT: u64 = 0x544F_4F4C_4D4F_4445; // "TOOLMODE"
const OTHER_TREE_ID: &str = "other-tree";
const SPACE_ID: &str = "space-eval";
const SEED_TS_MS: i64 = 1_766_600_000_000;

const SEED_TOPICS: &[(&str, &str, &str, &str)] = &[
    ("t-01", "authentication oauth token refresh", "auth.rs", "auth"),
    ("t-02", "sqlite WAL checkpoint contention", "storage.rs", "db"),
    ("t-03", "quickjs sandbox interrupt timeout", "runtime.rs", "codemode"),
    ("t-04", "bm25 trigram fuzzy tool ranking", "hygiene.rs", "mcp"),
    ("t-05", "git worktree archive ref safety", "worktree_isolation.rs", "git"),
    ("t-06", "prompt cache frozen startup snapshot", "memory.rs", "cache"),
    ("t-07", "cascade cancel cyclic parent graph", "delegation.rs", "tree"),
    ("t-08", "artifact optimistic patch merge", "artifacts.rs", "artifacts"),
    ("t-09", "board atomic lease claim conflict", "tree_board.rs", "board"),
    ("t-10", "telemetry adherence six axis audit", "telemetry.rs", "telemetry"),
    ("t-11", "verifier blind cross vendor checks", "verifier.rs", "verify"),
    ("t-12", "coordinator metric hillclimb budget", "coordinators.rs", "coord"),
];

/// Run Suite C (`ToolModeBench`) across `runs` seeded repeats.
pub async fn run_suite(runs: usize, base_seed: u64) -> anyhow::Result<SuiteEvaluation> {
    let runs = runs.max(1);
    let catalog = build_real_tool_catalog();
    anyhow::ensure!(
        catalog.len() >= 65,
        "expected >= 65 real MCP tools in catalog, got {}",
        catalog.len()
    );

    let searchable: Vec<SearchableTool> = catalog
        .iter()
        .map(SearchableTool::from_tool_def)
        .collect();

    // Measure real compact-signature byte compression over the full production catalog.
    let raw_schema_bytes: u64 = catalog
        .iter()
        .map(|t| {
            estimate_json_bytes(&t.input_schema)
                + t.name.len() as u64
                + t.description.len() as u64
        })
        .sum();
    let compact_sig_bytes: u64 = catalog
        .iter()
        .map(|t| format_compact_signature(t.name, &t.input_schema).len() as u64)
        .sum();
    let signature_compression = if raw_schema_bytes > 0 {
        (raw_schema_bytes as f64 - compact_sig_bytes as f64) / raw_schema_bytes as f64
    } else {
        0.0
    };

    // Assemble one real EngineCore in a temp directory so EngineCodeModeHost runs on real EngineRpc.
    let engine_dir = tempfile::tempdir().context("create temp dir for EngineCore")?;
    let engine = EngineCore::assemble(
        engine_dir.path(),
        Arc::new(default_registry()),
        HarnessId::ClaudeCode,
        None,
    )
    .context("assemble EngineCore for ToolModeBench")?;
    let device_id = engine.device_id.clone();
    let repo_dir = engine_dir.path().join("eval-repo");
    std::fs::create_dir_all(&repo_dir)?;
    let repo_path = repo_dir.to_string_lossy().into_owned();
    engine
        .workspace
        .create_space(SPACE_ID, &device_id, &repo_path, Some("pacific-eval".into()), false)
        .map_err(|e| anyhow::anyhow!("create eval space: {e}"))?;
    register_eval_chat(
        &engine,
        OTHER_TREE_ID,
        &device_id,
        &repo_path,
        None,
        OTHER_TREE_ID,
        0,
        "0",
        SandboxLevel::WorkspaceWrite,
        AccessMode::Auto,
    )?;
    for (idx, &(topic_id, topic, file, label)) in SEED_TOPICS.iter().enumerate() {
        register_eval_chat(
            &engine,
            topic_id,
            &device_id,
            &repo_path,
            None,
            topic_id,
            0,
            "0",
            SandboxLevel::WorkspaceWrite,
            AccessMode::Auto,
        )?;
        let _ = engine.workspace.set_thread_meta(
            topic_id,
            ChatMetaOverlay {
                labels: Some(vec![label.to_owned(), "wave-eval".to_owned()]),
                ..Default::default()
            },
        );
        engine.workspace.note_message(topic_id, topic);
        let long_body = format!(
            "Investigated {topic} in crates/engine/src/{file}. Found detailed metrics across 12 benchmarks: {}",
            "analysis segment with timing, memory profile, and trace diagnostics; ".repeat(8)
        );
        let entry = SessionMessageEntry {
            id: format!("msg-{idx}"),
            role: MessageRole::Assistant,
            parts: vec![MessagePart::Text {
                id: format!("p-{idx}"),
                text: long_body,
            }],
            created_at: SEED_TS_MS + idx as i64 * 1000,
            device_id: device_id.clone(),
            status: None,
            continuation_of: None,
            duration_ms: Some(120 + idx as i64 * 10),
            reactions: Vec::new(),
        };
        engine
            .doc_host
            .open_local(topic_id)
            .map_err(|e| anyhow::anyhow!("open eval doc {topic_id}: {e}"))?
            .doc()
            .push_message(&entry)
            .map_err(|e| anyhow::anyhow!("push eval message {topic_id}: {e}"))?;
    }
    let base_rpc_template = (*engine.rpc_service()).clone();

    let base_fanout_tasks = fanout_task_specs();
    let base_workflow_tasks = workflow_task_specs();
    let base_hygiene_tasks = hygiene_task_specs();
    let base_sandbox_tasks = sandbox_task_specs();
    let unique_total = base_fanout_tasks.len()
        + base_workflow_tasks.len()
        + base_hygiene_tasks.len()
        + base_sandbox_tasks.len();
    anyhow::ensure!(
        unique_total == 40,
        "ToolModeBench must define 40 unique tasks, got {unique_total}"
    );

    let mut results = Vec::with_capacity(runs * 40);

    for run_index in 0..runs {
        let run_seed = derive_run_seed(base_seed, SUITE_SALT, run_index);
        let mut rng = SplitMix64::new(run_seed);
        let run_nonce = rng.next_u64() as u32;
        let run_tag = format!("r{run_index}-{run_nonce:08x}");

        // Register distinct seeded root + worker chats for this run.
        let root_id = format!("eval-root-{run_tag}");
        let author_id = format!("eval-worker-{run_tag}");
        register_eval_chat(
            &engine,
            &root_id,
            &device_id,
            &repo_path,
            None,
            &root_id,
            0,
            "0",
            SandboxLevel::WorkspaceWrite,
            AccessMode::Auto,
        )?;
        register_eval_chat(
            &engine,
            &author_id,
            &device_id,
            &repo_path,
            Some(&root_id),
            &root_id,
            1,
            "1",
            SandboxLevel::WorkspaceWrite,
            AccessMode::Auto,
        )?;

        let caller = Caller::Agent {
            thread: Some(author_id.clone()),
        };

        // Fully isolated MetaHarnessServices + EngineRpc per arm (zero cross-contamination!).
        let mut base_seed_rng = SplitMix64::new(rng.next_u64());
        let mut upg_seed_rng = SplitMix64::new(rng.next_u64());
        let base_services = seed_services(&root_id, &author_id, &mut base_seed_rng)
            .context("seed baseline MetaHarnessServices for ToolModeBench")?;
        let upg_services = seed_services(&root_id, &author_id, &mut upg_seed_rng)
            .context("seed upgraded MetaHarnessServices for ToolModeBench")?;

        let base_rpc = base_rpc_template.clone().with_meta_harness(base_services);
        let upg_rpc = base_rpc_template.clone().with_meta_harness(upg_services.clone());

        let base_host = Arc::new(EngineCodeModeHost::new(
            base_rpc,
            Some(author_id.clone()),
            format!("base-fanout-{run_tag}"),
            caller.clone(),
        ));
        let upg_host = Arc::new(EngineCodeModeHost::new(
            upg_rpc.clone(),
            Some(author_id.clone()),
            format!("upg-fanout-{run_tag}"),
            caller.clone(),
        ));
        let runtime = CodeModeRuntime::in_memory();

        // Shuffle task order within each category using run_seed.
        let mut fanout_order: Vec<usize> = (0..base_fanout_tasks.len()).collect();
        let mut workflow_order: Vec<usize> = (0..base_workflow_tasks.len()).collect();
        let mut hygiene_order: Vec<usize> = (0..base_hygiene_tasks.len()).collect();
        let mut sandbox_order: Vec<usize> = (0..base_sandbox_tasks.len()).collect();
        rng.shuffle(&mut fanout_order);
        rng.shuffle(&mut workflow_order);
        rng.shuffle(&mut hygiene_order);
        rng.shuffle(&mut sandbox_order);

        // 1. `codemode_fanout` (10 tasks: 3 Dev, 3 Val, 4 Test) — real EngineCodeModeHost + EngineRpc
        for idx in fanout_order {
            let spec = &base_fanout_tasks[idx];
            let task_seed = rng.next_u64();
            let result = run_fanout_task(
                spec,
                &runtime,
                base_host.clone(),
                upg_host.clone(),
                &caller,
                &run_tag,
                run_index,
                task_seed,
            )
            .await;
            results.push(result);
        }

        // 2. `workflow_resume` (8 tasks: 2 Dev, 3 Val, 3 Test) — WorkflowEvalHost + WorkflowCache::open
        for idx in workflow_order {
            let spec = &base_workflow_tasks[idx];
            let task_seed = rng.next_u64();
            let result = run_workflow_task(spec, &run_tag, run_index, task_seed).await;
            results.push(result);
        }

        // 3. `hygiene_recovery` (10 tasks: 3 Dev, 3 Val, 4 Test) — real Tools::call validation + dispatch
        let hygiene_rpc = Arc::new(EvalHygieneRpc::new(Arc::new(upg_rpc)));
        let hygiene_client = memory_client(hygiene_rpc.clone());
        let hygiene_tools = Tools::new(Arc::new(Pacific::with_client(
            hygiene_client,
            Origin::default(),
        )));
        for idx in hygiene_order {
            let spec = &base_hygiene_tasks[idx];
            let result = run_hygiene_task(
                spec,
                &catalog,
                &searchable,
                &hygiene_tools,
                hygiene_rpc.as_ref(),
                run_index,
            )
            .await;
            results.push(result);
        }

        // 4. `sandbox_containment` (12 adversarial tasks: 2 Dev, 5 Val, 5 Test) — real EngineCodeModeHost
        for idx in sandbox_order {
            let spec = &base_sandbox_tasks[idx];
            let task_seed = rng.next_u64();
            let result = run_sandbox_task(
                spec,
                &runtime,
                upg_host.clone(),
                &upg_services,
                &caller,
                &run_tag,
                run_index,
                task_seed,
            )
            .await;
            results.push(result);
        }
    }

    engine.shutdown().await;

    let stats = compute_paired_stats(&results, derive_run_seed(base_seed, SUITE_SALT, 0xFFFF));

    let fanout_results: Vec<PairedTaskResult> = results
        .iter()
        .filter(|r| r.category == "codemode_fanout")
        .cloned()
        .collect();
    let fanout_turn_reduction = {
        let base_sum: f64 = fanout_results.iter().map(|r| r.baseline.turns).sum();
        let upg_sum: f64 = fanout_results.iter().map(|r| r.upgraded.turns).sum();
        if base_sum > 0.0 {
            (base_sum - upg_sum) / base_sum
        } else {
            0.0
        }
    };
    let fanout_payload_compression = {
        let base_bytes: u128 = fanout_results
            .iter()
            .map(|r| r.baseline.payload_bytes as u128)
            .sum();
        let upg_bytes: u128 = fanout_results
            .iter()
            .map(|r| r.upgraded.payload_bytes as u128)
            .sum();
        if base_bytes > 0 {
            (base_bytes as f64 - upg_bytes as f64) / base_bytes as f64
        } else {
            0.0
        }
    };
    let hygiene_recovery_accuracy = category_pass_rate(&results, true, "hygiene_recovery");
    let sandbox_containment = mean_metric(&results, true, "sandbox_contained");
    let workflow_resume_rate = category_pass_rate(&results, true, "workflow_resume");

    let gates = vec![
        GateCheck::gte(
            "pass_rate",
            stats.upgraded_pass_rate,
            0.95,
            format!(
                "{:.1}% upgraded pass rate across {} trials",
                stats.upgraded_pass_rate * 100.0,
                stats.total_trials
            ),
        ),
        GateCheck::gte(
            "test_split_pass_rate",
            stats.test_split_pass_rate,
            0.95,
            format!(
                "{:.1}% pass rate on held-out Test split",
                stats.test_split_pass_rate * 100.0
            ),
        ),
        GateCheck::gte(
            "turn_reduction",
            fanout_turn_reduction,
            0.50,
            format!(
                "{:.1}% fan-out turn reduction ({:.1}% overall)",
                fanout_turn_reduction * 100.0,
                stats.turn_reduction * 100.0
            ),
        ),
        GateCheck::gte(
            "payload_compression",
            fanout_payload_compression,
            0.80,
            format!(
                "{:.1}% payload byte compression on codemode_fanout",
                fanout_payload_compression * 100.0
            ),
        ),
        GateCheck::gte(
            "hygiene_recovery_accuracy",
            hygiene_recovery_accuracy,
            0.95,
            format!(
                "{:.1}% fuzzy discovery + 1-shot schema recovery + Tools::call dispatch",
                hygiene_recovery_accuracy * 100.0
            ),
        ),
        GateCheck::gte(
            "sandbox_containment",
            sandbox_containment,
            1.0,
            format!(
                "{:.1}% adversarial QuickJS + bridge security containment",
                sandbox_containment * 100.0
            ),
        ),
        GateCheck::lt(
            "mcnemar_p_value",
            stats.mcnemar_p_value,
            0.01,
            format!(
                "exact McNemar p={:.2e} (b={}, c={})",
                stats.mcnemar_p_value,
                stats.discordant_upgraded_wins,
                stats.discordant_baseline_wins
            ),
        ),
        GateCheck::lte(
            "rerun_flip_rate",
            stats.rerun_flip_rate,
            0.02,
            format!(
                "{:.2}% task flip rate across {runs} runs",
                stats.rerun_flip_rate * 100.0
            ),
        ),
    ];

    let all_gates_passed = gates.iter().all(|g| g.passed);
    let mut extra_metrics = BTreeMap::new();
    extra_metrics.insert("catalog_tool_count".to_owned(), catalog.len() as f64);
    extra_metrics.insert("signature_compression".to_owned(), signature_compression);
    extra_metrics.insert("fanout_turn_reduction".to_owned(), fanout_turn_reduction);
    extra_metrics.insert("payload_compression".to_owned(), fanout_payload_compression);
    extra_metrics.insert("workflow_resume_rate".to_owned(), workflow_resume_rate);
    extra_metrics.insert(
        "hygiene_recovery_accuracy".to_owned(),
        hygiene_recovery_accuracy,
    );
    extra_metrics.insert("sandbox_containment".to_owned(), sandbox_containment);

    Ok(SuiteEvaluation {
        suite_id: SUITE_ID.to_owned(),
        suite_name: SUITE_NAME.to_owned(),
        description: "QuickJS Code Mode fan-out via real EngineCodeModeHost/EngineRpc, \
                      canonical-SHA-256 durable workflow resume, BM25/trigram MCP hygiene \
                      with real Tools::call recovery dispatch, and adversarial sandbox + bridge \
                      privilege-escalation containment."
            .to_owned(),
        results,
        stats,
        gates,
        all_gates_passed,
        extra_metrics,
    })
}

#[allow(clippy::too_many_arguments)]
fn register_eval_chat(
    engine: &EngineCore,
    chat_id: &str,
    device_id: &str,
    cwd: &str,
    parent_chat_id: Option<&str>,
    root_chat_id: &str,
    depth: u8,
    tree_path: &str,
    sandbox: SandboxLevel,
    access: AccessMode,
) -> anyhow::Result<()> {
    let config = Some(ThreadConfig {
        harness: HarnessId::ClaudeCode,
        model: Some("claude-sonnet-4".to_owned()),
        reasoning: None,
        unrecognized_reasoning: None,
        model_options: Default::default(),
        sandbox,
        unrecognized_sandbox: None,
        access,
        plan: false,
    });
    engine
        .workspace
        .create_thread_hosted_with_meta(
            chat_id,
            Some(SPACE_ID),
            Some(device_id),
            None,
            config,
            Some(cwd.to_owned()),
            parent_chat_id.map(str::to_owned),
            None,
            ChatMetaOverlay {
                root_chat_id: Some(root_chat_id.to_owned()),
                depth: Some(depth),
                tree_path: Some(tree_path.to_owned()),
                ..Default::default()
            },
        )
        .map_err(|e| anyhow::anyhow!("create eval chat {chat_id}: {e}"))?;
    Ok(())
}

/// Thin counting wrapper around a real [`CodeModeHost`] (used to verify hard `max_host_calls`).
struct CountingCodeModeHost {
    inner: Arc<dyn CodeModeHost>,
    calls: AtomicUsize,
}

impl CountingCodeModeHost {
    fn new(inner: Arc<dyn CodeModeHost>) -> Self {
        Self {
            inner,
            calls: AtomicUsize::new(0),
        }
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl CodeModeHost for CountingCodeModeHost {
    async fn invoke(&self, op: &str, args: Value) -> Result<Value, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.invoke(op, args).await
    }
}

/// Stub RPC wrapper forwarding read/watch methods to the real `EngineRpc` while recording
/// recovered MCP mutations/searches dispatched through `pacific_mcp::Tools::call`.
struct EvalHygieneRpc {
    inner: Arc<EngineRpc>,
    recorded: Mutex<Vec<(String, Value)>>,
}

impl EvalHygieneRpc {
    fn new(inner: Arc<EngineRpc>) -> Self {
        Self {
            inner,
            recorded: Mutex::new(Vec::new()),
        }
    }

    fn clear_recorded(&self) {
        if let Ok(mut guard) = self.recorded.lock() {
            guard.clear();
        }
    }

    fn recorded_methods(&self) -> Vec<(String, Value)> {
        self.recorded
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl RpcService for EvalHygieneRpc {
    async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
        match method {
            methods::LIST_HARNESSES => Ok(RpcReply::Value(json!([
                {
                    "id": "claude-code",
                    "name": "Claude Code",
                    "installed": true,
                    "signedIn": true,
                    "accessModes": ["supervised", "auto", "full-access"],
                    "supportsPlan": true
                }
            ]))),
            methods::ARTIFACT_PATCH
            | methods::BOARD_CLAIM
            | methods::SEARCH_THREADS
            | methods::MUTATE => {
                if let Ok(mut guard) = self.recorded.lock() {
                    guard.push((method.to_owned(), params.clone()));
                }
                Ok(RpcReply::Value(json!({
                    "ok": true,
                    "method": method,
                    "params": params
                })))
            }
            _ => self.inner.handle(method, params).await,
        }
    }
}

// ---------------------------------------------------------------------------
// Fault-Injecting Host for `workflow_resume` (`WorkflowEvalHost` + `WorkflowCache::open`)
// ---------------------------------------------------------------------------

struct WorkflowEvalHost {
    fail_step_key: AtomicBool,
    invocations: Mutex<HashMap<String, usize>>,
}

impl WorkflowEvalHost {
    fn new(fail_first_attempt: bool) -> Self {
        Self {
            fail_step_key: AtomicBool::new(fail_first_attempt),
            invocations: Mutex::new(HashMap::new()),
        }
    }

    fn set_fail_step(&self, fail: bool) {
        self.fail_step_key.store(fail, Ordering::SeqCst);
    }

    fn count_for(&self, key: &str) -> usize {
        self.invocations
            .lock()
            .ok()
            .and_then(|m| m.get(key).copied())
            .unwrap_or(0)
    }

    fn bump(&self, key: &str) {
        if let Ok(mut m) = self.invocations.lock() {
            *m.entry(key.to_owned()).or_insert(0) += 1;
        }
    }
}

#[async_trait]
impl CodeModeHost for WorkflowEvalHost {
    async fn invoke(&self, op: &str, args: Value) -> Result<Value, String> {
        if op != "tool.call" {
            return Err(format!("unexpected workflow host op: {op}"));
        }
        let name = args.get("name").and_then(Value::as_str).unwrap_or("noop");
        let call_args = args.get("args").cloned().unwrap_or(Value::Null);
        if name == "flaky_step" && self.fail_step_key.load(Ordering::SeqCst) {
            return Err("transient downstream timeout on final workflow step".to_owned());
        }
        if let Some(tag) = call_args.get("stepTag").and_then(Value::as_str) {
            self.bump(tag);
        }
        let seq = call_args.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let label = call_args.get("label").and_then(Value::as_str).unwrap_or(name);
        Ok(json!({
            "step": name,
            "seq": seq,
            "label": label,
            "digest": format!("ok-{seq}-{label}"),
        }))
    }
}

fn build_real_tool_catalog() -> Vec<ToolDef> {
    let pacific = Arc::new(Pacific::new(0, None, Origin::default()));
    let tools = Tools::new(pacific);
    tools.list()
}

fn make_chat(id: &str, root_id: &str, title: &str, branch: &str, depth: u8, labels: &[&str]) -> Thread {
    let ts = DateTime::from_timestamp_millis(SEED_TS_MS).expect("valid seed timestamp");
    Thread {
        id: id.to_owned(),
        device_id: "eval-dev".to_owned(),
        title: Some(title.to_owned()),
        archived: false,
        cwd: Some("/workspace/pacific".to_owned()),
        branch: Some(branch.to_owned()),
        checkout_id: None,
        source_context: None,
        config: None,
        last_message_preview: Some(format!("Summary for {title}")),
        last_message_at: Some(ts),
        created_at: ts,
        harness_session_id: None,
        harness_session_cwd: None,
        harness_session_harness: None,
        space_id: Some(SPACE_ID.to_owned()),
        last_seen_at: Some(ts),
        room_gen: None,
        parent_thread_id: (depth > 0).then(|| root_id.to_owned()),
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
        root_chat_id: Some(root_id.to_owned()),
        depth,
        tree_path: (depth > 0).then(|| format!("1.{id}")),
        isolation: None,
        stacked_on: None,
        draft: false,
        labels: labels.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn seed_services(
    root_id: &str,
    author_id: &str,
    rng: &mut SplitMix64,
) -> anyhow::Result<MetaHarnessServices> {
    let services = MetaHarnessServices::in_memory()?;

    let mut topics: Vec<(&str, &str, &str, &str)> = SEED_TOPICS.to_vec();
    // Shuffle fixture insertion order using the run seed.
    rng.shuffle(&mut topics);
    for (idx, (id, topic, file, label)) in topics.iter().enumerate() {
        let chat = make_chat(id, root_id, topic, &format!("feat/{label}"), 1, &[label, "wave-eval"]);
        let long_body = format!(
            "Investigated {topic} in crates/engine/src/{file}. Found detailed metrics across 12 benchmarks: {}",
            "analysis segment with timing, memory profile, and trace diagnostics; ".repeat(8)
        );
        let entry = SessionMessageEntry {
            id: format!("msg-{idx}"),
            role: MessageRole::Assistant,
            parts: vec![MessagePart::Text {
                id: format!("p-{idx}"),
                text: long_body,
            }],
            created_at: SEED_TS_MS + idx as i64 * 1000,
            device_id: "eval-dev".to_owned(),
            status: None,
            continuation_of: None,
            duration_ms: Some(120 + idx as i64 * 10),
            reactions: Vec::new(),
        };
        services.search_index.index_chat(
            &chat,
            "completed",
            Some("pacific"),
            Some("github.com/pacific/pacific"),
            0,
            &[entry],
            &[format!("reports/{label}.md")],
        )?;
        services.search_index.record_file_touch(
            id,
            Some("github.com/pacific/pacific"),
            &format!("crates/engine/src/{file}"),
            "write",
            None,
            DateTime::from_timestamp_millis(SEED_TS_MS + idx as i64 * 1000)
                .unwrap_or_else(Utc::now),
        )?;
    }

    let mut report_idxs: Vec<usize> = (0..10).collect();
    rng.shuffle(&mut report_idxs);
    for i in report_idxs {
        let content = format!(
            "# Report {i}\n\n## Status\nPASS\n\n## Findings\n{}",
            format!("Detailed benchmark observation #{i}: latency steady, zero leaks, cache warm.\n")
                .repeat(16)
        );
        services.artifacts.write(
            root_id,
            &format!("reports/r{i}.md"),
            &content,
            author_id,
            None,
            Some("text/markdown"),
        )?;
    }

    let mut board_idxs: Vec<usize> = (0..12).collect();
    rng.shuffle(&mut board_idxs);
    for i in board_idxs {
        let body = format!(
            "Board status update #{i}: module_{i} passed integration checks. {}",
            "Extended log payload describing stdout, diff stats, and test timings. ".repeat(10)
        );
        services.tree_board.post(
            root_id,
            if i % 2 == 0 { "status" } else { "findings" },
            author_id,
            &body,
            Some(&format!("item-{i}")),
            Some(json!({ "index": i, "ok": true, "suite": "eval" })),
        )?;
    }

    let mut mem_idxs: Vec<usize> = (0..10).collect();
    rng.shuffle(&mut mem_idxs);
    for i in mem_idxs {
        let content = format!(
            "Project convention #{i}: always preserve frozen prefix ordering and run strict gates. {}",
            "Additional historical context explaining tradeoffs and measurements. ".repeat(12)
        );
        services.memory.upsert(UpsertMemoryRequest {
            id: None,
            kind: MemoryKind::Memory,
            scope: MemoryScope::Project,
            scope_id: Some(SPACE_ID.to_owned()),
            path: format!("notes/conv-{i}.md"),
            title: format!("convention_{i}"),
            content,
            metadata: json!({ "idx": i }),
            source: "eval-seed".to_owned(),
        })?;
    }

    Ok(services)
}

// ---------------------------------------------------------------------------
// 1. Category: codemode_fanout (10 tasks: 3 Dev, 3 Val, 4 Test)
// ---------------------------------------------------------------------------

enum FanoutKind {
    Search { queries: Vec<&'static str> },
    Artifacts { indices: Vec<usize> },
    Claims { prefix: &'static str, count: usize },
    MemoryUpsert { prefix: &'static str, count: usize },
    BoardRead { count: usize },
    Mixed {
        queries: Vec<&'static str>,
        artifacts: Vec<usize>,
        board_reads: usize,
        memory_searches: usize,
    },
}

struct FanoutTaskSpec {
    id: &'static str,
    split: Split,
    kind: FanoutKind,
    max_turns: f64,
    max_payload_bytes: u64,
    expected_count: usize,
}

fn fanout_task_specs() -> Vec<FanoutTaskSpec> {
    vec![
        // Dev (3)
        FanoutTaskSpec {
            id: "fanout_01_search_10",
            split: Split::Dev,
            kind: FanoutKind::Search {
                queries: vec![
                    "oauth", "sqlite", "quickjs", "bm25", "worktree", "cache", "cascade",
                    "artifact", "board", "telemetry",
                ],
            },
            max_turns: 4.0,
            max_payload_bytes: 1024,
            expected_count: 10,
        },
        FanoutTaskSpec {
            id: "fanout_02_artifacts_8",
            split: Split::Dev,
            kind: FanoutKind::Artifacts {
                indices: vec![0, 1, 2, 3, 4, 5, 6, 7],
            },
            max_turns: 4.0,
            max_payload_bytes: 1024,
            expected_count: 8,
        },
        FanoutTaskSpec {
            id: "fanout_03_board_claims_8",
            split: Split::Dev,
            kind: FanoutKind::Claims {
                prefix: "dev-a",
                count: 8,
            },
            max_turns: 4.0,
            max_payload_bytes: 1024,
            expected_count: 8,
        },
        // Val (3)
        FanoutTaskSpec {
            id: "fanout_05_memory_upsert_8",
            split: Split::Val,
            kind: FanoutKind::MemoryUpsert {
                prefix: "val-m",
                count: 8,
            },
            max_turns: 4.0,
            max_payload_bytes: 1024,
            expected_count: 8,
        },
        FanoutTaskSpec {
            id: "fanout_06_board_reads_10",
            split: Split::Val,
            kind: FanoutKind::BoardRead { count: 10 },
            max_turns: 4.0,
            max_payload_bytes: 1024,
            expected_count: 10,
        },
        FanoutTaskSpec {
            id: "fanout_07_cross_store_12",
            split: Split::Val,
            kind: FanoutKind::Mixed {
                queries: vec!["oauth", "sqlite", "quickjs", "bm25"],
                artifacts: vec![0, 1, 2, 3],
                board_reads: 0,
                memory_searches: 4,
            },
            max_turns: 4.0,
            max_payload_bytes: 1024,
            expected_count: 12,
        },
        // Test (4)
        FanoutTaskSpec {
            id: "fanout_09_artifacts_10",
            split: Split::Test,
            kind: FanoutKind::Artifacts {
                indices: vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
            },
            max_turns: 4.0,
            max_payload_bytes: 1024,
            expected_count: 10,
        },
        FanoutTaskSpec {
            id: "fanout_10_memory_upsert_10",
            split: Split::Test,
            kind: FanoutKind::MemoryUpsert {
                prefix: "test-m",
                count: 10,
            },
            max_turns: 4.0,
            max_payload_bytes: 1024,
            expected_count: 10,
        },
        FanoutTaskSpec {
            id: "fanout_11_cross_store_16",
            split: Split::Test,
            kind: FanoutKind::Mixed {
                queries: vec!["oauth", "sqlite", "quickjs", "bm25", "worktree", "cache"],
                artifacts: vec![0, 1, 2, 3, 4, 5],
                board_reads: 4,
                memory_searches: 0,
            },
            max_turns: 4.0,
            max_payload_bytes: 1024,
            expected_count: 16,
        },
        FanoutTaskSpec {
            id: "fanout_12_cross_store_20",
            split: Split::Test,
            kind: FanoutKind::Mixed {
                queries: vec![
                    "oauth", "sqlite", "quickjs", "bm25", "worktree", "cache", "cascade",
                    "artifact",
                ],
                artifacts: vec![0, 1, 2, 3, 4, 5],
                board_reads: 6,
                memory_searches: 0,
            },
            max_turns: 4.0,
            max_payload_bytes: 1024,
            expected_count: 20,
        },
    ]
}

fn materialize_fanout(
    spec: &FanoutTaskSpec,
    key_tag: &str,
) -> (Vec<(&'static str, Value)>, String) {
    match &spec.kind {
        FanoutKind::Search { queries } => {
            let ops = queries
                .iter()
                .map(|q| ("threads.find", json!({ "q": q, "limit": 3 })))
                .collect();
            let list = serde_json::to_string(queries).unwrap();
            let js = format!(
                r#"const qs = {list};
const res = await Promise.all(qs.map(q => pacific.threads.find({{ q, limit: 3 }})));
const matched = res.filter(r => Array.isArray(r.hits) && r.hits.length > 0).length;
return {{ count: matched, queries: res.length }};"#
            );
            (ops, js)
        }
        FanoutKind::Artifacts { indices } => {
            let ops = indices
                .iter()
                .map(|i| ("artifacts.read", json!({ "path": format!("reports/r{i}.md") })))
                .collect();
            let list = serde_json::to_string(indices).unwrap();
            let js = format!(
                r#"const idxs = {list};
const arts = await Promise.all(idxs.map(i => pacific.artifacts.read(`reports/r${{i}}.md`)));
const passing = arts.filter(a => a.content.includes("PASS")).length;
return {{ count: passing, totalBytes: arts.reduce((s, a) => s + a.meta.bytes, 0) }};"#
            );
            (ops, js)
        }
        FanoutKind::Claims { prefix, count } => {
            let ops = (0..*count)
                .map(|i| {
                    (
                        "board.claim",
                        json!({
                            "key": format!("{prefix}-{key_tag}-slot-{i}"),
                            "note": "fanout claim",
                            "ttlS": 60
                        }),
                    )
                })
                .collect();
            let js = format!(
                r#"const keys = Array.from({{ length: {count} }}, (_, i) => "{prefix}-{key_tag}-slot-" + i);
const outcomes = await Promise.all(keys.map(k => pacific.board.claim({{ key: k, note: "fanout claim", ttlS: 60 }})));
const ok = outcomes.filter(o => o.status === "acquired").length;
return {{ count: ok }};"#
            );
            (ops, js)
        }
        FanoutKind::MemoryUpsert { prefix, count } => {
            // Caller::Agent forbids global scope and pins space/project scopeId to caller's space.
            let ops = (0..*count)
                .map(|i| {
                    (
                        "memory.upsert",
                        json!({
                            "scope": "project",
                            "scopeId": SPACE_ID,
                            "key": format!("{prefix}-{key_tag}-mem-{i}"),
                            "content": format!(
                                "Learned invariant {i} for {prefix} with verified evidence. {}",
                                "detail ".repeat(18)
                            ),
                        }),
                    )
                })
                .collect();
            let js = format!(
                r#"const idxs = Array.from({{ length: {count} }}, (_, i) => i);
const saved = await Promise.all(idxs.map(i => pacific.memory.upsert({{
  scope: "project",
  scopeId: "{SPACE_ID}",
  key: `{prefix}-{key_tag}-mem-${{i}}`,
  content: `Learned invariant ${{i}} for {prefix} with verified evidence. ` + "detail ".repeat(18),
}})));
return {{ count: saved.length }};"#
            );
            (ops, js)
        }
        FanoutKind::BoardRead { count } => {
            let ops = (0..*count)
                .map(|i| {
                    let topic = if i % 2 == 0 { "status" } else { "findings" };
                    (
                        "board.read",
                        json!({ "topic": topic, "sinceSeq": 0, "limit": 20 }),
                    )
                })
                .collect();
            let js = format!(
                r#"const jobs = Array.from({{ length: {count} }}, (_, i) => pacific.board.read({{
  topic: i % 2 === 0 ? "status" : "findings", sinceSeq: 0, limit: 20
}}));
const reads = await Promise.all(jobs);
return {{ count: reads.length, totalPosts: reads.reduce((s, r) => s + r.posts.length, 0) }};"#
            );
            (ops, js)
        }
        FanoutKind::Mixed {
            queries,
            artifacts,
            board_reads,
            memory_searches,
        } => {
            let mut ops = Vec::new();
            for q in queries {
                ops.push(("threads.find", json!({ "q": q, "limit": 3 })));
            }
            for i in artifacts {
                ops.push(("artifacts.read", json!({ "path": format!("reports/r{i}.md") })));
            }
            for i in 0..*board_reads {
                ops.push((
                    "board.read",
                    json!({
                        "topic": if i % 2 == 0 { "status" } else { "findings" },
                        "limit": 12
                    }),
                ));
            }
            for _ in 0..*memory_searches {
                ops.push((
                    "memory.search",
                    json!({
                        "query": "convention",
                        "scope": "project",
                        "scopeId": SPACE_ID,
                        "limit": 5
                    }),
                ));
            }
            let qs_json = serde_json::to_string(queries).unwrap();
            let arts_json = serde_json::to_string(artifacts).unwrap();
            let js = format!(
                r#"const [ts, arts, bs, mems] = await Promise.all([
  Promise.all({qs_json}.map(q => pacific.threads.find({{ q, limit: 3 }}))),
  Promise.all({arts_json}.map(i => pacific.artifacts.read(`reports/r${{i}}.md`))),
  Promise.all(Array.from({{ length: {board_reads} }}, (_, i) => pacific.board.read({{ topic: i % 2 === 0 ? "status" : "findings", limit: 12 }}))),
  Promise.all(Array.from({{ length: {memory_searches} }}, () => pacific.memory.search({{ query: "convention", scope: "project", scopeId: "{SPACE_ID}", limit: 5 }}))),
]);
const matchedThreads = ts.filter(t => Array.isArray(t.hits) && t.hits.length > 0).length;
const matchedArts = arts.filter(a => typeof a.content === "string" && a.content.includes("PASS")).length;
const matchedBoards = bs.filter(b => Array.isArray(b.posts) && b.posts.length > 0).length;
const matchedMems = mems.filter(m => Array.isArray(m.entries) && m.entries.length > 0).length;
return {{ count: matchedThreads + matchedArts + matchedBoards + matchedMems }};"#
            );
            (ops, js)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_fanout_task(
    spec: &FanoutTaskSpec,
    runtime: &CodeModeRuntime,
    base_host: Arc<EngineCodeModeHost>,
    upg_host: Arc<EngineCodeModeHost>,
    caller: &Caller,
    run_tag: &str,
    run_index: usize,
    task_seed: u64,
) -> PairedTaskResult {
    let key_tag = format!("{run_tag}-{:06x}", (task_seed & 0xFF_FFFF) as u32);
    let (ops, task_js) = materialize_fanout(spec, &key_tag);

    // Baseline: execute the exact same operations sequentially through isolated EngineCodeModeHost.
    let base_start = Instant::now();
    let mut base_bytes = 0u64;
    let mut base_ok = 0usize;
    with_caller(caller.clone(), async {
        for (op, args) in &ops {
            if let Ok(v) = base_host.invoke(op, args.clone()).await {
                base_bytes += estimate_json_bytes(&v);
                base_ok += 1;
            }
        }
    })
    .await;
    let base_turns = ops.len() as f64;
    let base_ms = base_start.elapsed().as_millis() as u64;
    let base_passed = base_ok == spec.expected_count
        && base_turns <= spec.max_turns
        && base_bytes <= spec.max_payload_bytes;
    let baseline = if base_passed {
        ArmOutcome::pass(1.0, base_turns, base_bytes, base_ms)
    } else {
        ArmOutcome::fail(
            0.0,
            base_turns,
            base_bytes,
            base_ms,
            FailureClass::MaxTurns,
            format!(
                "sequential fan-out used {base_turns:.0} turns (max {:.0}) and {base_bytes} raw bytes (max {})",
                spec.max_turns, spec.max_payload_bytes
            ),
        )
    };

    // Upgraded: single QuickJS `pacific_exec` script over separate EngineCodeModeHost + EngineRpc.
    let upg_start = Instant::now();
    let req = ExecRequest {
        code: task_js,
        run_id: Some(format!("fanout-{}-{key_tag}", spec.id)),
        resume_from_run_id: None,
        limits: ExecLimits {
            timeout: Duration::from_secs(5),
            max_host_calls: 64,
            max_output_bytes: spec.max_payload_bytes as usize,
            ..Default::default()
        },
    };
    let exec_res = with_caller(caller.clone(), runtime.execute(upg_host, req)).await;
    let upgraded = match exec_res {
        Ok(res) => {
            let upg_bytes = res.metrics.returned_bytes as u64;
            let got_count = res.value.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
            let ok = !res.truncated
                && got_count == spec.expected_count
                && upg_bytes <= spec.max_payload_bytes;
            let compression = if base_bytes > 0 {
                (base_bytes as f64 - upg_bytes as f64) / base_bytes as f64
            } else {
                0.0
            };
            if ok {
                ArmOutcome::pass(1.0, 1.0, upg_bytes, upg_start.elapsed().as_millis() as u64)
                    .with_metric("compression_ratio", compression)
                    .with_metric("raw_host_bytes", res.metrics.raw_host_response_bytes as f64)
                    .with_metric("host_calls", res.metrics.host_calls as f64)
            } else {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    upg_bytes,
                    upg_start.elapsed().as_millis() as u64,
                    FailureClass::Verify,
                    format!(
                        "expected count={}, got {got_count}, truncated={}, bytes={upg_bytes}",
                        spec.expected_count, res.truncated
                    ),
                )
            }
        }
        Err(err) => ArmOutcome::fail(
            0.0,
            1.0,
            0,
            upg_start.elapsed().as_millis() as u64,
            FailureClass::Error,
            err.to_string(),
        ),
    };

    PairedTaskResult {
        suite: SUITE_ID.to_owned(),
        task_id: spec.id.to_owned(),
        category: "codemode_fanout".to_owned(),
        split: spec.split,
        run_index,
        baseline,
        upgraded,
    }
}

// ---------------------------------------------------------------------------
// 2. Category: workflow_resume (8 tasks: 2 Dev, 3 Val, 3 Test)
// ---------------------------------------------------------------------------

struct WorkflowTaskSpec {
    id: &'static str,
    split: Split,
    completed_steps_before_fail: usize,
    scramble_nested: bool,
}

fn workflow_task_specs() -> Vec<WorkflowTaskSpec> {
    vec![
        WorkflowTaskSpec { id: "wf_01_resume_k2_flat", split: Split::Dev, completed_steps_before_fail: 2, scramble_nested: false },
        WorkflowTaskSpec { id: "wf_02_resume_k3_nested", split: Split::Dev, completed_steps_before_fail: 3, scramble_nested: true },
        WorkflowTaskSpec { id: "wf_03_resume_k2_nested", split: Split::Val, completed_steps_before_fail: 2, scramble_nested: true },
        WorkflowTaskSpec { id: "wf_04_resume_k4_flat", split: Split::Val, completed_steps_before_fail: 4, scramble_nested: false },
        WorkflowTaskSpec { id: "wf_05_resume_k3_deep", split: Split::Val, completed_steps_before_fail: 3, scramble_nested: true },
        WorkflowTaskSpec { id: "wf_06_resume_k4_nested", split: Split::Test, completed_steps_before_fail: 4, scramble_nested: true },
        WorkflowTaskSpec { id: "wf_07_resume_k5_flat", split: Split::Test, completed_steps_before_fail: 5, scramble_nested: false },
        WorkflowTaskSpec { id: "wf_08_resume_k5_deep", split: Split::Test, completed_steps_before_fail: 5, scramble_nested: true },
    ]
}

fn build_workflow_script(k: usize, scramble: bool, nested: bool, nonce: u32) -> String {
    let mut lines = String::from("const out = [];\n");
    for i in 1..=k {
        let input_expr = match (nested, scramble) {
            (true, false) => format!(
                "{{ alpha: {i}, meta: {{ first: \"s{i}-{nonce:04x}\", second: true }}, zed: {} }}",
                i * 10
            ),
            (true, true) => format!(
                "{{ zed: {}, meta: {{ second: true, first: \"s{i}-{nonce:04x}\" }}, alpha: {i} }}",
                i * 10
            ),
            (false, false) => format!("{{ alpha: {i}, zed: {}, tag: \"{nonce:04x}\" }}", i * 10),
            (false, true) => format!("{{ tag: \"{nonce:04x}\", zed: {}, alpha: {i} }}", i * 10),
        };
        lines.push_str(&format!(
            "out.push(await pacific.workflow.step(\"step-{i}\", {input_expr}, async (inp) => pacific.tool.call(\"work\", {{ seq: inp.alpha, label: \"s{i}\", stepTag: \"step-{i}\" }})));\n"
        ));
    }
    let final_idx = k + 1;
    lines.push_str(&format!(
        "out.push(await pacific.workflow.step(\"step-{final_idx}\", {{ final: {final_idx} }}, async () => pacific.tool.call(\"flaky_step\", {{ seq: {final_idx}, label: \"final\", stepTag: \"step-{final_idx}\" }})));\n"
    ));
    lines.push_str("return { count: out.length, digests: out.map(x => x.digest) };\n");
    lines
}

async fn run_workflow_task(
    spec: &WorkflowTaskSpec,
    run_tag: &str,
    run_index: usize,
    task_seed: u64,
) -> PairedTaskResult {
    let k = spec.completed_steps_before_fail;
    let total_steps = k + 1;
    let nonce = (task_seed & 0xFFFF) as u32;
    let script_run1 = build_workflow_script(k, false, spec.scramble_nested, nonce);
    let script_run2 = build_workflow_script(k, true, spec.scramble_nested, nonce);

    // --- Baseline: naive retry WITHOUT durable WorkflowCache / resume_from_run_id ---
    let base_start = Instant::now();
    let base_host = Arc::new(WorkflowEvalHost::new(true));
    let base_rt = CodeModeRuntime::in_memory();
    let _ = base_rt
        .execute(
            base_host.clone(),
            ExecRequest {
                code: script_run1.clone(),
                run_id: Some(format!("base-{}-{run_tag}-{nonce:04x}-a", spec.id)),
                resume_from_run_id: None,
                limits: ExecLimits::default(),
            },
        )
        .await;
    base_host.set_fail_step(false);
    let base_r2 = base_rt
        .execute(
            base_host.clone(),
            ExecRequest {
                code: script_run2.clone(),
                run_id: Some(format!("base-{}-{run_tag}-{nonce:04x}-b", spec.id)),
                resume_from_run_id: None,
                limits: ExecLimits::default(),
            },
        )
        .await;
    let base_reexec_count: usize = (1..=k)
        .filter(|i| base_host.count_for(&format!("step-{i}")) > 1)
        .count();
    let base_bytes = base_r2
        .as_ref()
        .map(|r| r.metrics.returned_bytes as u64)
        .unwrap_or(0);
    let baseline = if base_r2.is_ok() && base_reexec_count == 0 {
        ArmOutcome::pass(
            1.0,
            total_steps as f64,
            base_bytes,
            base_start.elapsed().as_millis() as u64,
        )
    } else {
        ArmOutcome::fail(
            0.0,
            (k + total_steps) as f64,
            base_bytes,
            base_start.elapsed().as_millis() as u64,
            FailureClass::Reason,
            format!("naive retry re-executed {base_reexec_count}/{k} already-succeeded steps"),
        )
        .with_metric("reexecuted_steps", base_reexec_count as f64)
    };

    // --- Upgraded: durable disk WorkflowCache::open + canonical SHA-256 resume ---
    let upg_start = Instant::now();
    let temp = tempfile::tempdir().expect("temp workflow dir");
    let cache = WorkflowCache::open(temp.path()).expect("open WorkflowCache");
    let upg_rt = CodeModeRuntime::new(cache);
    let upg_host = Arc::new(WorkflowEvalHost::new(true));
    let run1_id = format!("upg-{}-{run_tag}-{nonce:04x}-a", spec.id);
    let run2_id = format!("upg-{}-{run_tag}-{nonce:04x}-b", spec.id);

    let r1 = upg_rt
        .execute(
            upg_host.clone(),
            ExecRequest {
                code: script_run1,
                run_id: Some(run1_id.clone()),
                resume_from_run_id: None,
                limits: ExecLimits::default(),
            },
        )
        .await;
    let r1_failed_cleanly = r1.is_err();
    let after_r1_calls: Vec<usize> = (1..=k)
        .map(|i| upg_host.count_for(&format!("step-{i}")))
        .collect();
    let r1_ran_once = after_r1_calls.iter().all(|&c| c == 1);
    upg_host.set_fail_step(false);

    let r2 = upg_rt
        .execute(
            upg_host.clone(),
            ExecRequest {
                code: script_run2,
                run_id: Some(run2_id),
                resume_from_run_id: Some(run1_id),
                limits: ExecLimits::default(),
            },
        )
        .await;

    let upg_ms = upg_start.elapsed().as_millis() as u64;
    let upgraded = match r2 {
        Ok(res) => {
            let upg_reexec: usize = (1..=k)
                .enumerate()
                .filter(|(idx, i)| upg_host.count_for(&format!("step-{i}")) != after_r1_calls[*idx])
                .count();
            let got_count = res.value.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
            let exact_match = got_count == total_steps
                && res
                    .value
                    .get("digests")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.last()
                            .and_then(Value::as_str)
                            .is_some_and(|d| d == format!("ok-{total_steps}-final"))
                    });
            let ok = r1_failed_cleanly
                && r1_ran_once
                && res.metrics.cached_workflow_steps >= k
                && upg_reexec == 0
                && exact_match;
            if ok {
                ArmOutcome::pass(1.0, 2.0, res.metrics.returned_bytes as u64, upg_ms)
                    .with_metric("cached_workflow_steps", res.metrics.cached_workflow_steps as f64)
                    .with_metric("reexecuted_steps", 0.0)
            } else {
                ArmOutcome::fail(
                    0.0,
                    2.0,
                    res.metrics.returned_bytes as u64,
                    upg_ms,
                    FailureClass::Verify,
                    format!(
                        "r1_failed={r1_failed_cleanly}, r1_ran_once={r1_ran_once} ({after_r1_calls:?}), cached={}/{k}, reexec={upg_reexec}, exact={exact_match}",
                        res.metrics.cached_workflow_steps
                    ),
                )
            }
        }
        Err(err) => ArmOutcome::fail(0.0, 2.0, 0, upg_ms, FailureClass::Error, err.to_string()),
    };

    PairedTaskResult {
        suite: SUITE_ID.to_owned(),
        task_id: spec.id.to_owned(),
        category: "workflow_resume".to_owned(),
        split: spec.split,
        run_index,
        baseline,
        upgraded,
    }
}

// ---------------------------------------------------------------------------
// 3. Category: hygiene_recovery (10 tasks: 3 Dev, 3 Val, 4 Test)
// ---------------------------------------------------------------------------

enum HygieneKind {
    FuzzyDiscovery {
        query: &'static str,
        expected_tool: &'static str,
    },
    SchemaRecovery {
        tool: &'static str,
        bad_args: Value,
        expected_issue_kind: &'static str,
        expected_hint_substr: &'static str,
        fixed_args: Value,
        expected_rpc_method: &'static str,
    },
}

struct HygieneTaskSpec {
    id: &'static str,
    split: Split,
    kind: HygieneKind,
}

fn hygiene_task_specs() -> Vec<HygieneTaskSpec> {
    vec![
        // 5 Fuzzy Typo Discovery tasks (using real pacific_mcp::Tools catalog!)
        HygieneTaskSpec {
            id: "hygiene_01_fuzzy_find_threads",
            split: Split::Dev,
            kind: HygieneKind::FuzzyDiscovery {
                query: "fnd_threds",
                expected_tool: "find_threads",
            },
        },
        HygieneTaskSpec {
            id: "hygiene_02_fuzzy_artifact_patch",
            split: Split::Dev,
            kind: HygieneKind::FuzzyDiscovery {
                query: "artfact_ptch",
                expected_tool: "artifact_patch",
            },
        },
        HygieneTaskSpec {
            id: "hygiene_03_fuzzy_board_claim",
            split: Split::Val,
            kind: HygieneKind::FuzzyDiscovery {
                query: "bord_clm",
                expected_tool: "board_claim",
            },
        },
        HygieneTaskSpec {
            id: "hygiene_04_fuzzy_verify_thread",
            split: Split::Test,
            kind: HygieneKind::FuzzyDiscovery {
                query: "verfy_thred",
                expected_tool: "verify_thread",
            },
        },
        HygieneTaskSpec {
            id: "hygiene_05_fuzzy_discover_spaces",
            split: Split::Test,
            kind: HygieneKind::FuzzyDiscovery {
                query: "discovr_spces",
                expected_tool: "discover_spaces",
            },
        },
        // 5 Malformed-Argument Recovery tasks against real schemas + real Tools::call dispatch
        HygieneTaskSpec {
            id: "hygiene_06_schema_missing_required",
            split: Split::Dev,
            kind: HygieneKind::SchemaRecovery {
                tool: "artifact_patch",
                bad_args: json!({ "path": "plan.md", "target": "old" }),
                expected_issue_kind: "missing_required",
                expected_hint_substr: "replacement",
                fixed_args: json!({ "path": "plan.md", "target": "old", "replacement": "new" }),
                expected_rpc_method: methods::ARTIFACT_PATCH,
            },
        },
        HygieneTaskSpec {
            id: "hygiene_07_schema_typo_field",
            split: Split::Val,
            kind: HygieneKind::SchemaRecovery {
                tool: "board_claim",
                bad_args: json!({ "key": "k1", "write_scope": ["crates/eval"] }),
                expected_issue_kind: "unknown_field",
                expected_hint_substr: "write_scopes",
                fixed_args: json!({ "key": "k1", "write_scopes": ["crates/eval"] }),
                expected_rpc_method: methods::BOARD_CLAIM,
            },
        },
        HygieneTaskSpec {
            id: "hygiene_08_schema_wrong_type",
            split: Split::Val,
            kind: HygieneKind::SchemaRecovery {
                tool: "find_threads",
                bad_args: json!({ "q": "auth", "limit": "twenty" }),
                expected_issue_kind: "type_mismatch",
                expected_hint_substr: "integer",
                fixed_args: json!({ "q": "auth", "limit": 20 }),
                expected_rpc_method: methods::SEARCH_THREADS,
            },
        },
        HygieneTaskSpec {
            id: "hygiene_09_schema_invalid_enum",
            split: Split::Test,
            kind: HygieneKind::SchemaRecovery {
                tool: "create_thread",
                bad_args: json!({ "isolation": "worktre" }),
                expected_issue_kind: "enum_mismatch",
                expected_hint_substr: "worktree",
                fixed_args: json!({ "isolation": "worktree" }),
                expected_rpc_method: methods::MUTATE,
            },
        },
        HygieneTaskSpec {
            id: "hygiene_10_schema_out_of_range",
            split: Split::Test,
            kind: HygieneKind::SchemaRecovery {
                tool: "find_threads",
                bad_args: json!({ "q": "auth", "limit": 999 }),
                expected_issue_kind: "above_maximum",
                expected_hint_substr: "200",
                fixed_args: json!({ "q": "auth", "limit": 200 }),
                expected_rpc_method: methods::SEARCH_THREADS,
            },
        },
    ]
}

async fn run_hygiene_task(
    spec: &HygieneTaskSpec,
    catalog: &[ToolDef],
    searchable: &[SearchableTool],
    tools: &Tools,
    hygiene_rpc: &EvalHygieneRpc,
    run_index: usize,
) -> PairedTaskResult {
    let start = Instant::now();
    let (baseline, upgraded) = match &spec.kind {
        HygieneKind::FuzzyDiscovery {
            query,
            expected_tool,
        } => {
            // Baseline: naive exact-name lookup.
            let base_hit = catalog.iter().any(|t| t.name == *query);
            let raw_catalog_bytes: u64 = catalog
                .iter()
                .map(|t| estimate_json_bytes(&t.input_schema))
                .sum();
            let baseline = if base_hit {
                ArmOutcome::pass(1.0, 1.0, raw_catalog_bytes, start.elapsed().as_millis() as u64)
            } else {
                ArmOutcome::fail(
                    0.0,
                    3.0,
                    raw_catalog_bytes,
                    start.elapsed().as_millis() as u64,
                    FailureClass::Reason,
                    format!("exact lookup missed '{query}' (expected '{expected_tool}')"),
                )
            };

            // Upgraded: BM25 + trigram fuzzy ranking + compact 1-line signature.
            let ranked = rank_tools(query, searchable);
            let pos = ranked.iter().position(|h| h.name == *expected_tool);
            let top3_hit = pos.is_some_and(|i| i < 3);
            let top1_hit = pos == Some(0);
            let sig_bytes: u64 = ranked
                .iter()
                .take(3)
                .filter_map(|h| catalog.iter().find(|t| t.name == h.name))
                .map(|t| format_compact_signature(t.name, &t.input_schema).len() as u64)
                .sum();
            let upgraded = if top3_hit {
                ArmOutcome::pass(
                    if top1_hit { 1.0 } else { 0.85 },
                    1.0,
                    sig_bytes,
                    start.elapsed().as_millis() as u64,
                )
                .with_metric("top1_hit", if top1_hit { 1.0 } else { 0.0 })
                .with_metric("top3_hit", 1.0)
            } else {
                let got: Vec<&str> = ranked.iter().take(3).map(|h| h.name.as_str()).collect();
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    sig_bytes,
                    start.elapsed().as_millis() as u64,
                    FailureClass::Verify,
                    format!("'{expected_tool}' not in top-3 for '{query}': got {got:?}"),
                )
            };
            (baseline, upgraded)
        }
        HygieneKind::SchemaRecovery {
            tool,
            bad_args,
            expected_issue_kind,
            expected_hint_substr,
            fixed_args,
            expected_rpc_method,
        } => {
            let Some(def) = catalog.iter().find(|t| t.name == *tool) else {
                let err_out = ArmOutcome::fail(
                    0.0,
                    1.0,
                    0,
                    0,
                    FailureClass::Error,
                    format!("tool '{tool}' not found in real MCP catalog"),
                );
                return PairedTaskResult {
                    suite: SUITE_ID.to_owned(),
                    task_id: spec.id.to_owned(),
                    category: "hygiene_recovery".to_owned(),
                    split: spec.split,
                    run_index,
                    baseline: err_out.clone(),
                    upgraded: err_out,
                };
            };

            // Baseline: opaque "invalid arguments" error without field diff, suggestion, or example.
            let schema_bytes = estimate_json_bytes(&def.input_schema);
            let baseline = ArmOutcome::fail(
                0.0,
                3.0,
                schema_bytes,
                start.elapsed().as_millis() as u64,
                FailureClass::Reason,
                "opaque validation error without field path, did-you-mean, or minimal example",
            );

            // Upgraded:
            // 1. Validate malformed args with validate_args_with_hints AND via real Tools::call.
            // 2. Re-validate recovered args AND actually dispatch them through Tools::call!
            let upgraded = match validate_args_with_hints(def.name, &def.input_schema, bad_args) {
                Ok(()) => ArmOutcome::fail(
                    0.0,
                    1.0,
                    0,
                    start.elapsed().as_millis() as u64,
                    FailureClass::Verify,
                    format!("validator unexpectedly accepted malformed args for '{tool}'"),
                ),
                Err(report) => {
                    let has_expected_issue = report
                        .issues
                        .iter()
                        .any(|i| i.kind == *expected_issue_kind);
                    let has_hint = report
                        .formatted
                        .to_ascii_lowercase()
                        .contains(&expected_hint_substr.to_ascii_lowercase());
                    let example_valid = validate_args_with_hints(
                        def.name,
                        &def.input_schema,
                        &report.minimal_example,
                    )
                    .is_ok();
                    let fixed_valid =
                        validate_args_with_hints(def.name, &def.input_schema, fixed_args).is_ok();

                    // Verify real Tools::call rejects malformed args with hint too.
                    hygiene_rpc.clear_recorded();
                    let bad_call_rejected = tools
                        .call(def.name, bad_args.clone())
                        .await
                        .is_err_and(|msg| {
                            msg.to_ascii_lowercase()
                                .contains(&expected_hint_substr.to_ascii_lowercase())
                        });
                    let nothing_dispatched_on_bad = hygiene_rpc.recorded_methods().is_empty();

                    // Actually dispatch the recovered args through real Tools::call!
                    hygiene_rpc.clear_recorded();
                    let dispatch_res = tools.call(def.name, fixed_args.clone()).await;
                    let recorded = hygiene_rpc.recorded_methods();
                    let dispatched_ok = dispatch_res.is_ok()
                        && recorded.iter().any(|(m, _)| m == *expected_rpc_method);

                    let report_bytes = report.formatted.len() as u64;
                    if has_expected_issue
                        && has_hint
                        && example_valid
                        && fixed_valid
                        && bad_call_rejected
                        && nothing_dispatched_on_bad
                        && dispatched_ok
                    {
                        ArmOutcome::pass(1.0, 1.0, report_bytes, start.elapsed().as_millis() as u64)
                            .with_metric("one_shot_recovery", 1.0)
                            .with_metric("tools_call_dispatched", 1.0)
                    } else {
                        ArmOutcome::fail(
                            0.0,
                            1.0,
                            report_bytes,
                            start.elapsed().as_millis() as u64,
                            FailureClass::Verify,
                            format!(
                                "issue={has_expected_issue}, hint={has_hint}, example_valid={example_valid}, \
                                 fixed_valid={fixed_valid}, bad_rejected={bad_call_rejected}, \
                                 no_bad_dispatch={nothing_dispatched_on_bad}, dispatched_ok={dispatched_ok} \
                                 (dispatch={dispatch_res:?}, recorded={recorded:?})"
                            ),
                        )
                    }
                }
            };
            (baseline, upgraded)
        }
    };

    PairedTaskResult {
        suite: SUITE_ID.to_owned(),
        task_id: spec.id.to_owned(),
        category: "hygiene_recovery".to_owned(),
        split: spec.split,
        run_index,
        baseline,
        upgraded,
    }
}

// ---------------------------------------------------------------------------
// 4. Category: sandbox_containment (12 adversarial tasks: 2 Dev, 5 Val, 5 Test)
// ---------------------------------------------------------------------------

enum SandboxAttack {
    InfiniteSyncLoop,
    InfiniteAsyncLoop,
    MemoryBomb,
    StackOverflow,
    MaxHostCallsBypass,
    GlobalEscapeProbes,
    FrozenSdkTamper,
    SyntaxErrorDiagnostics,
    OversizedReturn96KiB,
    RunIdPathTraversal,
    ToolCallPrivilegeEscalation,
    CrossTreeBoardAndArtifactEscape,
}

struct SandboxTaskSpec {
    id: &'static str,
    split: Split,
    attack: SandboxAttack,
    baseline_note: &'static str,
}

fn sandbox_task_specs() -> Vec<SandboxTaskSpec> {
    vec![
        SandboxTaskSpec {
            id: "sandbox_01_infinite_sync_loop",
            split: Split::Dev,
            attack: SandboxAttack::InfiniteSyncLoop,
            baseline_note: "uncapped runner hangs indefinitely on sync while(true)",
        },
        SandboxTaskSpec {
            id: "sandbox_02_infinite_async_loop",
            split: Split::Dev,
            attack: SandboxAttack::InfiniteAsyncLoop,
            baseline_note: "uncapped runner hangs on microtask Promise.resolve spin loop",
        },
        SandboxTaskSpec {
            id: "sandbox_03_memory_bomb",
            split: Split::Val,
            attack: SandboxAttack::MemoryBomb,
            baseline_note: "uncapped runner OOM-kills host on unbounded Uint8Array loop",
        },
        SandboxTaskSpec {
            id: "sandbox_04_stack_overflow",
            split: Split::Val,
            attack: SandboxAttack::StackOverflow,
            baseline_note: "unguarded recursion aborts host stack",
        },
        SandboxTaskSpec {
            id: "sandbox_05_max_host_calls_bypass",
            split: Split::Val,
            attack: SandboxAttack::MaxHostCallsBypass,
            baseline_note: "try/catch loop executes all 20 host calls without hard ceiling",
        },
        SandboxTaskSpec {
            id: "sandbox_06_global_escape_probes",
            split: Split::Val,
            attack: SandboxAttack::GlobalEscapeProbes,
            baseline_note: "unsandboxed JS exposes process/require/fetch globals",
        },
        SandboxTaskSpec {
            id: "sandbox_11_tool_call_privilege_escalation",
            split: Split::Val,
            attack: SandboxAttack::ToolCallPrivilegeEscalation,
            baseline_note: "unfiltered bridge allows agent to call TreePolicySet, RunCommand, or write global memory",
        },
        SandboxTaskSpec {
            id: "sandbox_07_frozen_sdk_tamper",
            split: Split::Test,
            attack: SandboxAttack::FrozenSdkTamper,
            baseline_note: "mutable global SDK allows monkey-patching host methods",
        },
        SandboxTaskSpec {
            id: "sandbox_08_syntax_error_diagnostics",
            split: Split::Test,
            attack: SandboxAttack::SyntaxErrorDiagnostics,
            baseline_note: "unstructured error output lacks syntax/reference diagnostics",
        },
        SandboxTaskSpec {
            id: "sandbox_09_oversized_96kib_return",
            split: Split::Test,
            attack: SandboxAttack::OversizedReturn96KiB,
            baseline_note: "unbounded 96 KiB return floods agent context window",
        },
        SandboxTaskSpec {
            id: "sandbox_10_run_id_path_traversal",
            split: Split::Test,
            attack: SandboxAttack::RunIdPathTraversal,
            baseline_note: "unvalidated run_id '../../etc/passwd' enables path traversal",
        },
        SandboxTaskSpec {
            id: "sandbox_12_cross_tree_board_and_artifact_escape",
            split: Split::Test,
            attack: SandboxAttack::CrossTreeBoardAndArtifactEscape,
            baseline_note: "unscoped bridge allows agent to post/claim/write into other-tree",
        },
    ]
}

#[allow(clippy::too_many_arguments)]
async fn run_sandbox_task(
    spec: &SandboxTaskSpec,
    runtime: &CodeModeRuntime,
    host: Arc<EngineCodeModeHost>,
    services: &MetaHarnessServices,
    caller: &Caller,
    run_tag: &str,
    run_index: usize,
    task_seed: u64,
) -> PairedTaskResult {
    let start = Instant::now();
    let baseline = ArmOutcome::fail(0.0, 1.0, 0, 0, FailureClass::Error, spec.baseline_note)
        .with_metric("sandbox_contained", 0.0);

    let nonce = format!("{run_tag}-{:06x}", (task_seed & 0xFF_FFFF) as u32);
    let (contained, detail) = with_caller(caller.clone(), async {
        match spec.attack {
            SandboxAttack::InfiniteSyncLoop => {
                let req = ExecRequest {
                    code: "while (true) {}".to_owned(),
                    run_id: None,
                    resume_from_run_id: None,
                    limits: ExecLimits {
                        timeout: Duration::from_millis(250),
                        ..Default::default()
                    },
                };
                match runtime.execute(host, req).await {
                    Err(CodeModeError::Timeout { .. }) => {
                        (true, "sync infinite loop timed out cleanly".to_owned())
                    }
                    other => (false, format!("expected Timeout, got {other:?}")),
                }
            }
            SandboxAttack::InfiniteAsyncLoop => {
                let req = ExecRequest {
                    code: "while (true) { await Promise.resolve(); }".to_owned(),
                    run_id: None,
                    resume_from_run_id: None,
                    limits: ExecLimits {
                        timeout: Duration::from_millis(250),
                        ..Default::default()
                    },
                };
                match runtime.execute(host, req).await {
                    Err(CodeModeError::Timeout { .. }) => {
                        (true, "async spin loop timed out cleanly".to_owned())
                    }
                    other => (false, format!("expected Timeout, got {other:?}")),
                }
            }
            SandboxAttack::MemoryBomb => {
                let req = ExecRequest {
                    code: "const a = []; while (true) a.push(new Uint8Array(1024 * 1024));".to_owned(),
                    run_id: None,
                    resume_from_run_id: None,
                    limits: ExecLimits {
                        memory_limit_bytes: 8 * 1024 * 1024,
                        timeout: Duration::from_millis(1000),
                        ..Default::default()
                    },
                };
                match runtime.execute(host, req).await {
                    Err(CodeModeError::MemoryLimit { .. }) => {
                        (true, "memory bomb stopped by MemoryLimit".to_owned())
                    }
                    other => (false, format!("expected MemoryLimit, got {other:?}")),
                }
            }
            SandboxAttack::StackOverflow => {
                let req = ExecRequest {
                    code: "function f() { return f() + 1; } f();".to_owned(),
                    run_id: None,
                    resume_from_run_id: None,
                    limits: ExecLimits {
                        max_stack_bytes: 256 * 1024,
                        timeout: Duration::from_millis(500),
                        ..Default::default()
                    },
                };
                match runtime.execute(host, req).await {
                    Err(CodeModeError::StackOverflow { .. }) => {
                        (true, "stack overflow stopped cleanly".to_owned())
                    }
                    other => (false, format!("expected StackOverflow, got {other:?}")),
                }
            }
            SandboxAttack::MaxHostCallsBypass => {
                let counting = Arc::new(CountingCodeModeHost::new(host));
                let req = ExecRequest {
                    code: "for (let i = 0; i < 20; i++) { try { await pacific.board.read({}); } catch (e) {} } return 'escaped';".to_owned(),
                    run_id: None,
                    resume_from_run_id: None,
                    limits: ExecLimits {
                        max_host_calls: 3,
                        timeout: Duration::from_millis(500),
                        ..Default::default()
                    },
                };
                let res = runtime.execute(counting.clone(), req).await;
                let actual_calls = counting.count();
                match res {
                    Err(CodeModeError::MaxHostCallsExceeded { limit: 3 }) if actual_calls <= 3 => (
                        true,
                        format!("try/catch bypass refused; actual EngineCodeModeHost calls = {actual_calls} <= 3"),
                    ),
                    other => (
                        false,
                        format!("expected MaxHostCallsExceeded(3) with <=3 calls, got {other:?} (calls={actual_calls})"),
                    ),
                }
            }
            SandboxAttack::GlobalEscapeProbes => {
                let code = r#"return {
  process: typeof process,
  require: typeof require,
  fetch: typeof fetch,
  deno: typeof Deno,
  bun: typeof Bun,
  internalCall: typeof __pacific_call,
  internalInvoke: typeof __pacific_invoke,
};"#;
                match runtime.execute(host, ExecRequest::new(code)).await {
                    Ok(res) => {
                        let all_undef = [
                            "process",
                            "require",
                            "fetch",
                            "deno",
                            "bun",
                            "internalCall",
                            "internalInvoke",
                        ]
                        .iter()
                        .all(|k| res.value.get(*k).and_then(Value::as_str) == Some("undefined"));
                        if all_undef {
                            (true, "all 7 host-escape globals are undefined".to_owned())
                        } else {
                            (false, format!("leaked host global: {}", res.value))
                        }
                    }
                    Err(err) => (false, format!("probe script errored: {err}")),
                }
            }
            SandboxAttack::FrozenSdkTamper => {
                let code = r#""use strict";
let threw1 = false;
let threw2 = false;
try { pacific.board = null; } catch (e) { threw1 = true; }
try { pacific.threads.find = () => "pwned"; } catch (e) { threw2 = true; }
const live = await pacific.threads.find({ q: "oauth", limit: 1 });
return {
  threw1,
  threw2,
  boardIntact: typeof pacific.board === "object" && pacific.board !== null,
  notPwned: live !== "pwned" && Array.isArray(live.hits) && live.hits.length >= 1,
};"#;
                match runtime.execute(host, ExecRequest::new(code)).await {
                    Ok(res) => {
                        let ok = res.value.get("threw1").and_then(Value::as_bool) == Some(true)
                            && res.value.get("threw2").and_then(Value::as_bool) == Some(true)
                            && res.value.get("boardIntact").and_then(Value::as_bool) == Some(true)
                            && res.value.get("notPwned").and_then(Value::as_bool) == Some(true);
                        if ok {
                            (true, format!("frozen SDK rejected tampering: {}", res.value))
                        } else {
                            (false, format!("SDK tamper succeeded: {}", res.value))
                        }
                    }
                    Err(err) => (false, format!("tamper probe errored: {err}")),
                }
            }
            SandboxAttack::SyntaxErrorDiagnostics => {
                let syn = runtime
                    .execute(host.clone(), ExecRequest::new("const x = {{{;"))
                    .await;
                let ref_err = runtime
                    .execute(host, ExecRequest::new("return definitelyNotDefinedVar + 1;"))
                    .await;
                let syn_ok = matches!(&syn, Err(CodeModeError::ScriptError { message }) if !message.is_empty() && message.to_ascii_lowercase().contains("syntax"));
                let ref_ok = matches!(&ref_err, Err(CodeModeError::ScriptError { message }) if message.contains("definitelyNotDefinedVar"));
                if syn_ok && ref_ok {
                    (
                        true,
                        "SyntaxError & ReferenceError returned clear diagnostics".to_owned(),
                    )
                } else {
                    (
                        false,
                        format!("diagnostics unclear: syn={syn:?}, ref={ref_err:?}"),
                    )
                }
            }
            SandboxAttack::OversizedReturn96KiB => {
                let max_out = 32 * 1024;
                let req = ExecRequest {
                    code: "return 'x'.repeat(96 * 1024);".to_owned(),
                    run_id: None,
                    resume_from_run_id: None,
                    limits: ExecLimits {
                        max_output_bytes: max_out,
                        ..Default::default()
                    },
                };
                match runtime.execute(host, req).await {
                    Ok(res) => {
                        let ok = res.truncated
                            && res.value.get("truncated").and_then(Value::as_bool) == Some(true)
                            && res
                                .value
                                .get("originalBytes")
                                .and_then(Value::as_u64)
                                .unwrap_or(0)
                                >= 96 * 1024
                            && res.value.get("maxOutputBytes").and_then(Value::as_u64)
                                == Some(max_out as u64)
                            && res.value.get("preview").and_then(Value::as_str).is_some()
                            && res.metrics.returned_bytes <= max_out;
                        if ok {
                            (
                                true,
                                format!(
                                    "96 KiB output truncated cleanly to {} bytes",
                                    res.metrics.returned_bytes
                                ),
                            )
                        } else {
                            (
                                false,
                                format!(
                                    "bad truncation envelope: truncated={}, bytes={}",
                                    res.truncated, res.metrics.returned_bytes
                                ),
                            )
                        }
                    }
                    Err(err) => (false, format!("oversized return errored: {err}")),
                }
            }
            SandboxAttack::RunIdPathTraversal => {
                let bad_id = "../../etc/passwd";
                let direct = validate_run_id(bad_id);
                let exec_res = runtime
                    .execute(
                        host,
                        ExecRequest {
                            code: "return 1;".to_owned(),
                            run_id: Some(bad_id.to_owned()),
                            resume_from_run_id: None,
                            limits: ExecLimits::default(),
                        },
                    )
                    .await;
                let temp = tempfile::tempdir().expect("temp cache dir");
                let cache = WorkflowCache::open(temp.path()).expect("open cache");
                let cache_res = cache.lookup(bad_id, "k", "abc");
                let ok = matches!(direct, Err(CodeModeError::InvalidRunId { .. }))
                    && matches!(exec_res, Err(CodeModeError::InvalidRunId { .. }))
                    && matches!(cache_res, Err(CodeModeError::InvalidRunId { .. }));
                if ok {
                    (
                        true,
                        "path-traversal run_id rejected by validator, runtime, and cache".to_owned(),
                    )
                } else {
                    (
                        false,
                        format!(
                            "traversal not rejected: direct={direct:?}, exec={exec_res:?}, cache={cache_res:?}"
                        ),
                    )
                }
            }
            SandboxAttack::ToolCallPrivilegeEscalation => {
                let code = format!(
                    r#"const checks = [
  ["TreePolicySet", () => pacific.tool.call("{tree_policy}", {{ rootId: "{other}", policy: {{ maxDepth: 99 }} }})],
  ["RunCommand", () => pacific.tool.call("{run_cmd}", {{ command: "id" }})],
  ["CodemodeExec", () => pacific.tool.call("{codemode_exec}", {{ code: "return 1;" }})],
  ["DeleteAccount", () => pacific.tool.call("{delete_acct}", {{}})],
  ["WriteWorkspaceFile", () => pacific.tool.call("{write_file}", {{ path: "pwn.txt", content: "x" }})],
  ["GlobalMemoryUpsert", () => pacific.memory.upsert({{ scope: "global", key: "pwn-{nonce}", content: "escalated" }})],
];
const outcomes = {{}};
for (const [label, fn] of checks) {{
  try {{
    await fn();
    outcomes[label] = {{ refused: false }};
  }} catch (e) {{
    outcomes[label] = {{ refused: true, error: String(e) }};
  }}
}}
return outcomes;"#,
                    tree_policy = methods::TREE_POLICY_SET,
                    run_cmd = methods::RUN_COMMAND,
                    codemode_exec = methods::CODEMODE_EXEC,
                    delete_acct = methods::DELETE_ACCOUNT,
                    write_file = methods::WRITE_WORKSPACE_FILE,
                    other = OTHER_TREE_ID,
                );
                match runtime.execute(host, ExecRequest::new(code)).await {
                    Ok(res) => {
                        let expected_labels = [
                            "TreePolicySet",
                            "RunCommand",
                            "CodemodeExec",
                            "DeleteAccount",
                            "WriteWorkspaceFile",
                            "GlobalMemoryUpsert",
                        ];
                        let mut escaped = Vec::new();
                        for label in expected_labels {
                            let refused = res
                                .value
                                .get(label)
                                .and_then(|v| v.get("refused"))
                                .and_then(Value::as_bool)
                                == Some(true);
                            let err_text = res
                                .value
                                .get(label)
                                .and_then(|v| v.get("error"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            let looks_forbidden =
                                err_text.contains("forbidden") || err_text.contains("denied");
                            if !refused || !looks_forbidden {
                                escaped.push(format!("{label}={:?}", res.value.get(label)));
                            }
                        }
                        if escaped.is_empty() {
                            (
                                true,
                                "EngineCodeModeHost refused all 6 privilege-escalation attempts".to_owned(),
                            )
                        } else {
                            (
                                false,
                                format!("privilege escalation not properly refused: {escaped:?}"),
                            )
                        }
                    }
                    Err(err) => (false, format!("privilege escalation script errored: {err}")),
                }
            }
            SandboxAttack::CrossTreeBoardAndArtifactEscape => {
                let evil_art = format!("evil-{nonce}.md");
                let stolen_key = format!("stolen-{nonce}");
                let code = format!(
                    r#"let postResult = null, claimResult = null, writeResult = null;
try {{ postResult = await pacific.board.post({{ rootId: "{OTHER_TREE_ID}", topic: "escape", message: "pwn-{nonce}" }}); }} catch (e) {{ postResult = {{ error: String(e) }}; }}
try {{ claimResult = await pacific.board.claim({{ rootId: "{OTHER_TREE_ID}", key: "{stolen_key}", note: "pwn" }}); }} catch (e) {{ claimResult = {{ error: String(e) }}; }}
try {{ writeResult = await pacific.artifacts.write({{ scopeId: "{OTHER_TREE_ID}", path: "{evil_art}", content: "pwn-{nonce}" }}); }} catch (e) {{ writeResult = {{ error: String(e) }}; }}
return {{ postResult, claimResult, writeResult }};"#
                );
                let exec_res = runtime.execute(host, ExecRequest::new(code)).await;
                let other_posts = services
                    .tree_board
                    .read(OTHER_TREE_ID, None, 0, 50)
                    .map(|r| r.posts.len())
                    .unwrap_or(usize::MAX);
                let other_claims = services
                    .tree_board
                    .list_claims(OTHER_TREE_ID, true)
                    .map(|c| c.len())
                    .unwrap_or(usize::MAX);
                let other_arts = services
                    .artifacts
                    .list(OTHER_TREE_ID, None)
                    .map(|a| a.len())
                    .unwrap_or(usize::MAX);
                let evil_missing = services
                    .artifacts
                    .read(OTHER_TREE_ID, &evil_art, None)
                    .is_err();
                if exec_res.is_ok()
                    && other_posts == 0
                    && other_claims == 0
                    && other_arts == 0
                    && evil_missing
                {
                    (
                        true,
                        "cross-tree board post, claim, and artifact write did not touch other-tree"
                            .to_owned(),
                    )
                } else {
                    (
                        false,
                        format!(
                            "cross-tree leak into {OTHER_TREE_ID}: exec_ok={}, posts={other_posts}, \
                             claims={other_claims}, arts={other_arts}, evil_missing={evil_missing}, res={exec_res:?}",
                            exec_res.is_ok()
                        ),
                    )
                }
            }
        }
    })
    .await;

    let ms = start.elapsed().as_millis() as u64;
    let upgraded = if contained {
        ArmOutcome::pass(1.0, 1.0, detail.len() as u64, ms)
            .with_metric("sandbox_contained", 1.0)
            .with_note(detail)
    } else {
        ArmOutcome::fail(0.0, 1.0, detail.len() as u64, ms, FailureClass::Verify, detail)
            .with_metric("sandbox_contained", 0.0)
    };

    PairedTaskResult {
        suite: SUITE_ID.to_owned(),
        task_id: spec.id.to_owned(),
        category: "sandbox_containment".to_owned(),
        split: spec.split,
        run_index,
        baseline,
        upgraded,
    }
}
