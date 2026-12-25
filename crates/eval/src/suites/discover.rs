//! Suite A: `DiscoverBench` (40 unique tasks: 10 Dev, 14 Val, 16 Test).
//!
//! Strictly evaluates the real `pacific_engine::search_index::SearchIndex` against a legacy
//! `list_chats` baseline across 500 seeded threads, 15 spaces (with multi-worktree repo
//! grouping), 3 devices, FTS5 keyword/phrase/operator escaping, `file:` reverse-index lookups,
//! Amp DSL compound filters, space discovery with real temp-dir repo summaries, and
//! `Pacific-Thread-ID` commit trailer traceability.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use pacific_doc::{MessagePart, MessageRole, MessageStatus, SessionMessageEntry};
use pacific_engine::search_index::{
    SearchIndex, extract_thread_ids_from_commit_message, format_thread_commit_trailer,
};
use pacific_proto::{
    AccessMode, ConversationSourceContext, Device, FailureClass, HarnessId, SandboxLevel, Session,
    SessionStatus, Space, SpaceDiscoveryItem, Thread, ThreadConfig, ThreadIsolation, ToolCall,
};
use tempfile::TempDir;

use crate::harness::{category_pass_rate, estimate_json_bytes, mean_turns};
use crate::stats::{SplitMix64, compute_paired_stats, derive_run_seed};
use crate::types::{ArmOutcome, GateCheck, PairedTaskResult, Split, SuiteEvaluation};

pub const SUITE_ID: &str = "discover";
pub const SUITE_NAME: &str = "DiscoverBench";
const SUITE_SALT: u64 = 0xA101;
const TOTAL_THREADS: usize = 500;
const TOP_K: usize = 5;

/// Execute `DiscoverBench` across `runs` independent seeded repeats.
pub async fn run_suite(runs: usize, base_seed: u64) -> Result<SuiteEvaluation> {
    let runs = runs.max(1);
    let mut results = Vec::with_capacity(runs * 40);

    for run_index in 0..runs {
        let run_seed = derive_run_seed(base_seed, SUITE_SALT, run_index);
        let mut rng = SplitMix64::new(run_seed);
        let corpus = build_corpus(&mut rng)?;
        let mut tasks = build_tasks(&corpus);
        anyhow::ensure!(
            tasks.len() == 40,
            "DiscoverBench must define 40 tasks, got {}",
            tasks.len()
        );
        rng.shuffle(&mut tasks);

        for task in &tasks {
            let (baseline, upgraded) = evaluate_task(&corpus, task);
            results.push(PairedTaskResult {
                suite: SUITE_ID.to_owned(),
                task_id: task.id.clone(),
                category: task.category.to_owned(),
                split: task.split,
                run_index,
                baseline,
                upgraded,
            });
        }
    }

    let stats = compute_paired_stats(&results, derive_run_seed(base_seed, SUITE_SALT, 0xFFFF));
    let mean_upg_turns = mean_turns(&results, true);
    let mean_base_turns = mean_turns(&results, false);

    let mut extra_metrics = BTreeMap::new();
    extra_metrics.insert("mean_turns_upgraded".into(), mean_upg_turns);
    extra_metrics.insert("mean_turns_baseline".into(), mean_base_turns);
    extra_metrics.insert(
        "keyword_fts_pass_rate".into(),
        category_pass_rate(&results, true, "keyword_fts"),
    );
    extra_metrics.insert(
        "file_lookup_pass_rate".into(),
        category_pass_rate(&results, true, "file_lookup"),
    );
    extra_metrics.insert(
        "dsl_filter_pass_rate".into(),
        category_pass_rate(&results, true, "dsl_filter"),
    );
    extra_metrics.insert(
        "space_discovery_pass_rate".into(),
        category_pass_rate(&results, true, "space_discovery"),
    );
    extra_metrics.insert(
        "commit_trailer_pass_rate".into(),
        category_pass_rate(&results, true, "commit_trailer"),
    );

    let gates = vec![
        GateCheck::gte(
            "recall_at_5",
            stats.upgraded_pass_rate,
            0.95,
            "Overall Recall@5 for upgraded SearchIndex discovery",
        ),
        GateCheck::gte(
            "test_split_pass_rate",
            stats.test_split_pass_rate,
            0.95,
            "Held-out Test split Recall@5",
        ),
        GateCheck::lte(
            "mean_turns",
            mean_upg_turns,
            1.5,
            "Mean logical turns per discovery task",
        ),
        GateCheck::gte(
            "token_reduction",
            stats.token_reduction,
            0.70,
            "Token reduction vs legacy full list_chats payload",
        ),
        GateCheck::lt(
            "mcnemar_p_value",
            stats.mcnemar_p_value,
            0.01,
            "Exact two-sided McNemar significance vs legacy baseline",
        ),
        GateCheck::lte(
            "rerun_flip_rate",
            stats.rerun_flip_rate,
            0.02,
            "Ranking/pass-fail instability across seeded reruns",
        ),
    ];
    let all_gates_passed = gates.iter().all(|g| g.passed);

    Ok(SuiteEvaluation {
        suite_id: SUITE_ID.to_owned(),
        suite_name: SUITE_NAME.to_owned(),
        description: "FTS5 keyword/phrase/operator discovery, file: reverse-index lookups, \
                      compound Amp DSL filters, grouped space discovery with repo summaries, \
                      and Pacific-Thread-ID commit trailer traceability across 500 threads."
            .to_owned(),
        results,
        stats,
        gates,
        all_gates_passed,
        extra_metrics,
    })
}

struct ThreadRecord {
    chat: Thread,
    status: String,
    project_name: String,
    repo_id: String,
    child_count: usize,
    entries: Vec<SessionMessageEntry>,
    artifact_titles: Vec<String>,
    extra_touches: Vec<(String, String, Option<String>, DateTime<Utc>)>,
}

struct Corpus {
    index: SearchIndex,
    now: DateTime<Utc>,
    devices: Vec<Device>,
    spaces: Vec<Space>,
    chats: Vec<Thread>,
    sessions: Vec<Session>,
    legacy_chats_bytes: u64,
    legacy_spaces_bytes: u64,
    _temp_dirs: Vec<TempDir>,
    targets: HashMap<String, String>,
    aux_ids: HashMap<String, String>,
    thread_commit_shas: HashMap<String, String>,
}

enum TaskKind {
    SearchThreads {
        query: String,
        include_archived: bool,
        target_id: String,
        /// Optional distractor ID that must NOT be ranked ahead of target or matched.
        must_precede_id: Option<String>,
        /// Optional substring that must NOT appear in any hit's `matched_files`.
        forbid_matched_file: Option<String>,
        /// Naive title substring needle for legacy baseline (if any).
        legacy_title_needle: Option<String>,
    },
    DiscoverSpaces {
        query: Option<String>,
        device_filter: Option<String>,
        include_worktrees: bool,
        has_active_threads: Option<bool>,
        expected_space_id: String,
        min_active: usize,
        min_waiting: usize,
        min_total: usize,
        min_worktrees: usize,
        expected_summary_substr: Option<String>,
    },
    CommitTrailer {
        commit_message: String,
        expected_thread_ids: Vec<String>,
        verify_in_index: bool,
    },
}

struct DiscoverTask {
    id: String,
    category: &'static str,
    split: Split,
    kind: TaskKind,
}

