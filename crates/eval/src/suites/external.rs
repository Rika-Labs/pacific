//! Suite E: `ExternalBench` & Harness-Tax Gate: startup overhead, prompt-cache prefix stability,
//! hygiene/context protection, wire auth, RegistryDoc/WorkspaceDoc persistence and Code Mode
//! SDK parity.
//!
//! 25 unique tasks (6 Dev, 7 Val, 12 Test) across 3 categories:
//! - `harness_tax_and_cache` (7): total startup context (`cli_instructions` + catalog) amortized
//!   over a 10-turn x 10,000-token coding session (`<= 1.05`).
//! - `hygiene_protection` (10): `spill_large_output`, `prepare_image_for_context` (binary bytes
//!   excluded from text token sums via JSON metadata `payload_bytes`), and `ToolDoomLoopGuard`.
//! - `wire_auth_and_harbor` (8): `CALLING_THREAD_METHODS` pinning, real `EngineCore` +
//!   `Caller::Agent` refusals, `WorkspaceDoc` & `RegistryDoc` persistence, byte-exact
//!   `pacific_exec({ sdk_types: true })` parity, and exec flag mapping.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use image::{ImageFormat, Rgb, RgbImage};
use pacific_codemode::{SUPPORTED_OPS, sdk_type_definitions};
use pacific_doc::{RegistryDoc, WorkspaceDoc};
use pacific_engine::workspace_host::ChatMetaOverlay;
use pacific_engine::{EngineCore, HarnessRegistry};
use pacific_mcp::hygiene::{
    DEFAULT_MAX_IMAGE_BYTES, DEFAULT_MAX_IMAGE_SIDE, DEFAULT_MAX_OUTPUT_BYTES,
    DEFAULT_MAX_OUTPUT_LINES, ToolDoomLoopGuard, prepare_image_for_context, spill_large_output,
};
use pacific_mcp::{Delegation, Origin, Pacific, Tools, cli_instructions};
use pacific_proto::{
    AccessMode, ChildKind, DelegationPolicy, HarnessId, SandboxLevel, Thread, ThreadConfig,
    ThreadIsolation,
};
use pacific_rpc::{
    CALLING_THREAD_METHODS, RpcError, RpcReply, RpcService, agent_allowed, agent_service,
    memory_client, methods,
};
use serde_json::{Value, json};

use crate::harness::{estimate_json_bytes, mean_metric};
use crate::stats::{SplitMix64, compute_stats, derive_run_seed};
use crate::types::{ArmOutcome, FailureClass, GateCheck, Split, SuiteEvaluation, TaskResult};

const SUITE_ID: &str = "external";
const SUITE_NAME: &str = "ExternalBench";
const SUITE_SALT: u64 = 0x4558_5445_524E_414C; // "EXTERNAL"

// Amortized multi-turn coding session denominator: startup prefix is sent once / cached.
const SESSION_TURNS: f64 = 10.0;
const TOKENS_PER_TURN: f64 = 10_000.0;
const SESSION_TOKENS: f64 = SESSION_TURNS * TOKENS_PER_TURN;

const AGENT_META_HARNESS_RPCS: [&str; 6] = [
    methods::SEARCH_THREADS,
    methods::DISCOVER_SPACES,
    methods::READ_THREAD_VIEW,
    methods::TREE_POLICY_GET,
    methods::STOP_TREE_CASCADE,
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
        labels: Vec::new(),
    }
}