fn evaluate_task(corpus: &Corpus, task: &DiscoverTask) -> (ArmOutcome, ArmOutcome) {
    match &task.kind {
        TaskKind::SearchThreads {
            query,
            include_archived,
            target_id,
            must_precede_id,
            forbid_matched_file,
            legacy_title_needle,
        } => {
            let baseline = eval_legacy_search(
                corpus,
                target_id,
                *include_archived,
                legacy_title_needle.as_deref(),
            );
            let t0 = Instant::now();
            let search_res = corpus.index.search_threads(query, *include_archived, TOP_K);
            let latency_ms = t0.elapsed().as_millis() as u64;

            let upgraded = match search_res {
                Err(err) => ArmOutcome::fail(
                    0.0,
                    1.0,
                    0,
                    latency_ms,
                    FailureClass::Error,
                    format!("search_threads error: {err}"),
                )
                .with_metric("recall_at_5", 0.0),
                Ok(hits) => {
                    let payload_bytes = estimate_json_bytes(&hits);
                    let target_pos = hits.iter().position(|h| h.chat_id == *target_id);
                    let precedence_ok = match (target_pos, must_precede_id.as_deref()) {
                        (Some(tp), Some(other)) => hits
                            .iter()
                            .position(|h| h.chat_id == other)
                            .is_none_or(|op| tp < op),
                        (Some(_), None) => true,
                        (None, _) => false,
                    };
                    let no_collision_ok = forbid_matched_file.as_deref().is_none_or(|bad| {
                        let bad_l = bad.to_ascii_lowercase();
                        !hits.iter().any(|h| {
                            h.matched_files
                                .iter()
                                .any(|f| f.to_ascii_lowercase().ends_with(&bad_l))
                        })
                    });

                    if let Some(pos) = target_pos
                        && precedence_ok
                        && no_collision_ok
                    {
                        ArmOutcome::pass(1.0, 1.0, payload_bytes, latency_ms)
                            .with_metric("recall_at_5", 1.0)
                            .with_metric("rank", (pos + 1) as f64)
                    } else {
                        let mut reasons = Vec::new();
                        if target_pos.is_none() {
                            let got: Vec<&str> = hits.iter().map(|h| h.chat_id.as_str()).collect();
                            reasons.push(format!("target `{target_id}` missing from top-5 {got:?}"));
                        }
                        if !precedence_ok {
                            reasons.push(format!(
                                "write/read ranking inverted vs `{}`",
                                must_precede_id.as_deref().unwrap_or("")
                            ));
                        }
                        if !no_collision_ok {
                            reasons.push(format!(
                                "matched_files collided with `{}`",
                                forbid_matched_file.as_deref().unwrap_or("")
                            ));
                        }
                        ArmOutcome::fail(
                            0.0,
                            1.0,
                            payload_bytes,
                            latency_ms,
                            FailureClass::Verify,
                            reasons.join("; "),
                        )
                        .with_metric("recall_at_5", 0.0)
                    }
                }
            };
            (baseline, upgraded)
        }
        TaskKind::DiscoverSpaces {
            query,
            device_filter,
            include_worktrees,
            has_active_threads,
            expected_space_id,
            min_active,
            min_waiting,
            min_total,
            min_worktrees,
            expected_summary_substr,
        } => {
            let requires_grouping_or_counts = *min_active > 0
                || *min_waiting > 0
                || *has_active_threads == Some(true)
                || *has_active_threads == Some(false)
                || (!*include_worktrees && *min_worktrees > 0);
            let baseline = eval_legacy_spaces(
                corpus,
                expected_space_id,
                query.as_deref(),
                device_filter.as_deref(),
                expected_summary_substr.as_deref(),
                requires_grouping_or_counts,
            );
            let t0 = Instant::now();
            let items: Vec<SpaceDiscoveryItem> = corpus.index.discover_spaces(
                &corpus.spaces,
                &corpus.devices,
                &corpus.chats,
                &corpus.sessions,
                query.as_deref(),
                device_filter.as_deref(),
                *include_worktrees,
                *has_active_threads,
            );
            let latency_ms = t0.elapsed().as_millis() as u64;
            let top: Vec<SpaceDiscoveryItem> = items.into_iter().take(TOP_K).collect();
            let payload_bytes = estimate_json_bytes(&top);

            let matched = top.iter().find(|it| it.id == *expected_space_id);
            let upgraded = if let Some(item) = matched {
                let counts_ok = item.active_thread_count >= *min_active
                    && item.waiting_thread_count >= *min_waiting
                    && item.total_thread_count >= *min_total
                    && item.worktrees.len() >= *min_worktrees;
                let summary_ok = expected_summary_substr.as_deref().is_none_or(|want| {
                    item.repo_summary
                        .as_deref()
                        .is_some_and(|s| s.to_ascii_lowercase().contains(&want.to_ascii_lowercase()))
                });
                if counts_ok && summary_ok {
                    ArmOutcome::pass(1.0, 1.0, payload_bytes, latency_ms)
                        .with_metric("recall_at_5", 1.0)
                } else {
                    ArmOutcome::fail(
                        0.0,
                        1.0,
                        payload_bytes,
                        latency_ms,
                        FailureClass::Verify,
                        format!(
                            "space `{}` matched but failed assertions (active={}, waiting={}, total={}, worktrees={}, summary={:?})",
                            item.id,
                            item.active_thread_count,
                            item.waiting_thread_count,
                            item.total_thread_count,
                            item.worktrees.len(),
                            item.repo_summary
                        ),
                    )
                    .with_metric("recall_at_5", 0.0)
                }
            } else {
                let got: Vec<&str> = top.iter().map(|i| i.id.as_str()).collect();
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    payload_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!("expected space `{expected_space_id}` missing from top-5 {got:?}"),
                )
                .with_metric("recall_at_5", 0.0)
            };
            (baseline, upgraded)
        }
        TaskKind::CommitTrailer {
            commit_message,
            expected_thread_ids,
            verify_in_index,
        } => {
            // Legacy list_chats has no trailer extractor and dumps all chat rows.
            let baseline = ArmOutcome::fail(
                0.0,
                4.0,
                corpus.legacy_chats_bytes,
                1,
                FailureClass::Reason,
                "legacy list_chats cannot parse Pacific-Thread-ID commit trailers",
            )
            .with_metric("recall_at_5", 0.0);

            let t0 = Instant::now();
            let extracted = extract_thread_ids_from_commit_message(commit_message);
            let mut payload_bytes = estimate_json_bytes(&extracted);

            let expected_set: HashSet<&str> =
                expected_thread_ids.iter().map(String::as_str).collect();
            let extracted_set: HashSet<&str> = extracted.iter().map(String::as_str).collect();
            let exact_ids = expected_set == extracted_set && extracted.len() == expected_thread_ids.len();

            let mut index_ok = true;
            let mut missing_from_index = Vec::new();
            if *verify_in_index && exact_ids {
                for tid in &extracted {
                    let present = corpus.chats.iter().any(|c| c.id == *tid);
                    if !present {
                        index_ok = false;
                        missing_from_index.push(tid.clone());
                    }
                    if let Some(sha) = corpus.thread_commit_shas.get(tid) {
                        let hits = corpus
                            .index
                            .search_threads(&format!("commit:{sha}"), true, TOP_K)
                            .unwrap_or_default();
                        payload_bytes += estimate_json_bytes(&hits);
                        if !hits.iter().any(|h| h.chat_id == *tid) {
                            index_ok = false;
                            missing_from_index.push(format!("{tid}(not in top-{TOP_K} for commit:{sha})"));
                        }
                    } else {
                        index_ok = false;
                        missing_from_index.push(format!("{tid}(missing seeded commit sha)"));
                    }
                }
            }
            let latency_ms = t0.elapsed().as_millis() as u64;

            let upgraded = if exact_ids && index_ok {
                ArmOutcome::pass(1.0, 1.0, payload_bytes, latency_ms)
                    .with_metric("recall_at_5", 1.0)
            } else {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    payload_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!(
                        "trailer mismatch: expected={expected_thread_ids:?} extracted={extracted:?} missing={missing_from_index:?}"
                    ),
                )
                .with_metric("recall_at_5", 0.0)
            };
            (baseline, upgraded)
        }
    }
}

fn eval_legacy_search(
    corpus: &Corpus,
    target_id: &str,
    include_archived: bool,
    title_needle: Option<&str>,
) -> ArmOutcome {
    let mut ranked: Vec<&Thread> = corpus
        .chats
        .iter()
        .filter(|c| include_archived || !c.archived)
        .filter(|c| match title_needle {
            Some(needle) => c
                .title
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains(&needle.to_ascii_lowercase())),
            None => true,
        })
        .collect();
    ranked.sort_by_key(|c| std::cmp::Reverse(c.last_message_at));

    let pos = ranked.iter().position(|c| c.id == target_id);
    if let Some(idx) = pos
        && idx < TOP_K
    {
        ArmOutcome::pass(1.0, 1.0, corpus.legacy_chats_bytes, 1)
            .with_metric("recall_at_5", 1.0)
    } else {
        let scan_turns = match pos {
            Some(idx) => ((idx / TOP_K) + 1).clamp(2, 10) as f64,
            None => 8.0,
        };
        ArmOutcome::fail(
            0.0,
            scan_turns,
            corpus.legacy_chats_bytes,
            1,
            FailureClass::Reason,
            "target outside legacy list_chats naive top-5",
        )
        .with_metric("recall_at_5", 0.0)
    }
}

fn eval_legacy_spaces(
    corpus: &Corpus,
    expected_space_id: &str,
    query: Option<&str>,
    device_filter: Option<&str>,
    expected_summary_substr: Option<&str>,
    requires_grouping_or_counts: bool,
) -> ArmOutcome {
    // Legacy client receives raw ungrouped spaces list with no repo summaries or live counts.
    if expected_summary_substr.is_some() {
        return ArmOutcome::fail(
            0.0,
            4.0,
            corpus.legacy_spaces_bytes,
            1,
            FailureClass::Reason,
            "legacy spaces listing has no README/Cargo/package.json summary extraction",
        )
        .with_metric("recall_at_5", 0.0);
    }
    let filtered: Vec<&Space> = corpus
        .spaces
        .iter()
        .filter(|s| {
            query.is_none_or(|q| {
                let ql = q.to_ascii_lowercase();
                s.display_name().to_ascii_lowercase().contains(&ql)
                    || s.path.to_ascii_lowercase().contains(&ql)
            })
        })
        .filter(|s| {
            device_filter.is_none_or(|df| {
                let dl = df.to_ascii_lowercase();
                s.device_id.to_ascii_lowercase().contains(&dl)
                    || corpus
                        .devices
                        .iter()
                        .find(|d| d.id == s.device_id)
                        .is_some_and(|d| d.name.to_ascii_lowercase().contains(&dl))
            })
        })
        .take(TOP_K)
        .collect();
    if filtered.iter().any(|s| s.id == expected_space_id) && !requires_grouping_or_counts {
        ArmOutcome::pass(1.0, 1.0, corpus.legacy_spaces_bytes, 1)
            .with_metric("recall_at_5", 1.0)
    } else if filtered.iter().any(|s| s.id == expected_space_id) {
        ArmOutcome::fail(
            0.0,
            3.0,
            corpus.legacy_spaces_bytes,
            1,
            FailureClass::Reason,
            "legacy spaces listing lacks repo grouping and live active/waiting counts",
        )
        .with_metric("recall_at_5", 0.0)
    } else {
        ArmOutcome::fail(
            0.0,
            5.0,
            corpus.legacy_spaces_bytes,
            1,
            FailureClass::Reason,
            "expected space outside legacy naive top-5",
        )
        .with_metric("recall_at_5", 0.0)
    }
}

fn build_corpus(rng: &mut SplitMix64) -> Result<Corpus> {
    // Anchor on current UTC rounded to whole seconds so relative `after:`/`before:` stay exact.
    let raw_now = Utc::now();
    let now = DateTime::<Utc>::from_timestamp(raw_now.timestamp(), 0).unwrap_or(raw_now);

    let devices = vec![
        Device {
            id: "dev-macbook".into(),
            name: "MacBook Pro".into(),
            platform: "macos".into(),
            last_seen_at: Some(now),
            created_at: Some(now - Duration::days(120)),
            version: Some("0.9.0".into()),
            cursor_sdk_version: None,
            capabilities: vec!["search".into()],
        },
        Device {
            id: "dev-studio".into(),
            name: "Mac Studio".into(),
            platform: "macos".into(),
            last_seen_at: Some(now - Duration::minutes(2)),
            created_at: Some(now - Duration::days(200)),
            version: Some("0.9.0".into()),
            cursor_sdk_version: None,
            capabilities: vec!["search".into()],
        },
        Device {
            id: "dev-linux".into(),
            name: "Linux Buildbox".into(),
            platform: "linux".into(),
            last_seen_at: Some(now - Duration::minutes(5)),
            created_at: Some(now - Duration::days(90)),
            version: Some("0.9.0".into()),
            cursor_sdk_version: None,
            capabilities: vec!["search".into()],
        },
    ];

    // Real temporary directories for repo summary extraction tasks.
    let dir_telemetry = tempfile::tempdir()?;
    std::fs::write(
        dir_telemetry.path().join("README.md"),
        "# Telemetry Core\n\n[![CI](https://example.com/ci.svg)](https://example.com)\n\n\
         Local-first telemetry pipeline with structured ring buffers. Additional details omitted.\n",
    )?;

    let dir_ast = tempfile::tempdir()?;
    std::fs::write(
        dir_ast.path().join("Cargo.toml"),
        "[package]\nname = \"ast-index\"\nversion = \"0.2.0\"\n\
         description = \"Incremental AST index engine for polyglot workspaces.\"\n",
    )?;

    let dir_dag = tempfile::tempdir()?;
    std::fs::write(
        dir_dag.path().join("package.json"),
        r#"{"name":"dag-ui","version":"1.0.0","description":"Real-time DAG visualizer built with canvas tiles."}"#,
    )?;

    let dir_py = tempfile::tempdir()?;
    std::fs::write(
        dir_py.path().join("pyproject.toml"),
        "[project]\nname = \"eval-py\"\ndescription = \"Batch evaluator for offline model calibration.\"\n",
    )?;

    // 15 spaces across 10 repositories (5 repos have main + worktree clone sharing repository_id).
    let spaces = vec![
        make_space("sp-pacific", "dev-macbook", &dir_telemetry.path().to_string_lossy(), "pacific", Some("github.com/acme/pacific"), Some("acme/pacific"), now - Duration::days(100)),
        make_space("sp-pacific-wt", "dev-macbook", &format!("{}-wt", dir_telemetry.path().to_string_lossy()), "pacific-wt", Some("github.com/acme/pacific"), Some("acme/pacific"), now - Duration::days(15)),
        make_space("sp-auth", "dev-studio", "/work/auth-core", "auth-core", Some("github.com/acme/auth-core"), Some("acme/auth-core"), now - Duration::days(90)),
        make_space("sp-auth-wt", "dev-studio", "/work/auth-core-wt-oauth", "auth-core-wt", Some("github.com/acme/auth-core"), Some("acme/auth-core"), now - Duration::days(12)),
        make_space("sp-billing", "dev-linux", "/work/billing-api", "billing-api", Some("github.com/acme/billing-api"), Some("acme/billing-api"), now - Duration::days(80)),
        make_space("sp-billing-wt", "dev-linux", "/work/billing-api-wt-v2", "billing-api-wt", Some("github.com/acme/billing-api"), Some("acme/billing-api"), now - Duration::days(10)),
        make_space("sp-ast", "dev-macbook", &dir_ast.path().to_string_lossy(), "ast-index", Some("github.com/acme/ast-index"), Some("acme/ast-index"), now - Duration::days(70)),
        make_space("sp-ast-wt", "dev-linux", &format!("{}-wt", dir_ast.path().to_string_lossy()), "ast-index-wt", Some("github.com/acme/ast-index"), Some("acme/ast-index"), now - Duration::days(8)),
        make_space("sp-dag", "dev-studio", &dir_dag.path().to_string_lossy(), "dag-ui", Some("github.com/acme/dag-ui"), Some("acme/dag-ui"), now - Duration::days(60)),
        make_space("sp-dag-wt", "dev-macbook", &format!("{}-wt", dir_dag.path().to_string_lossy()), "dag-ui-wt", Some("github.com/acme/dag-ui"), Some("acme/dag-ui"), now - Duration::days(5)),
        make_space("sp-py", "dev-linux", &dir_py.path().to_string_lossy(), "eval-py", Some("github.com/acme/eval-py"), Some("acme/eval-py"), now - Duration::days(50)),
        make_space("sp-gateway", "dev-macbook", "/work/edge-gateway", "edge-gateway", Some("github.com/acme/edge-gateway"), Some("acme/edge-gateway"), now - Duration::days(45)),
        make_space("sp-storage", "dev-linux", "/work/wal-storage", "wal-storage", Some("github.com/acme/wal-storage"), Some("acme/wal-storage"), now - Duration::days(40)),
        make_space("sp-scheduler", "dev-studio", "/work/cron-scheduler", "cron-scheduler", Some("github.com/acme/cron-scheduler"), Some("acme/cron-scheduler"), now - Duration::days(35)),
        make_space("sp-docs", "dev-macbook", "/work/handbook", "handbook", Some("github.com/acme/handbook"), Some("acme/handbook"), now - Duration::days(30)),
    ];

    let mut records: Vec<ThreadRecord> = Vec::with_capacity(TOTAL_THREADS);
    let mut targets: HashMap<String, String> = HashMap::new();
    let mut aux_ids: HashMap<String, String> = HashMap::new();
    let mut thread_commit_shas: HashMap<String, String> = HashMap::new();

    // Small helper to jitter distractor timestamps safely without breaking time-window targets.
    let jitter_secs = |rng: &mut SplitMix64, span: i64| -> i64 {
        (rng.next_usize((span * 2 + 1) as usize) as i64) - span
    };

    // --- 8 dedicated keyword/FTS5 target threads ---
    let kw_specs: &[(&str, &str, &str, &str, i64)] = &[
        ("kw_oauth", "Session renewal bug", "Replaced mutex path around OAuth2::refresh_token rotation so concurrent refresh calls stay atomic.", "sp-auth", 22),
        ("kw_rwlock", "Lock contention audit", "Switched hot metadata table to tokio::sync::RwLock read guards to remove writer starvation.", "sp-pacific", 25),
        ("kw_backoff", "Retry tuning pass", "Added exponential backoff jitter capped at 30 seconds for flaky peer relays.", "sp-gateway", 18),
        ("kw_operator", "Crash triage notes", "Marked the state machine as deadlock NOT recoverable when the lease table wraps around.", "sp-storage", 30),
        ("kw_blake3", "Webhook signature update", "Migrated webhook digest verification to BLAKE3-keyed-HMAC with constant-time compare.", "sp-billing", 28),
        ("kw_crdt", "Sync engine review", "Benchmarked CRDT LoroDoc compaction on 10k-entry transcripts under low memory.", "sp-pacific", 16),
        ("kw_sqlite", "Disk lock fix", "Configured sqlite busy_timeout WAL checkpointing to eliminate SQLITE_BUSY spikes.", "sp-storage", 14),
        ("kw_ringbuf", "Audio transport rewrite", "Prototyped a zero-copy ring buffer using lock-free atomic head/tail cursors.", "sp-dag", 20),
    ];
    for &(key, title, body, sp, days_ago) in kw_specs {
        let id = format!("tgt-{key}");
        let ts = now - Duration::days(days_ago) + Duration::seconds(jitter_secs(rng, 1800));
        let sp_obj = spaces.iter().find(|s| s.id == sp).unwrap();
        let chat = make_chat(
            &id,
            title,
            &sp_obj.device_id,
            sp,
            &sp_obj.path,
            HarnessId::ClaudeCode,
            "claude-sonnet-4",
            "main",
            ts,
            None,
            None,
            0,
            None,
            vec!["eng".into()],
            false,
            None,
        );
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: sp_obj.display_name().into(),
            repo_id: sp_obj.repository_id.clone().unwrap_or_default(),
            child_count: 0,
            entries: vec![text_entry(&format!("{id}-m1"), MessageRole::Assistant, body, ts.timestamp_millis(), &sp_obj.device_id)],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        targets.insert(key.into(), id);
    }

    // --- 10 file: reverse-index target threads (+ explicit read-only & collision distractors) ---
    let file_targets: &[(&str, &str, &str, &str, ToolCall, i64)] = &[
        (
            "file_auth_write",
            "Fix token parser",
            "sp-auth",
            "completed",
            ToolCall::EditFile {
                path: "/work/auth-core/src/auth.rs".into(),
                old_string: Some("old".into()),
                new_string: Some("new".into()),
            },
            19,
        ),
        (
            "file_tls",
            "Rotate root certs",
            "sp-gateway",
            "completed",
            ToolCall::WriteFile {
                path: "crates/net/src/tls.rs".into(),
                content: Some("tls".into()),
            },
            24,
        ),
        (
            "file_delegation_guard",
            "Tighten hop limit",
            "sp-pacific",
            "completed",
            ToolCall::EditFile {
                path: "crates/engine/src/delegation_guard.rs".into(),
                old_string: None,
                new_string: None,
            },
            21,
        ),
        (
            "file_wal_write",
            "Add segment merge",
            "sp-storage",
            "completed",
            ToolCall::WriteFile {
                path: "crates/storage/src/wal_compactor.rs".into(),
                content: Some("wal".into()),
            },
            27,
        ),
        (
            "file_cron",
            "Handle DST shift",
            "sp-scheduler",
            "completed",
            ToolCall::EditFile {
                path: "src/scheduler/cron.rs".into(),
                old_string: None,
                new_string: None,
            },
            15,
        ),
        (
            "file_frame_codec",
            "Patch frame framing",
            "sp-gateway",
            "completed",
            ToolCall::ApplyPatch {
                path: Some("crates/rpc/src/frame_codec.rs".into()),
            },
            17,
        ),
        (
            "file_config_ts",
            "Validate env keys",
            "sp-dag",
            "completed",
            ToolCall::EditFile {
                path: "src/config.ts".into(),
                old_string: None,
                new_string: None,
            },
            23,
        ),
        (
            "file_token_bucket",
            "Burst cap update",
            "sp-gateway",
            "completed",
            ToolCall::EditFile {
                path: "crates/limit/src/token_bucket.rs".into(),
                old_string: None,
                new_string: None,
            },
            26,
        ),
        (
            "file_pool_rs",
            "Shrink idle pool",
            "sp-storage",
            "completed",
            ToolCall::WriteFile {
                path: "crates/engine/src/pool.rs".into(),
                content: Some("pool".into()),
            },
            29,
        ),
        (
            "file_billing_calc",
            "Tax rounding fix",
            "sp-billing",
            "completed",
            ToolCall::EditFile {
                path: "src/tax/calculator.rs".into(),
                old_string: None,
                new_string: None,
            },
            13,
        ),
    ];

    for &(key, title, sp, status, ref call, days_ago) in file_targets {
        let id = format!("tgt-{key}");
        let ts = now - Duration::days(days_ago) + Duration::seconds(jitter_secs(rng, 1800));
        let sp_obj = spaces.iter().find(|s| s.id == sp).unwrap();
        let chat = make_chat(
            &id,
            title,
            &sp_obj.device_id,
            sp,
            &sp_obj.path,
            HarnessId::Codex,
            "gpt-5",
            "main",
            ts,
            None,
            None,
            0,
            None,
            vec!["files".into()],
            false,
            None,
        );
        records.push(ThreadRecord {
            chat,
            status: status.into(),
            project_name: sp_obj.display_name().into(),
            repo_id: sp_obj.repository_id.clone().unwrap_or_default(),
            child_count: 0,
            entries: vec![tool_entry(&format!("{id}-t1"), call.clone(), Some("ok"), false, ts.timestamp_millis(), &sp_obj.device_id)],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        targets.insert(key.into(), id);
    }

    // Add explicit newer read-only distractors and near-miss filename distractors (`auth2.rs`, `config.test.ts`, `pool_metrics.rs`).
    let file_distractors: &[(&str, &str, &str, ToolCall, i64)] = &[
        ("dist_auth_read", "Audit auth module", "sp-auth", ToolCall::ReadFile { path: "src/auth.rs".into() }, 2),
        ("dist_auth2", "Prototype v2 auth", "sp-auth", ToolCall::WriteFile { path: "src/auth2.rs".into(), content: None }, 1),
        ("dist_wal_read", "Inspect compactor", "sp-storage", ToolCall::ReadFile { path: "crates/storage/src/wal_compactor.rs".into() }, 3),
        ("dist_config_test", "Add config specs", "sp-dag", ToolCall::WriteFile { path: "src/config.test.ts".into(), content: None }, 2),
        ("dist_pool_metrics", "Emit pool gauges", "sp-storage", ToolCall::WriteFile { path: "crates/engine/src/pool_metrics.rs".into(), content: None }, 2),
        ("dist_bucket_read", "Read limiter", "sp-gateway", ToolCall::ReadFile { path: "crates/limit/src/token_bucket.rs".into() }, 1),
    ];
    for &(key, title, sp, ref call, days_ago) in file_distractors {
        let id = format!("dist-{key}");
        let ts = now - Duration::days(days_ago);
        let sp_obj = spaces.iter().find(|s| s.id == sp).unwrap();
        let chat = make_chat(
            &id,
            title,
            &sp_obj.device_id,
            sp,
            &sp_obj.path,
            HarnessId::Opencode,
            "claude-sonnet-4",
            "main",
            ts,
            None,
            None,
            0,
            None,
            vec!["audit".into()],
            false,
            None,
        );
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: sp_obj.display_name().into(),
            repo_id: sp_obj.repository_id.clone().unwrap_or_default(),
            child_count: 0,
            entries: vec![tool_entry(&format!("{id}-t1"), call.clone(), Some("ok"), false, ts.timestamp_millis(), &sp_obj.device_id)],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        aux_ids.insert(key.into(), id);
    }

    // --- 10 dedicated Amp DSL target threads ---
    // 1. project + phrase
    {
        let id = "tgt-dsl_project".to_owned();
        let ts = now - Duration::days(33);
        let chat = make_chat(&id, "Webhook retry bug", "dev-linux", "sp-billing", "/work/billing-api", HarnessId::ClaudeCode, "claude-opus-4", "main", ts, None, None, 0, None, vec!["billing".into()], false, None);
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: "billing-api".into(),
            repo_id: "github.com/acme/billing-api".into(),
            child_count: 0,
            entries: vec![text_entry("m-dsl1", MessageRole::Assistant, "Deduplicated the invoice webhook delivery queue using idempotency keys.", ts.timestamp_millis(), "dev-linux")],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        targets.insert("dsl_project".into(), id);
    }
    // 2. repo + harness
    {
        let id = "tgt-dsl_repo_harness".to_owned();
        let ts = now - Duration::days(31);
        let chat = make_chat(&id, "Keystore rotation helper", "dev-studio", "sp-auth", "/work/auth-core", HarnessId::Codex, "gpt-5", "feat/jwks", ts, None, None, 0, None, vec!["auth".into()], false, None);
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: "auth-core".into(),
            repo_id: "github.com/acme/auth-core".into(),
            child_count: 0,
            entries: vec![text_entry("m-dsl2", MessageRole::Assistant, "Added JWKS overlap window during automated keystore rotation.", ts.timestamp_millis(), "dev-studio")],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        targets.insert("dsl_repo_harness".into(), id);
    }
    // 3. device + status
    {
        let id = "tgt-dsl_device_status".to_owned();
        let ts = now - Duration::days(11);
        let chat = make_chat(&id, "Shader compile panic", "dev-studio", "sp-dag", &dir_dag.path().to_string_lossy(), HarnessId::Antigravity, "gemini-2.5-pro", "fix/metal", ts, None, None, 0, None, vec!["gpu".into()], false, None);
        records.push(ThreadRecord {
            chat,
            status: "errored".into(),
            project_name: "dag-ui".into(),
            repo_id: "github.com/acme/dag-ui".into(),
            child_count: 0,
            entries: vec![text_entry("m-dsl3", MessageRole::Assistant, "Metal pipeline aborted on missing uniform binding.", ts.timestamp_millis(), "dev-studio")],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        targets.insert("dsl_device_status".into(), id);
    }
    // 4. model + label
    {
        let id = "tgt-dsl_model_label".to_owned();
        let ts = now - Duration::days(12);
        let chat = make_chat(&id, "CSP header audit", "dev-macbook", "sp-gateway", "/work/edge-gateway", HarnessId::Antigravity, "gemini-2.5-pro", "sec/csp", ts, None, None, 0, None, vec!["security".into(), "urgent".into()], false, None);
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: "edge-gateway".into(),
            repo_id: "github.com/acme/edge-gateway".into(),
            child_count: 0,
            entries: vec![text_entry("m-dsl4", MessageRole::Assistant, "Tightened Content-Security-Policy to drop unsafe-eval.", ts.timestamp_millis(), "dev-macbook")],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        targets.insert("dsl_model_label".into(), id);
    }
    // 5. branch
    {
        let id = "tgt-dsl_branch".to_owned();
        let ts = now - Duration::days(20);
        let chat = make_chat(&id, "Fix lock ordering", "dev-macbook", "sp-pacific", &dir_telemetry.path().to_string_lossy(), HarnessId::ClaudeCode, "claude-opus-4", "feat/rwlock-deadlock", ts, None, None, 0, None, vec!["bug".into()], false, None);
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: "pacific".into(),
            repo_id: "github.com/acme/pacific".into(),
            child_count: 0,
            entries: vec![text_entry("m-dsl5", MessageRole::Assistant, "Acquired write locks in canonical order to eliminate cycle.", ts.timestamp_millis(), "dev-macbook")],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        targets.insert("dsl_branch".into(), id);
    }
    // 6. commit
    {
        let id = "tgt-dsl_commit".to_owned();
        let ts = now - Duration::days(17);
        let src = ConversationSourceContext {
            checkout_id: "chk-commit-1".into(),
            repo_root: "/work/wal-storage".into(),
            cwd: "/work/wal-storage".into(),
            branch: "fix/crc".into(),
            head_sha: Some("9f4c2a1b8e7d6c5a4b3c2d1e0f9a8b7c6d5e4f3a".into()),
            observed_at: ts,
        };
        let chat = make_chat(&id, "Checksum verification", "dev-linux", "sp-storage", "/work/wal-storage", HarnessId::Codex, "gpt-5", "fix/crc", ts, None, None, 0, None, vec!["storage".into()], false, Some(src));
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: "wal-storage".into(),
            repo_id: "github.com/acme/wal-storage".into(),
            child_count: 0,
            entries: vec![text_entry("m-dsl6", MessageRole::Assistant, "Verified CRC32C trailer on WAL replay commit 9f4c2a1b.", ts.timestamp_millis(), "dev-linux")],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        targets.insert("dsl_commit".into(), id);
    }
    // 7. pr
    {
        let id = "tgt-dsl_pr".to_owned();
        let ts = now - Duration::days(16);
        let chat = make_chat(&id, "Landing PR #418 batcher", "dev-macbook", "sp-pacific", &dir_telemetry.path().to_string_lossy(), HarnessId::ClaudeCode, "claude-opus-4", "feat/batcher", ts, None, None, 0, None, vec!["perf".into()], false, None);
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: "pacific".into(),
            repo_id: "github.com/acme/pacific".into(),
            child_count: 0,
            entries: vec![text_entry("m-dsl7", MessageRole::Assistant, "Merged PR #418 adding adaptive event coalescing.", ts.timestamp_millis(), "dev-macbook")],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        targets.insert("dsl_pr".into(), id);
    }
    // 8 & 9. Multi-depth tree (root depth 0 -> child depth 1 -> grandchild depth 2 -> great-grandchild depth 3)
    let tree_root_id = "tgt-tree-root".to_owned();
    let tree_c1_id = "tgt-dsl_parent_depth".to_owned();
    let tree_c2_id = "tgt-tree-d2".to_owned();
    let tree_c3_id = "tgt-dsl_tree_d3".to_owned();
    {
        let ts0 = now - Duration::days(9);
        let root = make_chat(&tree_root_id, "Orchestrator wave root", "dev-macbook", "sp-pacific", &dir_telemetry.path().to_string_lossy(), HarnessId::ClaudeCode, "claude-opus-4", "feat/tree", ts0, None, Some(tree_root_id.clone()), 0, None, vec!["orchestrator".into()], false, None);
        let c1 = make_chat(&tree_c1_id, "Perf profiler child", "dev-macbook", "sp-pacific", &dir_telemetry.path().to_string_lossy(), HarnessId::Codex, "gpt-5", "feat/tree-1", ts0 + Duration::minutes(5), Some(tree_root_id.clone()), Some(tree_root_id.clone()), 1, Some("1".into()), vec!["perf".into()], false, None);
        let c2 = make_chat(&tree_c2_id, "Benchmark worker", "dev-macbook", "sp-pacific", &dir_telemetry.path().to_string_lossy(), HarnessId::Opencode, "claude-sonnet-4", "feat/tree-2", ts0 + Duration::minutes(10), Some(tree_c1_id.clone()), Some(tree_root_id.clone()), 2, Some("1.1".into()), vec!["bench".into()], false, None);
        let c3 = make_chat(&tree_c3_id, "Leaf flamegraph verifier", "dev-macbook", "sp-pacific", &dir_telemetry.path().to_string_lossy(), HarnessId::Antigravity, "gemini-2.5-pro", "feat/tree-3", ts0 + Duration::minutes(15), Some(tree_c2_id.clone()), Some(tree_root_id.clone()), 3, Some("1.1.1".into()), vec!["verify".into()], false, None);
        for (c, msg, cc, extra) in [
            (root, "Coordinating performance wave across subagents.", 1, vec![]),
            (c1, "Profiling search index latency on large corpora.", 1, vec![]),
            (c2, "Running 500-thread recall harness.", 1, vec![]),
            (
                c3,
                "Verified leaf flamegraph hotspots for commit deadbee6666.",
                0,
                vec![(
                    "src/flamegraph_verify.rs".to_owned(),
                    "edit".to_owned(),
                    Some("deadbee6666".to_owned()),
                    ts0 + Duration::minutes(15),
                )],
            ),
        ] {
            let cid = c.id.clone();
            let cdev = c.device_id.clone();
            records.push(ThreadRecord {
                chat: c,
                status: "completed".into(),
                project_name: "pacific".into(),
                repo_id: "github.com/acme/pacific".into(),
                child_count: cc,
                entries: vec![text_entry(&format!("{cid}-m"), MessageRole::Assistant, msg, ts0.timestamp_millis(), &cdev)],
                artifact_titles: vec![],
                extra_touches: extra,
            });
        }
        aux_ids.insert("tree_root".into(), tree_root_id);
        targets.insert("dsl_parent_depth".into(), tree_c1_id);
        targets.insert("dsl_tree_d3".into(), tree_c3_id.clone());
        thread_commit_shas.insert(tree_c3_id, "deadbee6666".into());
    }
    // 10. after + before + archived:true
    {
        let id = "tgt-dsl_archived_window".to_owned();
        let ts = now - Duration::days(45);
        let chat = make_chat(&id, "Legacy SSO retirement", "dev-studio", "sp-auth", "/work/auth-core", HarnessId::ClaudeCode, "claude-sonnet-4", "chore/retire-sso", ts, None, None, 0, None, vec!["legacy".into()], true, None);
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: "auth-core".into(),
            repo_id: "github.com/acme/auth-core".into(),
            child_count: 0,
            entries: vec![text_entry("m-dsl10", MessageRole::Assistant, "Archived SAML bridge retirement plan after cutover.", ts.timestamp_millis(), "dev-studio")],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        targets.insert("dsl_archived_window".into(), id);
    }

    // --- 5 dedicated commit-trailer threads ---
    let trailer_ids: &[(&str, &str, &str)] = &[
        ("tr_single", "sp-pacific", "deadbee1111"),
        ("tr_case", "sp-auth", "deadbee2222"),
        ("tr_multi_a", "sp-billing", "deadbee3333"),
        ("tr_multi_b", "sp-billing", "deadbee4444"),
        ("tr_multiline", "sp-storage", "deadbee5555"),
    ];
    for &(key, sp, sha) in trailer_ids {
        let id = format!("tgt-{key}");
        let ts = now - Duration::days(21);
        let sp_obj = spaces.iter().find(|s| s.id == sp).unwrap();
        let repo_id = sp_obj.repository_id.clone().unwrap_or_default();
        let chat = make_chat(
            &id,
            &format!("Commit traceability {key}"),
            &sp_obj.device_id,
            sp,
            &sp_obj.path,
            HarnessId::ClaudeCode,
            "claude-sonnet-4",
            "main",
            ts,
            None,
            None,
            0,
            None,
            vec!["trace".into()],
            false,
            None,
        );
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: sp_obj.display_name().into(),
            repo_id: repo_id.clone(),
            child_count: 0,
            entries: vec![text_entry(
                &format!("{id}-m"),
                MessageRole::Assistant,
                &format!("Committed change as commit {sha}."),
                ts.timestamp_millis(),
                &sp_obj.device_id,
            )],
            artifact_titles: vec![],
            extra_touches: vec![(format!("src/{key}.rs"), "edit".into(), Some(sha.into()), ts)],
        });
        thread_commit_shas.insert(id.clone(), sha.into());
        targets.insert(key.into(), id);
    }

    // Guarantee at least one seeded thread in `sp-ast` so `A-sp-05` always has `total_thread_count >= 1`,
    // and one in `sp-pacific-wt` so cross-clone session aggregation never falls back to an empty ID.
    {
        let id = "aux-sp-ast-seed".to_owned();
        let ts = now - Duration::days(10);
        let sp_obj = spaces.iter().find(|s| s.id == "sp-ast").unwrap();
        let chat = make_chat(
            &id,
            "AST symbol table compaction",
            &sp_obj.device_id,
            "sp-ast",
            &sp_obj.path,
            HarnessId::Codex,
            "gpt-5",
            "feat/symbols",
            ts,
            None,
            None,
            0,
            None,
            vec!["ast".into()],
            false,
            None,
        );
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: sp_obj.display_name().into(),
            repo_id: sp_obj.repository_id.clone().unwrap_or_default(),
            child_count: 0,
            entries: vec![text_entry(
                &format!("{id}-m1"),
                MessageRole::Assistant,
                "Compacted incremental AST symbol tables for polyglot workspaces.",
                ts.timestamp_millis(),
                &sp_obj.device_id,
            )],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
    }
    {
        let id = "aux-sp-pacific-wt-seed".to_owned();
        let ts = now - Duration::days(9);
        let sp_obj = spaces.iter().find(|s| s.id == "sp-pacific-wt").unwrap();
        let chat = make_chat(
            &id,
            "Pacific worktree clone session",
            &sp_obj.device_id,
            "sp-pacific-wt",
            &sp_obj.path,
            HarnessId::ClaudeCode,
            "claude-sonnet-4",
            "feat/wt-eval",
            ts,
            None,
            None,
            0,
            None,
            vec!["worktree".into()],
            false,
            None,
        );
        records.push(ThreadRecord {
            chat,
            status: "completed".into(),
            project_name: sp_obj.display_name().into(),
            repo_id: sp_obj.repository_id.clone().unwrap_or_default(),
            child_count: 0,
            entries: vec![text_entry(
                &format!("{id}-m1"),
                MessageRole::Assistant,
                "Active worktree clone session for cross-clone space discovery aggregation.",
                ts.timestamp_millis(),
                &sp_obj.device_id,
            )],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
    }

    // --- Fill remaining slots up to 500 threads with realistic distractors ---
    let harnesses = [
        HarnessId::ClaudeCode,
        HarnessId::Codex,
        HarnessId::Antigravity,
        HarnessId::Opencode,
    ];
    let models = [
        "claude-opus-4",
        "claude-sonnet-4",
        "gpt-5",
        "gemini-2.5-pro",
        "o3-mini",
    ];
    let labels_pool = ["backend", "frontend", "refactor", "docs", "ci", "infra", "cleanup", "triage"];
    let statuses = ["completed", "idle", "working", "waiting"];
    let filler_topics = [
        "auth flow refresh discussion and session caching",
        "rate limit retry budget review for API workers",
        "database migration rollback checklist and schema diff",
        "tokio task shutdown timeout tuning and lock tracing",
        "billing invoice export formatting and CSV escaping",
        "cache invalidation race condition during deploy",
        "router middleware latency profiling notes",
        "parser error recovery message improvements",
        "sqlite backup retention schedule verification",
        "memory leak check in streaming websocket client",
    ];
    let filler_files = [
        "src/router.rs",
        "src/cache.rs",
        "src/auth_helper.rs",
        "src/metrics.rs",
        "crates/ui/src/sidebar.tsx",
        "crates/api/src/handlers.rs",
        "crates/common/src/retry.rs",
        "crates/db/src/migrate.rs",
        "scripts/release.sh",
        "docs/architecture.md",
    ];

    let mut idx = 0usize;
    while records.len() < TOTAL_THREADS {
        let sp_obj = &spaces[rng.next_usize(spaces.len())];
        let harness = harnesses[rng.next_usize(harnesses.len())];
        let model = models[rng.next_usize(models.len())];
        let status = statuses[rng.next_usize(statuses.len())];
        let topic = filler_topics[rng.next_usize(filler_topics.len())];
        let file = filler_files[rng.next_usize(filler_files.len())];
        let label = labels_pool[rng.next_usize(labels_pool.len())];
        let archived = rng.next_usize(12) == 0 && idx > 5;
        let days_ago = 1 + (rng.next_usize(35) as i64);
        let ts = now - Duration::days(days_ago) + Duration::seconds(jitter_secs(rng, 43_200));
        let id = format!("fill-{idx:04}");
        let branch = if idx.is_multiple_of(3) { "main" } else { "chore/maintenance" };
        let depth = (rng.next_usize(3)) as u8;
        let (parent, root, tree_path) = if depth == 0 {
            (None, Some(id.clone()), None)
        } else {
            (
                Some(format!("root-fill-{}", idx / 10)),
                Some(format!("root-fill-{}", idx / 10)),
                Some(format!("{}", (idx % 5) + 1)),
            )
        };
        let chat = make_chat(
            &id,
            &format!("Task {idx}: {}", topic.split_whitespace().take(3).collect::<Vec<_>>().join(" ")),
            &sp_obj.device_id,
            &sp_obj.id,
            &sp_obj.path,
            harness,
            model,
            branch,
            ts,
            parent,
            root,
            depth,
            tree_path,
            vec![label.into()],
            archived,
            None,
        );
        let op_call = if idx.is_multiple_of(2) {
            ToolCall::ReadFile { path: file.into() }
        } else {
            ToolCall::EditFile {
                path: file.into(),
                old_string: None,
                new_string: None,
            }
        };
        records.push(ThreadRecord {
            chat,
            status: status.into(),
            project_name: sp_obj.display_name().into(),
            repo_id: sp_obj.repository_id.clone().unwrap_or_default(),
            child_count: 0,
            entries: vec![
                text_entry(&format!("{id}-m1"), MessageRole::User, topic, ts.timestamp_millis(), &sp_obj.device_id),
                tool_entry(&format!("{id}-t1"), op_call, Some("done"), false, ts.timestamp_millis() + 500, &sp_obj.device_id),
            ],
            artifact_titles: vec![],
            extra_touches: vec![],
        });
        idx += 1;
    }

    // Permute insertion order deterministically using the run seed to test ranking stability!
    rng.shuffle(&mut records);

    let index = SearchIndex::in_memory()?;
    let mut chats = Vec::with_capacity(records.len());
    for rec in &records {
        index.index_chat(
            &rec.chat,
            &rec.status,
            Some(&rec.project_name),
            (!rec.repo_id.is_empty()).then_some(rec.repo_id.as_str()),
            rec.child_count,
            &rec.entries,
            &rec.artifact_titles,
        )?;
        for (path, op, sha, ts) in &rec.extra_touches {
            index.record_file_touch(
                &rec.chat.id,
                (!rec.repo_id.is_empty()).then_some(rec.repo_id.as_str()),
                path,
                op,
                sha.as_deref(),
                *ts,
            )?;
        }
        chats.push(rec.chat.clone());
    }

    // Attach live sessions so `discover_spaces` sees active + waiting counts across grouped clones.
    let sessions = vec![
        Session {
            last_turn_outcome: None,
            terminal_activity: None,
            last_completed_turn: None,
            thread_id: targets["kw_rwlock"].clone(),
            device_id: "dev-macbook".into(),
            status: SessionStatus::Working,
            started_at: Some(now - Duration::minutes(10)),
            updated_at: now,
            running_subagents: 1,
            background_tasks: vec![],
            waiting: None,
            blocked_on_wait: false,
        },
        Session {
            last_turn_outcome: None,
            terminal_activity: None,
            last_completed_turn: None,
            thread_id: targets["kw_crdt"].clone(),
            device_id: "dev-macbook".into(),
            status: SessionStatus::Working,
            started_at: Some(now - Duration::minutes(8)),
            updated_at: now,
            running_subagents: 0,
            background_tasks: vec![],
            waiting: None,
            blocked_on_wait: true,
        },
        // Put an active session on the sibling worktree `sp-pacific-wt` to test cross-clone aggregation!
        Session {
            last_turn_outcome: None,
            terminal_activity: None,
            last_completed_turn: None,
            thread_id: chats
                .iter()
                .find(|c| c.space_id.as_deref() == Some("sp-pacific-wt"))
                .map(|c| c.id.clone())
                .expect("sp-pacific-wt must have a seeded chat"),
            device_id: "dev-macbook".into(),
            status: SessionStatus::Working,
            started_at: Some(now - Duration::minutes(5)),
            updated_at: now,
            running_subagents: 0,
            background_tasks: vec![],
            waiting: None,
            blocked_on_wait: false,
        },
    ];

    let legacy_chats_bytes = estimate_json_bytes(&chats);
    let legacy_spaces_bytes = estimate_json_bytes(&(&spaces, &chats));

    Ok(Corpus {
        index,
        now,
        devices,
        spaces,
        chats,
        sessions,
        legacy_chats_bytes,
        legacy_spaces_bytes,
        _temp_dirs: vec![dir_telemetry, dir_ast, dir_dag, dir_py],
        targets,
        aux_ids,
        thread_commit_shas,
    })
}

fn build_tasks(corpus: &Corpus) -> Vec<DiscoverTask> {
    let t = |k: &str| corpus.targets[k].clone();
    let a = |k: &str| corpus.aux_ids[k].clone();
    let after_60d = (corpus.now - Duration::days(60)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let before_40d = (corpus.now - Duration::days(40)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    vec![
        // --- 8 keyword_fts tasks (2 Dev, 3 Val, 3 Test) ---
        // Mix unquoted FTS5 operator & punctuation queries with quoted phrases to stress-test escaping.
        DiscoverTask {
            id: "A-kw-01".into(),
            category: "keyword_fts",
            split: Split::Dev,
            kind: TaskKind::SearchThreads {
                query: "OAuth2::refresh_token".into(),
                include_archived: false,
                target_id: t("kw_oauth"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("OAuth2".into()),
            },
        },
        DiscoverTask {
            id: "A-kw-02".into(),
            category: "keyword_fts",
            split: Split::Dev,
            kind: TaskKind::SearchThreads {
                query: "\"tokio::sync::RwLock\"".into(),
                include_archived: false,
                target_id: t("kw_rwlock"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("RwLock".into()),
            },
        },
        DiscoverTask {
            id: "A-kw-03".into(),
            category: "keyword_fts",
            split: Split::Val,
            kind: TaskKind::SearchThreads {
                query: "\"exponential backoff jitter\"".into(),
                include_archived: false,
                target_id: t("kw_backoff"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("backoff".into()),
            },
        },
        DiscoverTask {
            id: "A-kw-04".into(),
            category: "keyword_fts",
            split: Split::Val,
            kind: TaskKind::SearchThreads {
                query: "deadlock NOT recoverable".into(),
                include_archived: false,
                target_id: t("kw_operator"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("deadlock".into()),
            },
        },
        DiscoverTask {
            id: "A-kw-05".into(),
            category: "keyword_fts",
            split: Split::Val,
            kind: TaskKind::SearchThreads {
                query: "BLAKE3-keyed-HMAC".into(),
                include_archived: false,
                target_id: t("kw_blake3"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("BLAKE3".into()),
            },
        },
        DiscoverTask {
            id: "A-kw-06".into(),
            category: "keyword_fts",
            split: Split::Test,
            kind: TaskKind::SearchThreads {
                query: "\"CRDT LoroDoc compaction\"".into(),
                include_archived: false,
                target_id: t("kw_crdt"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("LoroDoc".into()),
            },
        },
        DiscoverTask {
            id: "A-kw-07".into(),
            category: "keyword_fts",
            split: Split::Test,
            kind: TaskKind::SearchThreads {
                query: "\"sqlite busy_timeout WAL\"".into(),
                include_archived: false,
                target_id: t("kw_sqlite"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("busy_timeout".into()),
            },
        },
        DiscoverTask {
            id: "A-kw-08".into(),
            category: "keyword_fts",
            split: Split::Test,
            kind: TaskKind::SearchThreads {
                query: "\"zero-copy ring buffer\"".into(),
                include_archived: false,
                target_id: t("kw_ringbuf"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("ring buffer".into()),
            },
        },
        // --- 10 file_lookup tasks (3 Dev, 3 Val, 4 Test) ---
        DiscoverTask {
            id: "A-file-01".into(),
            category: "file_lookup",
            split: Split::Dev,
            kind: TaskKind::SearchThreads {
                query: "file:src/auth.rs".into(),
                include_archived: false,
                target_id: t("file_auth_write"),
                must_precede_id: Some(a("dist_auth_read")),
                forbid_matched_file: Some("src/auth2.rs".into()),
                legacy_title_needle: Some("src/auth.rs".into()),
            },
        },
        DiscoverTask {
            id: "A-file-02".into(),
            category: "file_lookup",
            split: Split::Dev,
            kind: TaskKind::SearchThreads {
                query: "file:crates/net/src/tls.rs".into(),
                include_archived: false,
                target_id: t("file_tls"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("tls.rs".into()),
            },
        },
        DiscoverTask {
            id: "A-file-03".into(),
            category: "file_lookup",
            split: Split::Dev,
            kind: TaskKind::SearchThreads {
                query: "file:delegation_guard.rs".into(),
                include_archived: false,
                target_id: t("file_delegation_guard"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("delegation_guard".into()),
            },
        },
        DiscoverTask {
            id: "A-file-04".into(),
            category: "file_lookup",
            split: Split::Val,
            kind: TaskKind::SearchThreads {
                query: "file:crates/storage/src/wal_compactor.rs".into(),
                include_archived: false,
                target_id: t("file_wal_write"),
                must_precede_id: Some(a("dist_wal_read")),
                forbid_matched_file: None,
                legacy_title_needle: Some("wal_compactor".into()),
            },
        },
        DiscoverTask {
            id: "A-file-05".into(),
            category: "file_lookup",
            split: Split::Val,
            kind: TaskKind::SearchThreads {
                query: "file:src/scheduler/cron.rs".into(),
                include_archived: false,
                target_id: t("file_cron"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("cron.rs".into()),
            },
        },
        DiscoverTask {
            id: "A-file-06".into(),
            category: "file_lookup",
            split: Split::Val,
            kind: TaskKind::SearchThreads {
                query: "file:crates/rpc/src/frame_codec.rs".into(),
                include_archived: false,
                target_id: t("file_frame_codec"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("frame_codec".into()),
            },
        },
        DiscoverTask {
            id: "A-file-07".into(),
            category: "file_lookup",
            split: Split::Test,
            kind: TaskKind::SearchThreads {
                query: "file:src/config.ts".into(),
                include_archived: false,
                target_id: t("file_config_ts"),
                must_precede_id: None,
                forbid_matched_file: Some("src/config.test.ts".into()),
                legacy_title_needle: Some("config.ts".into()),
            },
        },
        DiscoverTask {
            id: "A-file-08".into(),
            category: "file_lookup",
            split: Split::Test,
            kind: TaskKind::SearchThreads {
                query: "file:token_bucket.rs".into(),
                include_archived: false,
                target_id: t("file_token_bucket"),
                must_precede_id: Some(a("dist_bucket_read")),
                forbid_matched_file: None,
                legacy_title_needle: Some("token_bucket".into()),
            },
        },
        DiscoverTask {
            id: "A-file-09".into(),
            category: "file_lookup",
            split: Split::Test,
            kind: TaskKind::SearchThreads {
                query: "file:crates/engine/src/pool.rs".into(),
                include_archived: false,
                target_id: t("file_pool_rs"),
                must_precede_id: None,
                forbid_matched_file: Some("pool_metrics.rs".into()),
                legacy_title_needle: Some("pool.rs".into()),
            },
        },
        DiscoverTask {
            id: "A-file-10".into(),
            category: "file_lookup",
            split: Split::Test,
            kind: TaskKind::SearchThreads {
                query: "file:src/tax/calculator.rs".into(),
                include_archived: false,
                target_id: t("file_billing_calc"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("calculator.rs".into()),
            },
        },
        // --- 10 dsl_filter tasks (2 Dev, 4 Val, 4 Test) ---
        DiscoverTask {
            id: "A-dsl-01".into(),
            category: "dsl_filter",
            split: Split::Dev,
            kind: TaskKind::SearchThreads {
                query: "project:billing-api \"invoice webhook\"".into(),
                include_archived: false,
                target_id: t("dsl_project"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("invoice webhook".into()),
            },
        },
        DiscoverTask {
            id: "A-dsl-02".into(),
            category: "dsl_filter",
            split: Split::Dev,
            kind: TaskKind::SearchThreads {
                query: "repo:github.com/acme/auth-core harness:codex keystore".into(),
                include_archived: false,
                target_id: t("dsl_repo_harness"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("keystore".into()),
            },
        },
        DiscoverTask {
            id: "A-dsl-03".into(),
            category: "dsl_filter",
            split: Split::Val,
            kind: TaskKind::SearchThreads {
                query: "device:dev-studio status:errored".into(),
                include_archived: false,
                target_id: t("dsl_device_status"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("Shader compile".into()),
            },
        },
        DiscoverTask {
            id: "A-dsl-04".into(),
            category: "dsl_filter",
            split: Split::Val,
            kind: TaskKind::SearchThreads {
                query: "model:gemini-2.5-pro label:security".into(),
                include_archived: false,
                target_id: t("dsl_model_label"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("CSP header".into()),
            },
        },
        DiscoverTask {
            id: "A-dsl-05".into(),
            category: "dsl_filter",
            split: Split::Val,
            kind: TaskKind::SearchThreads {
                query: "branch:feat/rwlock-deadlock".into(),
                include_archived: false,
                target_id: t("dsl_branch"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("lock ordering".into()),
            },
        },
        DiscoverTask {
            id: "A-dsl-06".into(),
            category: "dsl_filter",
            split: Split::Val,
            kind: TaskKind::SearchThreads {
                query: "commit:9f4c2a1".into(),
                include_archived: false,
                target_id: t("dsl_commit"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("9f4c2a1".into()),
            },
        },
        DiscoverTask {
            id: "A-dsl-07".into(),
            category: "dsl_filter",
            split: Split::Test,
            kind: TaskKind::SearchThreads {
                query: "pr:#418".into(),
                include_archived: false,
                target_id: t("dsl_pr"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("418".into()),
            },
        },
        DiscoverTask {
            id: "A-dsl-08".into(),
            category: "dsl_filter",
            split: Split::Test,
            kind: TaskKind::SearchThreads {
                query: format!("parent:{} depth:1 label:perf", a("tree_root")),
                include_archived: false,
                target_id: t("dsl_parent_depth"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("profiler child".into()),
            },
        },
        DiscoverTask {
            id: "A-dsl-09".into(),
            category: "dsl_filter",
            split: Split::Test,
            kind: TaskKind::SearchThreads {
                query: format!("tree:{} depth:3", a("tree_root")),
                include_archived: false,
                target_id: t("dsl_tree_d3"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("flamegraph".into()),
            },
        },
        DiscoverTask {
            id: "A-dsl-10".into(),
            category: "dsl_filter",
            split: Split::Test,
            kind: TaskKind::SearchThreads {
                query: format!("after:{after_60d} before:{before_40d} archived:true"),
                include_archived: true,
                target_id: t("dsl_archived_window"),
                must_precede_id: None,
                forbid_matched_file: None,
                legacy_title_needle: Some("SSO retirement".into()),
            },
        },
        // --- 6 space_discovery tasks (2 Dev, 2 Val, 2 Test) ---
        DiscoverTask {
            id: "A-sp-01".into(),
            category: "space_discovery",
            split: Split::Dev,
            kind: TaskKind::DiscoverSpaces {
                query: Some("pacific".into()),
                device_filter: None,
                include_worktrees: false,
                has_active_threads: None,
                expected_space_id: "sp-pacific".into(),
                min_active: 2,
                min_waiting: 1,
                min_total: 3,
                min_worktrees: 1,
                expected_summary_substr: None,
            },
        },
        DiscoverTask {
            id: "A-sp-02".into(),
            category: "space_discovery",
            split: Split::Dev,
            kind: TaskKind::DiscoverSpaces {
                query: None,
                device_filter: Some("macbook".into()),
                include_worktrees: false,
                has_active_threads: Some(true),
                expected_space_id: "sp-pacific".into(),
                min_active: 2,
                min_waiting: 1,
                min_total: 2,
                min_worktrees: 1,
                expected_summary_substr: None,
            },
        },
        DiscoverTask {
            id: "A-sp-03".into(),
            category: "space_discovery",
            split: Split::Val,
            kind: TaskKind::DiscoverSpaces {
                query: Some("auth".into()),
                device_filter: Some("Mac Studio".into()),
                include_worktrees: true,
                has_active_threads: None,
                expected_space_id: "sp-auth".into(),
                min_active: 0,
                min_waiting: 0,
                min_total: 1,
                min_worktrees: 0,
                expected_summary_substr: None,
            },
        },
        DiscoverTask {
            id: "A-sp-04".into(),
            category: "space_discovery",
            split: Split::Val,
            kind: TaskKind::DiscoverSpaces {
                query: Some("local-first telemetry".into()),
                device_filter: None,
                include_worktrees: false,
                has_active_threads: None,
                expected_space_id: "sp-pacific".into(),
                min_active: 0,
                min_waiting: 0,
                min_total: 1,
                min_worktrees: 1,
                expected_summary_substr: Some("ring buffers".into()),
            },
        },
        DiscoverTask {
            id: "A-sp-05".into(),
            category: "space_discovery",
            split: Split::Test,
            kind: TaskKind::DiscoverSpaces {
                query: Some("incremental ast".into()),
                device_filter: None,
                include_worktrees: false,
                has_active_threads: None,
                expected_space_id: "sp-ast".into(),
                min_active: 0,
                min_waiting: 0,
                min_total: 1,
                min_worktrees: 1,
                expected_summary_substr: Some("polyglot workspaces".into()),
            },
        },
        DiscoverTask {
            id: "A-sp-06".into(),
            category: "space_discovery",
            split: Split::Test,
            kind: TaskKind::DiscoverSpaces {
                query: Some("dag visualizer".into()),
                device_filter: None,
                include_worktrees: false,
                has_active_threads: None,
                expected_space_id: "sp-dag".into(),
                min_active: 0,
                min_waiting: 0,
                min_total: 1,
                min_worktrees: 1,
                expected_summary_substr: Some("canvas tiles".into()),
            },
        },
        // --- 6 commit_trailer tasks (1 Dev, 2 Val, 3 Test) ---
        DiscoverTask {
            id: "A-tr-01".into(),
            category: "commit_trailer",
            split: Split::Dev,
            kind: TaskKind::CommitTrailer {
                commit_message: format!("feat: rotate keys\n\n{}\n", format_thread_commit_trailer(&t("tr_single"))),
                expected_thread_ids: vec![t("tr_single")],
                verify_in_index: true,
            },
        },
        DiscoverTask {
            id: "A-tr-02".into(),
            category: "commit_trailer",
            split: Split::Val,
            kind: TaskKind::CommitTrailer {
                commit_message: format!(
                    "fix: lowercase trailer\n\npacific-thread-id: {}\n",
                    t("tr_case")
                ),
                expected_thread_ids: vec![t("tr_case")],
                verify_in_index: true,
            },
        },
        DiscoverTask {
            id: "A-tr-03".into(),
            category: "commit_trailer",
            split: Split::Val,
            kind: TaskKind::CommitTrailer {
                commit_message: format!(
                    "feat: joint billing fix\n\n{}\n{}\n",
                    format_thread_commit_trailer(&t("tr_multi_a")),
                    format_thread_commit_trailer(&t("tr_multi_b"))
                ),
                expected_thread_ids: vec![t("tr_multi_a"), t("tr_multi_b")],
                verify_in_index: true,
            },
        },
        DiscoverTask {
            id: "A-tr-04".into(),
            category: "commit_trailer",
            split: Split::Test,
            kind: TaskKind::CommitTrailer {
                commit_message: format!(
                    "chore: wal tuning\n\nNote: keeps colons: fine\n\nSigned-off-by: Dev <dev@acme.test>\nCo-authored-by: Bot <bot@acme.test>\n{}\n",
                    format_thread_commit_trailer(&t("tr_multiline"))
                ),
                expected_thread_ids: vec![t("tr_multiline")],
                verify_in_index: true,
            },
        },
        DiscoverTask {
            id: "A-tr-05".into(),
            category: "commit_trailer",
            split: Split::Test,
            kind: TaskKind::CommitTrailer {
                commit_message: format!(
                    "perf: leaf verifier optimization\n\n{}\n",
                    format_thread_commit_trailer(&t("dsl_tree_d3"))
                ),
                expected_thread_ids: vec![t("dsl_tree_d3")],
                verify_in_index: true,
            },
        },
        DiscoverTask {
            id: "A-tr-06".into(),
            category: "commit_trailer",
            split: Split::Test,
            kind: TaskKind::CommitTrailer {
                commit_message: format!(
                    "refactor: trim trailer whitespace\n\n  Pacific-Thread-ID:   {}   \n",
                    t("tr_single")
                ),
                expected_thread_ids: vec![t("tr_single")],
                verify_in_index: true,
            },
        },
    ]
}

fn make_space(
    id: &str,
    device_id: &str,
    path: &str,
    name: &str,
    repository_id: Option<&str>,
    github_repo: Option<&str>,
    created_at: DateTime<Utc>,
) -> Space {
    Space {
        id: id.into(),
        device_id: device_id.into(),
        path: path.into(),
        name: Some(name.into()),
        git_detected: true,
        git_checked_at: None,
        checkout_id: Some(format!("chk-{id}")),
        repository_id: repository_id.map(str::to_owned),
        github_repo: github_repo.map(str::to_owned),
        icon: None,
        created_at,
    }
}

#[allow(clippy::too_many_arguments)]
fn make_chat(
    id: &str,
    title: &str,
    device_id: &str,
    space_id: &str,
    cwd: &str,
    harness: HarnessId,
    model: &str,
    branch: &str,
    ts: DateTime<Utc>,
    parent_chat_id: Option<String>,
    root_chat_id: Option<String>,
    depth: u8,
    tree_path: Option<String>,
    labels: Vec<String>,
    archived: bool,
    source_context: Option<ConversationSourceContext>,
) -> Thread {
    Thread {
        id: id.into(),
        device_id: device_id.into(),
        title: Some(title.into()),
        archived,
        cwd: Some(cwd.into()),
        branch: Some(branch.into()),
        checkout_id: Some(format!("chk-{space_id}")),
        source_context,
        config: Some(ThreadConfig {
            harness,
            model: Some(model.into()),
            reasoning: None,
            unrecognized_reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            unrecognized_sandbox: None,
            access: AccessMode::Auto,
            plan: false,
        }),
        last_message_preview: Some(title.into()),
        last_message_at: Some(ts),
        created_at: ts - Duration::minutes(15),
        harness_session_id: None,
        harness_session_cwd: None,
        harness_session_harness: None,
        space_id: Some(space_id.into()),
        last_seen_at: Some(ts),
        room_gen: Some(2),
        parent_thread_id: parent_chat_id,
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
        root_chat_id: root_chat_id.or_else(|| Some(id.into())),
        depth,
        tree_path,
        isolation: Some(ThreadIsolation::Worktree),
        stacked_on: None,
        draft: false,
        labels,
    }
}

fn text_entry(
    id: &str,
    role: MessageRole,
    text: &str,
    ts_ms: i64,
    device_id: &str,
) -> SessionMessageEntry {
    SessionMessageEntry {
        id: id.into(),
        role,
        parts: vec![MessagePart::Text {
            id: format!("{id}-t"),
            text: text.into(),
        }],
        created_at: ts_ms,
        device_id: device_id.into(),
        status: Some(MessageStatus::Complete),
        continuation_of: None,
        duration_ms: None,
        reactions: Vec::new(),
    }
}

fn tool_entry(
    id: &str,
    call: ToolCall,
    output: Option<&str>,
    is_error: bool,
    ts_ms: i64,
    device_id: &str,
) -> SessionMessageEntry {
    SessionMessageEntry {
        id: id.into(),
        role: MessageRole::Assistant,
        parts: vec![MessagePart::Tool {
            id: format!("{id}-tool"),
            call,
            is_error,
            resolved: true,
            output: output.map(str::to_owned),
            diff: None,
            output_ref: None,
            output_bytes: output.map(|o| o.len() as u64),
            diff_ref: None,
            diff_stats: None,
            subagent_ref: None,
            subagent_status: None,
            subagent_tail: None,
            preview_paths: Vec::new(),
            exit_code: if is_error { Some(1) } else { Some(0) },
            output_truncated: false,
            output_lines: None,
            review: None,
            threads: Vec::new(),
            privacy_suppressed: false,
            execution_key: None,
        }],
        created_at: ts_ms,
        device_id: device_id.into(),
        status: Some(MessageStatus::Complete),
        continuation_of: None,
        duration_ms: None,
        reactions: Vec::new(),
    }
}