fn eval_harness_tax_and_cache(
    idx: usize,
    split: Split,
    run_index: usize,
    catalog: &CatalogStats,
) -> anyhow::Result<TaskResult> {
    let t0 = Instant::now();
    let task_id = format!("ext-tax-{:02}", idx + 1);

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
            true,
            vec!["linear".to_owned(), "slack".to_owned()],
        ),
    };
    let instr_bytes =
        cli_instructions(waits, false, Delegation::Off, &ext_servers, sandboxed, allow_pool).len();

    // Symmetric total startup context accounting (sent once / prompt-cached across 10x10k session).
    let startup_base_bytes = instr_bytes + catalog.full_bytes;
    let startup_upg_bytes = instr_bytes + catalog.bridge_bytes;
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

    let upgraded = if idx < 4 {
        // Distinct `cli_instructions` configurations: byte-identical across Off / Parent / Child.
        let off = cli_instructions(waits, false, Delegation::Off, &ext_servers, sandboxed, allow_pool);
        let parent =
            cli_instructions(waits, false, Delegation::Parent, &ext_servers, sandboxed, allow_pool);
        let child =
            cli_instructions(waits, false, Delegation::Child, &ext_servers, sandboxed, allow_pool);
        let stable = off.as_bytes() == parent.as_bytes() && parent.as_bytes() == child.as_bytes();
        let ms = t0.elapsed().as_millis() as u64;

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
        upg
    } else {
        // 3 distinct compact-bridge vs full-catalog structural & tax-ratio checks.
        let check_ok = match idx {
            4 => {
                catalog.bridge_tool_count == 3
                    && catalog.byte_reduction >= 0.85
                    && catalog.bridge_tool_names.iter().any(|n| n == "pacific_discover")
                    && catalog.bridge_tool_names.iter().any(|n| n == "pacific_call")
                    && catalog.bridge_tool_names.iter().any(|n| n == "pacific_exec")
            }
            5 => catalog.discover_has_search_schema && catalog.full_count > 30,
            _ => catalog.bridge_bytes == catalog.bridge_child_bytes && upg_tax <= 1.05,
        };
        let ms = t0.elapsed().as_millis() as u64;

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
                        6 => {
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
        upg
    };

    Ok(TaskResult {
        suite: SUITE_ID.to_owned(),
        task_id,
        category: "harness_tax_and_cache".to_owned(),
        split,
        run_index,
        outcome: upgraded,
    })
}

fn eval_hygiene_protection(
    idx: usize,
    split: Split,
    run_index: usize,
) -> anyhow::Result<TaskResult> {
    let t0 = Instant::now();
    let task_id = format!("ext-hygiene-{:02}", idx + 1);
    let upgraded = if idx < 4 {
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
        upg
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

        let upg_meta_bytes = estimate_json_bytes(&json!({
            "width": prepared.width,
            "height": prepared.height,
            "mime": mime,
            "imageBytes": prepared.bytes.len(),
            "resized": prepared.resized,
        }));
        let ms = t0.elapsed().as_millis() as u64;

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
        upg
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
        upg
    };

    Ok(TaskResult {
        suite: SUITE_ID.to_owned(),
        task_id,
        category: "hygiene_protection".to_owned(),
        split,
        run_index,
        outcome: upgraded,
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
        "child",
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
            ..Default::default()
        },
    )?;
    core.workspace.create_thread_hosted_with_meta(
        "stranger",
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
            root_chat_id: Some("stranger".to_owned()),
            depth: Some(0),
            tree_path: Some("0".to_owned()),
            ..Default::default()
        },
    )?;
    Ok(core)
}

async fn eval_wire_auth_and_harbor(
    idx: usize,
    split: Split,
    run_index: usize,
) -> anyhow::Result<TaskResult> {
    let t0 = Instant::now();
    let task_id = format!("ext-wire-{:02}", idx + 1);
    let upgraded = match idx {
        // Every `CALLING_THREAD_METHODS` entry is pinned to its caller, and agents may call every one in the list below.
        0 => {
            let svc = agent_service(Arc::new(StubRpc), "chat-owner".to_owned());
            let all_allowed = AGENT_META_HARNESS_RPCS.iter().all(|m| agent_allowed(m));
            let denied_ok = !agent_allowed(methods::TREE_POLICY_SET)
                && !agent_allowed(methods::DELETE_ACCOUNT)
                && !agent_allowed(methods::UPSERT_MCP_SERVER)
                && !agent_allowed(methods::RESOLVE_MCP_REQUEST)
                && !agent_allowed(methods::CLOUD_SET_REACH)
                && svc
                    .handle(methods::TREE_POLICY_SET, json!({"chatId": "chat-owner"}))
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

            // Exhaustive check across all exported `CALLING_THREAD_METHODS`.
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
            let all_pinned = own_pinned_ok == calling_count
                && cross_denied == calling_count
                && missing_denied == calling_count
                && null_denied == calling_count;
            let passed = all_allowed && denied_ok && own_chat_ok && stop_tree_target_ok && all_pinned;
            let ms = t0.elapsed().as_millis() as u64;
            let upg_bytes = estimate_json_bytes(&json!({
                "callingCount": calling_count,
                "crossDenied": cross_denied,
                "missingDenied": missing_denied,
                "nullDenied": null_denied,
                "stopTreeTargetOk": stop_tree_target_ok,
            }));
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
                        format!("auth guard failed: all={all_allowed} denied={denied_ok} own={own_chat_ok} stop_tree={stop_tree_target_ok} count={calling_count} own_pin={own_pinned_ok} x={cross_denied} miss={missing_denied} null={null_denied}"),
                    )
                }
        }
        // Real `EngineRpc` + `Caller::Agent`: reading any thread is allowed, running a stranger's is not.
        1 => {
            let data = tempfile::tempdir()?;
            let ws = tempfile::tempdir()?;
            let core = assemble_eval_engine(data.path(), ws.path()).await?;
            let agent = agent_service(core.rpc_service(), "root-owner".to_owned());
            let call = |method: &'static str, params: Value| {
                let agent = agent.clone();
                async move { agent.handle(method, params).await.is_ok() }
            };
            let read_stranger = call(
                methods::READ_THREAD_VIEW,
                json!({ "chatId": "stranger" }),
            )
            .await;
            let read_missing = call(
                methods::READ_THREAD_VIEW,
                json!({ "chatId": "no-such-thread" }),
            )
            .await;
            let stop_stranger = call(
                methods::STOP_TREE_CASCADE,
                json!({ "chatId": "root-owner", "targetChatId": "stranger" }),
            )
            .await;
            let stop_child = call(
                methods::STOP_TREE_CASCADE,
                json!({ "chatId": "root-owner", "targetChatId": "child" }),
            )
            .await;
            let set_policy = call(
                methods::TREE_POLICY_SET,
                json!({ "chatId": "root-owner", "policy": { "maxDepth": 99 } }),
            )
            .await;
            core.shutdown().await;

            let got = (read_stranger, read_missing, stop_stranger, stop_child, set_policy);
            let ms = t0.elapsed().as_millis() as u64;
            if got == (true, false, false, true, false) {
                ArmOutcome::pass(1.0, 1.0, 192, ms)
            } else {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    192,
                    ms,
                    FailureClass::Verify,
                    format!("(read stranger, read missing, stop stranger, stop child, set policy) allowed = {got:?}"),
                )
            }
        }
        // WorkspaceDoc tree-field round-trip + clear.
        2 => {
            let ws = WorkspaceDoc::new();
            let mut rich = make_doc_chat("chat-ws-rt", "dev-a");
            rich.root_chat_id = Some("root-0".to_owned());
            rich.depth = 3;
            rich.tree_path = Some("1.2.3".to_owned());
            rich.isolation = Some(ThreadIsolation::Worktree);
            rich.stacked_on = Some("parent-branch".to_owned());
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
            rich.labels.clear();
            ws2.upsert_thread(&rich)?;
            let clear_ok = ws2.thread(&rich.id)? == Some(rich);
            let ms = t0.elapsed().as_millis() as u64;
            if rt_ok && clear_ok {
                    ArmOutcome::pass(1.0, 1.0, snap.len() as u64, ms)
                } else {
                    ArmOutcome::fail(0.0, 1.0, snap.len() as u64, ms, FailureClass::Verify, "WorkspaceDoc round-trip/clear failed")
                }
        }
        // WorkspaceDoc legacy JSON row compatibility + unknown future isolation enum degradation.
        3 => {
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
                && legacy.labels.is_empty();
            let raw_bytes = estimate_json_bytes(&legacy);
            let ms = t0.elapsed().as_millis() as u64;
            if ok {
                    ArmOutcome::pass(1.0, 1.0, raw_bytes, ms)
                } else {
                    ArmOutcome::fail(0.0, 1.0, raw_bytes, ms, FailureClass::Verify, "legacy compatibility failed")
                }
        }
        // WorkspaceDoc multi-chat tree lineage + special-character labels + Cloud isolation.
        4 => {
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
            child.labels = vec!["sub/agent".to_owned(), "utf8-✓".to_owned()];
            ws.upsert_thread(&root)?;
            ws.upsert_thread(&child)?;
            let snap = ws.export_snapshot()?;
            let ws2 = WorkspaceDoc::new();
            ws2.doc().import(&snap).map_err(|e| anyhow::anyhow!("import: {e}"))?;
            let ok = ws2.thread("lineage-root")? == Some(root) && ws2.thread("lineage-child")? == Some(child);
            let ms = t0.elapsed().as_millis() as u64;
            if ok {
                    ArmOutcome::pass(1.0, 1.0, snap.len() as u64, ms)
                } else {
                    ArmOutcome::fail(0.0, 1.0, snap.len() as u64, ms, FailureClass::Verify, "WorkspaceDoc lineage check failed")
                }
        }
        // Real `RegistryDoc` round-trip persistence + reopen of the tree fields + `set_thread_meta`.
        5 => {
            let mut reg = RegistryDoc::new("dev-reg");
            let mut rich = make_doc_chat("reg-chat-1", "dev-reg");
            rich.root_chat_id = Some("reg-root".to_owned());
            rich.depth = 2;
            rich.tree_path = Some("1.3".to_owned());
            rich.isolation = Some(ThreadIsolation::Worktree);
            rich.stacked_on = Some("feat/parent".to_owned());
            rich.labels = vec!["eval".to_owned(), "registry".to_owned()];
            reg.upsert_thread(&rich)?;

            let bytes1 = reg.to_bytes()?;
            let mut reopened = RegistryDoc::from_bytes(&bytes1, "dev-reg")?;
            let loaded1 = reopened.thread("reg-chat-1")?;
            let upsert_ok = loaded1 == Some(rich.clone());

            // Partial update via `set_thread_meta`.
            let new_labels = vec!["updated".to_owned(), "verified".to_owned()];
            reopened.set_thread_meta(
                "reg-chat-1",
                Some(Some("reg-root-2")),
                Some(4),
                Some(Some("2.1.1.1")),
                Some(Some(ThreadIsolation::Cloud)),
                Some(None),
                Some(&new_labels),
            )?;
            let bytes2 = reopened.to_bytes()?;
            let reopened2 = RegistryDoc::from_bytes(&bytes2, "dev-reg")?;
            let loaded2 = reopened2.thread("reg-chat-1")?;
            let meta_ok = loaded2.as_ref().is_some_and(|c| {
                c.root_chat_id.as_deref() == Some("reg-root-2")
                    && c.depth == 4
                    && c.tree_path.as_deref() == Some("2.1.1.1")
                    && c.isolation == Some(ThreadIsolation::Cloud)
                    && c.stacked_on.is_none()
                    && c.labels == new_labels
            });

            let passed = upsert_ok && meta_ok;
            let ms = t0.elapsed().as_millis() as u64;
            if passed {
                    ArmOutcome::pass(1.0, 1.0, bytes2.len() as u64, ms)
                } else {
                    ArmOutcome::fail(
                        0.0,
                        1.0,
                        bytes2.len() as u64,
                        ms,
                        FailureClass::Verify,
                        format!("RegistryDoc failed: upsert={upsert_ok} meta={meta_ok}"),
                    )
                }
        }
        // Real `pacific_codemode::sdk_type_definitions()` byte-exact parity with
        // `pacific_mcp` `pacific_exec({ sdk_types: true })`!
        6 => {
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
                }
        }
        // Real `pacific_exec` flag parsing/validation via capturing RPC + `pacific_proto`
        // delegation policy round-trip!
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

            let policy = DelegationPolicy::default();
            let rt_ok = serde_json::from_value::<DelegationPolicy>(serde_json::to_value(&policy)?)? == policy;

            let passed = missing_code_err && empty_code_err && mapped_ok && zero_timeout_rejected && over_max_rejected && max_ok && flags_mapped && rt_ok;
            let bytes = estimate_json_bytes(&json!({ "calls": calls, "policy": policy }));
            let ms = t0.elapsed().as_millis() as u64;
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
                }
        }
    };

    Ok(TaskResult {
        suite: SUITE_ID.to_owned(),
        task_id,
        category: "wire_auth_and_harbor".to_owned(),
        split,
        run_index,
        outcome: upgraded,
    })
}

/// The first two tasks of a category are Dev, the last four Test, the rest Val.
fn task_split(idx: usize, count: usize) -> Split {
    if idx < 2 {
        Split::Dev
    } else if idx + 4 >= count {
        Split::Test
    } else {
        Split::Val
    }
}

pub async fn run_suite(runs: usize, base_seed: u64) -> anyhow::Result<SuiteEvaluation> {
    let catalog = measure_real_catalogs().await;
    const COUNTS: [usize; 3] = [7, 10, 8];
    let mut results = Vec::with_capacity(runs * 25);

    for run_index in 0..runs {
        let mut rng = SplitMix64::new(derive_run_seed(base_seed, SUITE_SALT, run_index));
        let mut order: Vec<(usize, usize)> =
            COUNTS.iter().enumerate().flat_map(|(cat, &n)| (0..n).map(move |idx| (cat, idx))).collect();
        rng.shuffle(&mut order);

        for (cat, idx) in order {
            let split = task_split(idx, COUNTS[cat]);
            let r = match cat {
                0 => eval_harness_tax_and_cache(idx, split, run_index, &catalog)?,
                1 => eval_hygiene_protection(idx, split, run_index)?,
                _ => eval_wire_auth_and_harbor(idx, split, run_index).await?,
            };
            results.push(r);
        }
    }

    let stats = compute_stats(&results);
    let harness_tax_ratio = mean_metric(&results, "harness_tax_ratio");
    let bridge_only_ratio = mean_metric(&results, "bridge_only_ratio");
    let startup_context_bytes_upgraded =
        mean_metric(&results, "startup_context_bytes_upgraded");
    let prefix_cache_stability = mean_metric(&results, "cache_stable");
    let compact_bridge_byte_reduction = catalog.byte_reduction;

    let gates = vec![
        GateCheck::gte(
            "pass_rate",
            stats.pass_rate,
            0.96,
            "overall Suite E pass rate",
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
            "startup context overhead (1 + startup_tokens / 100k; cli_instructions + catalog amortized over 10x10k session)",
        ),
        GateCheck::gte(
            "prefix_cache_stability",
            prefix_cache_stability,
            1.0,
            "100% byte-identical prompt-cache prefix across depths",
        ),
        GateCheck::gte(
            "compact_bridge_byte_reduction",
            compact_bridge_byte_reduction,
            0.85,
            "3-tool compact bridge catalog byte reduction vs full catalog",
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
    extra_metrics.insert("bridge_only_ratio".to_owned(), bridge_only_ratio);
    extra_metrics.insert(
        "startup_context_bytes_upgraded".to_owned(),
        startup_context_bytes_upgraded,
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
        description: "Startup context overhead and prompt-cache stability, hygiene protection (binary pixels excluded from text tokens), CALLING_THREAD_METHODS pinning and EngineRpc agent refusals, RegistryDoc/WorkspaceDoc round-trip, Code Mode SDK parity and exec flags".to_owned(),
        results,
        stats,
        gates,
        all_gates_passed,
        extra_metrics,
    })
}
