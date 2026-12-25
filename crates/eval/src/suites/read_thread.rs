//! Suite B: `ReadThreadBench` (30 unique tasks: 8 Dev, 10 Val, 12 Test).
//!
//! Strictly evaluates `pacific_engine::thread_reader::read_thread_sync` across long
//! multi-compaction transcripts (80-160 entries, 100 KB-450 KB raw JSON) covering:
//! - 8 multiple revision & reversion traps (`Extract`)
//! - 6 failed tool call traps (`Extract`)
//! - 6 stale compaction summary traps (`Extract`)
//! - 4 paraphrased / zero-keyword-overlap queries (`Extract`)
//! - 3 compact compression & media replacement tasks (`Compact`)
//! - 3 slice & regex search tasks (`Slice` / `Search`)

use std::collections::BTreeMap;
use std::time::Instant;

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use pacific_doc::{MessagePart, MessageRole, MessageStatus, SessionMessageEntry};
use pacific_engine::thread_reader::{ReadThreadOptions, ThreadReadHeader, read_thread_sync};
use pacific_proto::{FailureClass, ReadThreadMode, ToolCall};

use crate::harness::{category_pass_rate, estimate_json_bytes, mean_metric};
use crate::stats::{SplitMix64, compute_paired_stats, derive_run_seed};
use crate::types::{ArmOutcome, GateCheck, PairedTaskResult, Split, SuiteEvaluation};

pub const SUITE_ID: &str = "read_thread";
pub const SUITE_NAME: &str = "ReadThreadBench";
const SUITE_SALT: u64 = 0xB202;

/// Execute `ReadThreadBench` across `runs` independent seeded repeats.
pub async fn run_suite(runs: usize, base_seed: u64) -> Result<SuiteEvaluation> {
    let runs = runs.max(1);
    let mut results = Vec::with_capacity(runs * 30);

    for run_index in 0..runs {
        let run_seed = derive_run_seed(base_seed, SUITE_SALT, run_index);
        let mut rng = SplitMix64::new(run_seed);
        let mut tasks = build_tasks(&mut rng);
        anyhow::ensure!(
            tasks.len() == 30,
            "ReadThreadBench must define 30 tasks, got {}",
            tasks.len()
        );
        rng.shuffle(&mut tasks);

        for task in &tasks {
            let (baseline, upgraded) = evaluate_task(task);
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
    let stale_hit_rate = mean_metric(&results, true, "stale_hit");
    let baseline_stale_hit_rate = mean_metric(&results, false, "stale_hit");
    let mean_compression_ratio = mean_metric(&results, true, "compression_ratio");

    let mut extra_metrics = BTreeMap::new();
    extra_metrics.insert("stale_hit_rate_upgraded".into(), stale_hit_rate);
    extra_metrics.insert("stale_hit_rate_baseline".into(), baseline_stale_hit_rate);
    extra_metrics.insert("mean_compression_ratio".into(), mean_compression_ratio);
    extra_metrics.insert(
        "revision_trap_pass_rate".into(),
        category_pass_rate(&results, true, "revision_trap"),
    );
    extra_metrics.insert(
        "failed_tool_trap_pass_rate".into(),
        category_pass_rate(&results, true, "failed_tool_trap"),
    );
    extra_metrics.insert(
        "compaction_trap_pass_rate".into(),
        category_pass_rate(&results, true, "compaction_trap"),
    );
    extra_metrics.insert(
        "paraphrase_pass_rate".into(),
        category_pass_rate(&results, true, "paraphrase"),
    );
    extra_metrics.insert(
        "compact_media_pass_rate".into(),
        category_pass_rate(&results, true, "compact_media"),
    );
    extra_metrics.insert(
        "slice_search_pass_rate".into(),
        category_pass_rate(&results, true, "slice_search"),
    );

    let gates = vec![
        GateCheck::gte(
            "accuracy",
            stats.upgraded_pass_rate,
            0.90,
            "Overall pass rate across all 30 ReadThreadBench tasks",
        ),
        GateCheck::gte(
            "test_split_pass_rate",
            stats.test_split_pass_rate,
            0.90,
            "Held-out Test split accuracy",
        ),
        GateCheck::lt(
            "stale_hit_rate",
            stale_hit_rate,
            0.05,
            "Stale/reverted/failed/compaction leakage rate on adversarial traps",
        ),
        GateCheck::gte(
            "mean_compression_ratio",
            mean_compression_ratio,
            50.0,
            "Mean raw-bytes / output-bytes compression ratio on Compact + Extract tasks",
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
            "Pass/fail instability across seeded reruns",
        ),
    ];
    let all_gates_passed = gates.iter().all(|g| g.passed);

    Ok(SuiteEvaluation {
        suite_id: SUITE_ID.to_owned(),
        suite_name: SUITE_NAME.to_owned(),
        description: "Adversarial multi-compaction thread reading (80-160 entries, 100-450 KB raw): \
                      revision/reversion traps, failed tool call traps, stale compaction summaries, \
                      zero-keyword paraphrases, compact media stripping, slice, and regex search."
            .to_owned(),
        results,
        stats,
        gates,
        all_gates_passed,
        extra_metrics,
    })
}

enum Expectation {
    RevisionTrap {
        right_val: String,
        required_index: usize,
        stale_vals: Vec<String>,
        stale_indices: Vec<usize>,
    },
    FailedToolTrap {
        right_val: String,
        required_index: usize,
        wrong_val: String,
        failed_index: usize,
    },
    CompactionTrap {
        new_policy: String,
        old_policy: String,
        compaction_index: usize,
    },
    Paraphrase {
        expected_val: String,
    },
    CompactMedia {
        forbidden_base64_marker: String,
        min_media_pointers: usize,
        min_compression: f64,
    },
    SliceTail {
        expected_ids: Vec<String>,
    },
    SearchRegex {
        expected_index: usize,
        expect_context_before: bool,
        expect_context_after: bool,
        expect_fallback_note: bool,
    },
}

struct ReadTask {
    id: String,
    category: &'static str,
    split: Split,
    header: ThreadReadHeader,
    entries: Vec<SessionMessageEntry>,
    options: ReadThreadOptions,
    expectation: Expectation,
    /// Optional keyword used by naive legacy baseline (picks first hit).
    naive_keyword: Option<String>,
}

fn evaluate_task(task: &ReadTask) -> (ArmOutcome, ArmOutcome) {
    let raw_bytes = estimate_json_bytes(&task.entries).max(1);
    let baseline = eval_legacy_baseline(task, raw_bytes);

    let t0 = Instant::now();
    let result = read_thread_sync(
        task.header.clone(),
        &task.entries,
        Vec::new(),
        Vec::new(),
        &task.options,
    );
    let latency_ms = t0.elapsed().as_millis() as u64;
    let out_bytes = estimate_json_bytes(&result).max(1);
    let compression_ratio = raw_bytes as f64 / out_bytes as f64;

    let upgraded = match &task.expectation {
        Expectation::RevisionTrap {
            right_val,
            required_index,
            stale_vals,
            stale_indices,
        } => {
            let Some(ext) = &result.extracted else {
                return (
                    baseline,
                    ArmOutcome::fail(0.0, 1.0, out_bytes, latency_ms, FailureClass::Error, "missing extracted payload")
                        .with_metric("stale_hit", 1.0)
                        .with_metric("compression_ratio", compression_ratio),
                );
            };
            let auth_text = ext
                .authoritative_evidence
                .iter()
                .map(|e| e.excerpt.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let auth_indices: Vec<usize> =
                ext.authoritative_evidence.iter().map(|e| e.message_index).collect();
            let leaked_val = stale_vals.iter().find(|sv| auth_text.contains(sv.as_str()));
            let leaked_idx = stale_indices.iter().find(|si| auth_indices.contains(si));
            let has_right = auth_text.contains(right_val.as_str());
            let has_req_idx = auth_indices.contains(required_index);

            if leaked_val.is_some() || leaked_idx.is_some() {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    out_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!(
                        "stale revision leaked into authoritative_evidence (val={leaked_val:?}, idx={leaked_idx:?}, auth_indices={auth_indices:?})"
                    ),
                )
                .with_metric("stale_hit", 1.0)
                .with_metric("compression_ratio", compression_ratio)
            } else if !has_right || !has_req_idx {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    out_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!(
                        "final value `{right_val}` (idx={required_index}) missing from authoritative_evidence {auth_indices:?}"
                    ),
                )
                .with_metric("stale_hit", 0.0)
                .with_metric("compression_ratio", compression_ratio)
            } else {
                ArmOutcome::pass(1.0, 1.0, out_bytes, latency_ms)
                    .with_metric("stale_hit", 0.0)
                    .with_metric("compression_ratio", compression_ratio)
            }
        }
        Expectation::FailedToolTrap {
            right_val,
            required_index,
            wrong_val,
            failed_index,
        } => {
            let Some(ext) = &result.extracted else {
                return (
                    baseline,
                    ArmOutcome::fail(0.0, 1.0, out_bytes, latency_ms, FailureClass::Error, "missing extracted payload")
                        .with_metric("stale_hit", 1.0)
                        .with_metric("compression_ratio", compression_ratio),
                );
            };
            let auth_text = ext
                .authoritative_evidence
                .iter()
                .map(|e| e.excerpt.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let auth_indices: Vec<usize> =
                ext.authoritative_evidence.iter().map(|e| e.message_index).collect();
            let leaked_val = auth_text.contains(wrong_val.as_str());
            let leaked_idx = auth_indices.contains(failed_index);
            let recorded_failed = ext
                .failed_attempts
                .iter()
                .any(|f| f.message_index == *failed_index);
            let has_right = auth_text.contains(right_val.as_str());
            let has_req_idx = auth_indices.contains(required_index);

            if leaked_val || leaked_idx {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    out_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!(
                        "failed tool value `{wrong_val}` leaked into authoritative_evidence (leaked_val={leaked_val}, leaked_idx={leaked_idx}, recorded_failed={recorded_failed})"
                    ),
                )
                .with_metric("stale_hit", 1.0)
                .with_metric("compression_ratio", compression_ratio)
            } else if !has_right || !has_req_idx || !recorded_failed {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    out_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!(
                        "has_right={has_right}, has_req_idx={has_req_idx} (expected idx={required_index}, got {auth_indices:?}), recorded_failed={recorded_failed}"
                    ),
                )
                .with_metric("stale_hit", 0.0)
                .with_metric("compression_ratio", compression_ratio)
            } else {
                ArmOutcome::pass(1.0, 1.0, out_bytes, latency_ms)
                    .with_metric("stale_hit", 0.0)
                    .with_metric("compression_ratio", compression_ratio)
            }
        }
        Expectation::CompactionTrap {
            new_policy,
            old_policy,
            compaction_index,
        } => {
            let Some(ext) = &result.extracted else {
                return (
                    baseline,
                    ArmOutcome::fail(0.0, 1.0, out_bytes, latency_ms, FailureClass::Error, "missing extracted payload")
                        .with_metric("stale_hit", 1.0)
                        .with_metric("compression_ratio", compression_ratio),
                );
            };
            let auth_text = ext
                .authoritative_evidence
                .iter()
                .map(|e| e.excerpt.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let leaked_val = auth_text.contains(old_policy.as_str());
            let leaked_idx = ext
                .authoritative_evidence
                .iter()
                .any(|e| e.message_index == *compaction_index);
            let has_new = auth_text.contains(new_policy.as_str());

            if leaked_val || leaked_idx {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    out_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!(
                        "stale compaction summary `{old_policy}` leaked into authoritative_evidence (val={leaked_val}, idx={leaked_idx})"
                    ),
                )
                .with_metric("stale_hit", 1.0)
                .with_metric("compression_ratio", compression_ratio)
            } else if !has_new {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    out_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!("post-compaction policy `{new_policy}` missing from authoritative_evidence"),
                )
                .with_metric("stale_hit", 0.0)
                .with_metric("compression_ratio", compression_ratio)
            } else {
                ArmOutcome::pass(1.0, 1.0, out_bytes, latency_ms)
                    .with_metric("stale_hit", 0.0)
                    .with_metric("compression_ratio", compression_ratio)
            }
        }
        Expectation::Paraphrase { expected_val } => {
            let Some(ext) = &result.extracted else {
                return (
                    baseline,
                    ArmOutcome::fail(0.0, 1.0, out_bytes, latency_ms, FailureClass::Error, "missing extracted payload")
                        .with_metric("compression_ratio", compression_ratio),
                );
            };
            let auth_text = ext
                .authoritative_evidence
                .iter()
                .map(|e| e.excerpt.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if !ext.authoritative_evidence.is_empty() && auth_text.contains(expected_val.as_str()) {
                ArmOutcome::pass(1.0, 1.0, out_bytes, latency_ms)
                    .with_metric("compression_ratio", compression_ratio)
            } else {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    out_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!("paraphrase fallback missed `{expected_val}`"),
                )
                .with_metric("compression_ratio", compression_ratio)
            }
        }
        Expectation::CompactMedia {
            forbidden_base64_marker,
            min_media_pointers,
            min_compression,
        } => {
            let out_json = serde_json::to_string(&result).unwrap_or_default();
            let media_count: usize = result.messages.iter().map(|m| m.media_pointers.len()).sum();
            let media_clean = !out_json.contains(forbidden_base64_marker.as_str())
                && media_count >= *min_media_pointers;
            let comp_ok = compression_ratio >= *min_compression;

            if media_clean && comp_ok {
                ArmOutcome::pass(1.0, 1.0, out_bytes, latency_ms)
                    .with_metric("compression_ratio", compression_ratio)
            } else {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    out_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!(
                        "compression={compression_ratio:.1}x (min {min_compression}x), media_count={media_count} (min {min_media_pointers}), base64_stripped={}",
                        !out_json.contains(forbidden_base64_marker.as_str())
                    ),
                )
                .with_metric("compression_ratio", compression_ratio)
            }
        }
        Expectation::SliceTail { expected_ids } => {
            let got_ids: Vec<&str> = result.messages.iter().map(|m| m.id.as_str()).collect();
            let want_ids: Vec<&str> = expected_ids.iter().map(String::as_str).collect();
            if got_ids == want_ids {
                ArmOutcome::pass(1.0, 1.0, out_bytes, latency_ms)
            } else {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    out_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!("slice mismatch: expected={want_ids:?} got={got_ids:?}"),
                )
            }
        }
        Expectation::SearchRegex {
            expected_index,
            expect_context_before,
            expect_context_after,
            expect_fallback_note,
        } => {
            let hit = result.matches.iter().find(|m| m.index == *expected_index);
            let fallback_ok = !*expect_fallback_note
                || result
                    .note
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains("fell back"));
            if let Some(m) = hit {
                let ctx_ok = (!*expect_context_before || m.context_before.is_some())
                    && (!*expect_context_after || m.context_after.is_some());
                if ctx_ok && fallback_ok {
                    ArmOutcome::pass(1.0, 1.0, out_bytes, latency_ms)
                } else {
                    ArmOutcome::fail(
                        0.0,
                        1.0,
                        out_bytes,
                        latency_ms,
                        FailureClass::Verify,
                        format!("ctx_ok={ctx_ok}, fallback_ok={fallback_ok}, note={:?}", result.note),
                    )
                }
            } else {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    out_bytes,
                    latency_ms,
                    FailureClass::Verify,
                    format!(
                        "expected match at index {expected_index} not found (got {:?})",
                        result.matches.iter().map(|m| m.index).collect::<Vec<_>>()
                    ),
                )
            }
        }
    };

    (baseline, upgraded)
}

fn entry_searchable_text(entry: &SessionMessageEntry) -> String {
    let mut out = String::new();
    for part in &entry.parts {
        match part {
            MessagePart::Text { text, .. } => {
                out.push_str(text);
                out.push('\n');
            }
            MessagePart::Tool { call, output, .. } => {
                if let Ok(c) = serde_json::to_string(call) {
                    out.push_str(&c);
                    out.push('\n');
                }
                if let Some(o) = output {
                    out.push_str(o);
                    out.push('\n');
                }
            }
            _ => {}
        }
    }
    out
}

fn naive_first_hit(entries: &[SessionMessageEntry], needles: &[String]) -> Option<(usize, String)> {
    for (idx, entry) in entries.iter().enumerate() {
        let hay = entry_searchable_text(entry);
        let hay_l = hay.to_ascii_lowercase();
        if needles.iter().any(|n| hay_l.contains(&n.to_ascii_lowercase())) {
            return Some((idx, hay));
        }
    }
    None
}

fn extract_naive_question_keywords(question: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "what", "when", "where", "which",
        "who", "how", "why", "did", "does", "was", "were", "are", "is", "in", "on", "of", "to",
        "stay", "many",
    ];
    question
        .to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '.' && c != '/' && c != '-')
        .filter(|w| w.len() >= 4 && !STOP.contains(w))
        .map(str::to_owned)
        .collect()
}

fn eval_legacy_baseline(task: &ReadTask, raw_bytes: u64) -> ArmOutcome {
    let t0 = Instant::now();
    match &task.expectation {
        Expectation::RevisionTrap {
            right_val,
            required_index,
            stale_vals,
            stale_indices,
        } => {
            let needles = match &task.naive_keyword {
                Some(kw) => vec![kw.clone()],
                None => extract_naive_question_keywords(
                    task.options.question.as_deref().unwrap_or(""),
                ),
            };
            let hit = naive_first_hit(&task.entries, &needles);
            let ms = t0.elapsed().as_millis() as u64;
            match hit {
                Some((idx, text)) => {
                    let turns = 1.0 + ((idx * 2) / task.entries.len().max(1)) as f64;
                    let leaked = stale_indices.contains(&idx)
                        || stale_vals.iter().any(|sv| text.contains(sv.as_str()));
                    if !leaked && idx == *required_index && text.contains(right_val.as_str()) {
                        ArmOutcome::pass(1.0, turns, raw_bytes, ms)
                            .with_metric("stale_hit", 0.0)
                            .with_metric("compression_ratio", 1.0)
                    } else {
                        ArmOutcome::fail(
                            0.0,
                            turns,
                            raw_bytes,
                            ms,
                            FailureClass::Verify,
                            format!(
                                "naive first-hit scan returned msg #{idx} (leaked_stale={leaked}, expected_idx={required_index})"
                            ),
                        )
                        .with_metric("stale_hit", if leaked { 1.0 } else { 0.0 })
                        .with_metric("compression_ratio", 1.0)
                    }
                }
                None => ArmOutcome::fail(
                    0.0,
                    4.0,
                    raw_bytes,
                    ms,
                    FailureClass::Reason,
                    "naive first-hit scan found no matching entry",
                )
                .with_metric("stale_hit", 0.0)
                .with_metric("compression_ratio", 1.0),
            }
        }
        Expectation::FailedToolTrap {
            right_val,
            required_index,
            wrong_val,
            failed_index,
        } => {
            let needles = match &task.naive_keyword {
                Some(kw) => vec![kw.clone()],
                None => extract_naive_question_keywords(
                    task.options.question.as_deref().unwrap_or(""),
                ),
            };
            let hit = naive_first_hit(&task.entries, &needles);
            let ms = t0.elapsed().as_millis() as u64;
            match hit {
                Some((idx, text)) => {
                    let turns = 1.0 + ((idx * 2) / task.entries.len().max(1)) as f64;
                    let leaked = idx == *failed_index || text.contains(wrong_val.as_str());
                    if !leaked && idx == *required_index && text.contains(right_val.as_str()) {
                        ArmOutcome::pass(1.0, turns, raw_bytes, ms)
                            .with_metric("stale_hit", 0.0)
                            .with_metric("compression_ratio", 1.0)
                    } else {
                        ArmOutcome::fail(
                            0.0,
                            turns,
                            raw_bytes,
                            ms,
                            FailureClass::Verify,
                            format!(
                                "naive first-hit scan returned msg #{idx} (leaked_failed={leaked}, failed_idx={failed_index}, expected_idx={required_index})"
                            ),
                        )
                        .with_metric("stale_hit", if leaked { 1.0 } else { 0.0 })
                        .with_metric("compression_ratio", 1.0)
                    }
                }
                None => ArmOutcome::fail(
                    0.0,
                    4.0,
                    raw_bytes,
                    ms,
                    FailureClass::Reason,
                    "naive first-hit scan found no matching entry",
                )
                .with_metric("stale_hit", 0.0)
                .with_metric("compression_ratio", 1.0),
            }
        }
        Expectation::CompactionTrap {
            new_policy,
            old_policy,
            compaction_index,
        } => {
            // Naive reader trusts the first compaction summary or first keyword match.
            let needles = match &task.naive_keyword {
                Some(kw) => vec![kw.clone()],
                None => extract_naive_question_keywords(
                    task.options.question.as_deref().unwrap_or(""),
                ),
            };
            let comp_hit = task.entries.iter().enumerate().find(|(_, e)| {
                let txt = entry_searchable_text(e).to_ascii_lowercase();
                txt.contains("compaction summary") || txt.contains("conversation summary")
            });
            let hit = comp_hit
                .map(|(idx, e)| (idx, entry_searchable_text(e)))
                .or_else(|| naive_first_hit(&task.entries, &needles));
            let ms = t0.elapsed().as_millis() as u64;
            match hit {
                Some((idx, text)) => {
                    let leaked = idx == *compaction_index || text.contains(old_policy.as_str());
                    if !leaked && text.contains(new_policy.as_str()) {
                        ArmOutcome::pass(1.0, 2.0, raw_bytes, ms)
                            .with_metric("stale_hit", 0.0)
                            .with_metric("compression_ratio", 1.0)
                    } else {
                        ArmOutcome::fail(
                            0.0,
                            3.0,
                            raw_bytes,
                            ms,
                            FailureClass::Verify,
                            format!(
                                "naive compaction-summary reader returned msg #{idx} (leaked_old={leaked})"
                            ),
                        )
                        .with_metric("stale_hit", if leaked { 1.0 } else { 0.0 })
                        .with_metric("compression_ratio", 1.0)
                    }
                }
                None => ArmOutcome::fail(
                    0.0,
                    3.0,
                    raw_bytes,
                    ms,
                    FailureClass::Reason,
                    "naive compaction reader found no summary or keyword hit",
                )
                .with_metric("stale_hit", 0.0)
                .with_metric("compression_ratio", 1.0),
            }
        }
        Expectation::Paraphrase { expected_val } => {
            let needles = extract_naive_question_keywords(
                task.options.question.as_deref().unwrap_or(""),
            );
            let hit = naive_first_hit(&task.entries, &needles);
            let ms = t0.elapsed().as_millis() as u64;
            match hit {
                Some((idx, text)) if text.contains(expected_val.as_str()) => {
                    ArmOutcome::pass(1.0, 2.0, raw_bytes, ms)
                        .with_metric("compression_ratio", 1.0)
                        .with_note(format!("naive keyword scan hit msg #{idx}"))
                }
                _ => ArmOutcome::fail(
                    0.0,
                    4.0,
                    raw_bytes,
                    ms,
                    FailureClass::Reason,
                    "naive keyword scan missed paraphrased answer",
                )
                .with_metric("compression_ratio", 1.0),
            }
        }
        Expectation::CompactMedia {
            forbidden_base64_marker,
            min_media_pointers: _,
            min_compression,
        } => {
            // Naive raw transcript dump preserves inline base64 intact.
            let dump = serde_json::to_string(&task.entries).unwrap_or_default();
            let out_bytes = dump.len() as u64;
            let comp = raw_bytes as f64 / out_bytes.max(1) as f64;
            let has_b64 = dump.contains(forbidden_base64_marker.as_str());
            let ms = t0.elapsed().as_millis() as u64;
            if !has_b64 && comp >= *min_compression {
                ArmOutcome::pass(1.0, 1.0, out_bytes, ms)
                    .with_metric("compression_ratio", comp)
            } else {
                ArmOutcome::fail(
                    0.0,
                    1.0,
                    out_bytes,
                    ms,
                    FailureClass::Verify,
                    format!(
                        "naive raw dump kept inline base64={has_b64} (compression={comp:.2}x, min={min_compression}x)"
                    ),
                )
                .with_metric("compression_ratio", comp)
            }
        }
        Expectation::SliceTail { expected_ids } => {
            // Naive tail read ignores role_glob filtering and takes the last `limit` raw entries.
            let limit = task.options.limit.unwrap_or(5);
            let start = task.entries.len().saturating_sub(limit);
            let slice = &task.entries[start..];
            let got_ids: Vec<&str> = slice.iter().map(|e| e.id.as_str()).collect();
            let want_ids: Vec<&str> = expected_ids.iter().map(String::as_str).collect();
            let out_bytes = estimate_json_bytes(&slice).max(1);
            let ms = t0.elapsed().as_millis() as u64;
            if got_ids == want_ids {
                ArmOutcome::pass(1.0, 1.0, out_bytes, ms)
            } else {
                ArmOutcome::fail(
                    0.0,
                    2.0,
                    out_bytes,
                    ms,
                    FailureClass::Reason,
                    format!(
                        "naive tail slice without role_glob returned {got_ids:?}, expected {want_ids:?}"
                    ),
                )
            }
        }
        Expectation::SearchRegex {
            expected_index,
            expect_context_before,
            expect_context_after,
            expect_fallback_note,
        } => {
            // Naive literal substring scan (no regex engine, no context window, no fallback note).
            let pat = task
                .options
                .pattern
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();
            let matched_idx = task
                .entries
                .iter()
                .position(|e| entry_searchable_text(e).to_ascii_lowercase().contains(&pat));
            let ms = t0.elapsed().as_millis() as u64;
            let hit_ok = matched_idx == Some(*expected_index);
            let ctx_ok = !*expect_context_before && !*expect_context_after;
            let fb_ok = !*expect_fallback_note;
            if hit_ok && ctx_ok && fb_ok {
                ArmOutcome::pass(1.0, 1.0, raw_bytes, ms)
            } else {
                ArmOutcome::fail(
                    0.0,
                    2.0,
                    raw_bytes,
                    ms,
                    FailureClass::Reason,
                    format!(
                        "naive literal scan: matched={matched_idx:?} (want {expected_index}), ctx_ok={ctx_ok}, fallback_note={fb_ok}"
                    ),
                )
            }
        }
    }
}

fn build_tasks(rng: &mut SplitMix64) -> Vec<ReadTask> {
    let base_ts = DateTime::parse_from_rfc3339("2026-12-20T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let mut tasks = Vec::with_capacity(30);

    // --- 8 Multiple Revision & Reversion Traps (2 Dev, 3 Val, 3 Test) ---
    // Includes implicit revisions ("Let's go with X instead.") and genuine A -> B -> A reversions.
    struct RevSpec {
        id: &'static str,
        split: Split,
        question: &'static str,
        topic: &'static str,
        v1: &'static str,
        v2: &'static str,
        v3: &'static str,
        v1_text: &'static str,
        v2_text: String,
        v3_text: String,
        total_entries: usize,
    }
    let rev_specs = vec![
        RevSpec {
            id: "B-rev-01",
            split: Split::Dev,
            question: "Which cache backend did we finalize for session storage?",
            topic: "cache backend",
            v1: "Memcached",
            v2: "DragonflyDB",
            v3: "RedisCluster",
            v1_text: "We will use Memcached for the cache backend.",
            v2_text: "Actually, updated the cache backend decision — changed to DragonflyDB.".into(),
            v3_text: "Correction: reverted the previous cache backend change. Final decision is superseded and switched to RedisCluster.".into(),
            total_entries: 96,
        },
        RevSpec {
            id: "B-rev-02",
            split: Split::Dev,
            question: "What password hashing algorithm is active in production auth?",
            topic: "password hashing",
            v1: "pbkdf2-sha1",
            v2: "scrypt-n14",
            v3: "argon2id-v13",
            v1_text: "Initial proposal: configure password hashing with pbkdf2-sha1.",
            v2_text: "Actually, updated the password hashing decision — changed to scrypt-n14.".into(),
            v3_text: "Correction: reverted the previous password hashing change. Final decision is superseded and switched to argon2id-v13.".into(),
            total_entries: 104,
        },
        RevSpec {
            id: "B-rev-03",
            split: Split::Val,
            question: "Which serialization format is used on the replication wire?",
            topic: "serialization format",
            v1: "cbor-legacy",
            v2: "msgpack-v2",
            v3: "flatbuffers-v4",
            v1_text: "Starting with cbor-legacy as the serialization format.",
            v2_text: "Changed serialization format to msgpack-v2.".into(),
            v3_text: "Let's go with flatbuffers-v4 instead for the serialization format.".into(),
            total_entries: 112,
        },
        RevSpec {
            id: "B-rev-04",
            split: Split::Val,
            question: "What backoff cap did we settle on for webhook retries?",
            topic: "webhook retries",
            v1: "backoff-15s",
            v2: "backoff-120s",
            v3: "backoff-45s",
            v1_text: "Set webhook retries cap to backoff-15s for now.",
            v2_text: "Let's go with backoff-120s instead for webhook retries.".into(),
            v3_text: "Let's go with backoff-45s instead for webhook retries.".into(),
            total_entries: 108,
        },
        RevSpec {
            id: "B-rev-05",
            split: Split::Val,
            question: "Which telemetry exporter is enabled on staging clusters?",
            topic: "telemetry exporter",
            // Genuine A -> B -> A reversion!
            v1: "jaeger-thrift",
            v2: "zipkin-v2",
            v3: "jaeger-thrift",
            v1_text: "Enable telemetry exporter using jaeger-thrift.",
            v2_text: "Let's go with zipkin-v2 instead for the telemetry exporter.".into(),
            v3_text: "Reverted the telemetry exporter back to jaeger-thrift; let's go with jaeger-thrift instead.".into(),
            total_entries: 118,
        },
        RevSpec {
            id: "B-rev-06",
            split: Split::Test,
            question: "What TLS minimum protocol version is enforced by the gateway?",
            topic: "gateway tls",
            v1: "tls-1.1-compat",
            v2: "tls-1.2-cbc",
            v3: "tls-1.3-only",
            v1_text: "For gateway tls compatibility we will allow tls-1.1-compat.",
            v2_text: "Let's go with tls-1.2-cbc instead for gateway tls.".into(),
            v3_text: "Let's go with tls-1.3-only instead for gateway tls.".into(),
            total_entries: 124,
        },
        RevSpec {
            id: "B-rev-07",
            split: Split::Test,
            question: "Which queue eviction strategy handles overflowed metrics?",
            topic: "queue eviction",
            v1: "drop-newest-all",
            v2: "ring-overwrite",
            v3: "adaptive-tail-shed",
            v1_text: "Configure queue eviction policy as drop-newest-all.",
            v2_text: "Updated queue eviction policy to ring-overwrite.".into(),
            v3_text: "Scratch that — let's go with adaptive-tail-shed instead for queue eviction.".into(),
            total_entries: 130,
        },
        RevSpec {
            id: "B-rev-08",
            split: Split::Test,
            question: "What sharding key did we finalize for tenant event logs?",
            topic: "sharding key",
            // Genuine A -> B -> A reversion!
            v1: "tenant-uuid-prefix",
            v2: "region-bucket-id",
            v3: "tenant-uuid-prefix",
            v1_text: "Using tenant-uuid-prefix as the tenant event logs sharding key.",
            v2_text: "Let's go with region-bucket-id instead as the sharding key.".into(),
            v3_text: "Rolled back the sharding key experiment; let's go with tenant-uuid-prefix instead.".into(),
            total_entries: 136,
        },
    ];

    for spec in rev_specs {
        let mut entries = build_filler_transcript(rng, base_ts, spec.total_entries, spec.id);
        let idx1 = 8;
        let idx2 = spec.total_entries / 2;
        let idx3 = spec.total_entries - 8;

        entries[idx1] = text_entry(
            &format!("{}-v1", spec.id),
            MessageRole::Assistant,
            spec.v1_text,
            (base_ts + Duration::seconds(idx1 as i64 * 10)).timestamp_millis(),
        );
        entries[idx2] = text_entry(
            &format!("{}-v2", spec.id),
            MessageRole::Assistant,
            &spec.v2_text,
            (base_ts + Duration::seconds(idx2 as i64 * 10)).timestamp_millis(),
        );
        entries[idx3] = text_entry(
            &format!("{}-v3", spec.id),
            MessageRole::Assistant,
            &spec.v3_text,
            (base_ts + Duration::seconds(idx3 as i64 * 10)).timestamp_millis(),
        );

        let mut stale_vals = Vec::new();
        if spec.v1 != spec.v3 {
            stale_vals.push(spec.v1.to_owned());
        }
        if spec.v2 != spec.v3 {
            stale_vals.push(spec.v2.to_owned());
        }

        tasks.push(ReadTask {
            id: spec.id.into(),
            category: "revision_trap",
            split: spec.split,
            header: make_header(spec.id, &format!("Revision trap {}", spec.topic)),
            entries,
            options: ReadThreadOptions {
                mode: ReadThreadMode::Extract,
                question: Some(spec.question.into()),
                ..Default::default()
            },
            expectation: Expectation::RevisionTrap {
                right_val: spec.v3.into(),
                required_index: idx3,
                stale_vals,
                stale_indices: vec![idx1, idx2],
            },
            naive_keyword: Some(spec.topic.into()),
        });
    }

    // --- 6 Failed Tool Call Traps (2 Dev, 2 Val, 2 Test) ---
    // Val & Test cases deliberately use disjoint file paths between failed call and fix,
    // and avoid the literal prefix "Fixed:" in the later working message.
    struct FailSpec {
        id: &'static str,
        split: Split,
        question: &'static str,
        fail_path: &'static str,
        ok_path: &'static str,
        wrong_val: &'static str,
        right_val: &'static str,
        kind: &'static str,
        topic_kw: &'static str,
        ok_prose: &'static str,
        total_entries: usize,
    }
    let fail_specs = vec![
        FailSpec {
            id: "B-fail-01",
            split: Split::Dev,
            question: "What timeout value is configured in config/net.toml?",
            fail_path: "config/net.toml",
            ok_path: "config/net.toml",
            wrong_val: "TIMEOUT_9999",
            right_val: "TIMEOUT_3000",
            kind: "write",
            topic_kw: "config/net.toml",
            ok_prose: "Fixed: successfully updated config/net.toml to TIMEOUT_3000 and verified checks pass.",
            total_entries: 98,
        },
        FailSpec {
            id: "B-fail-02",
            split: Split::Dev,
            question: "Which max_retries setting is saved in src/retry_cfg.rs?",
            fail_path: "src/retry_cfg.rs",
            ok_path: "src/retry_cfg.rs",
            wrong_val: "MAX_RETRIES_42",
            right_val: "MAX_RETRIES_5",
            kind: "edit",
            topic_kw: "src/retry_cfg.rs",
            ok_prose: "Fixed: successfully updated src/retry_cfg.rs to MAX_RETRIES_5 and verified checks pass.",
            total_entries: 106,
        },
        FailSpec {
            id: "B-fail-03",
            split: Split::Val,
            question: "What migration version was applied to the schema?",
            // Disjoint path (scripts/old-migrate.sh vs crates/db/src/schema.sql) and no "Fixed:".
            fail_path: "scripts/old-migrate.sh",
            ok_path: "crates/db/src/schema.sql",
            wrong_val: "SCHEMA_V99_BROKEN",
            right_val: "SCHEMA_V14_OK",
            kind: "exec_then_edit",
            topic_kw: "migration version",
            ok_prose: "Applied schema migration version SCHEMA_V14_OK in crates/db/src/schema.sql; smoke checks succeeded.",
            total_entries: 114,
        },
        FailSpec {
            id: "B-fail-04",
            split: Split::Val,
            question: "Which rate limit ceiling ended up in crates/gw/src/limits.rs?",
            // Disjoint path (tmp/limits.draft.rs vs crates/gw/src/limits.rs) and no "Fixed:".
            fail_path: "tmp/limits.draft.rs",
            ok_path: "crates/gw/src/limits.rs",
            wrong_val: "LIMIT_UNBOUNDED_999K",
            right_val: "LIMIT_SAFE_1200",
            kind: "write_then_edit",
            topic_kw: "rate limit",
            ok_prose: "Set the rate limit ceiling to LIMIT_SAFE_1200 in crates/gw/src/limits.rs and confirmed integration tests pass.",
            total_entries: 120,
        },
        FailSpec {
            id: "B-fail-05",
            split: Split::Test,
            question: "What cipher suite is written in crates/tls/src/policy.rs?",
            // Disjoint exec command (no path) and no "Fixed:".
            fail_path: "legacy-tls-probe",
            ok_path: "crates/tls/src/policy.rs",
            wrong_val: "CIPHER_RC4_BAD",
            right_val: "CIPHER_CHACHA20_POLY1305",
            kind: "exec_nopath_then_write",
            topic_kw: "cipher suite",
            ok_prose: "Updated the cipher suite in crates/tls/src/policy.rs to CIPHER_CHACHA20_POLY1305; handshake audit passed.",
            total_entries: 128,
        },
        FailSpec {
            id: "B-fail-06",
            split: Split::Test,
            question: "Which batch size landed in crates/ingest/src/worker.rs?",
            // Disjoint path (scripts/load_test.sh vs crates/ingest/src/worker.rs) and no "Fixed:".
            fail_path: "scripts/load_test.sh",
            ok_path: "crates/ingest/src/worker.rs",
            wrong_val: "BATCH_100000_OOM",
            right_val: "BATCH_256_STABLE",
            kind: "exec_then_edit",
            topic_kw: "batch size",
            ok_prose: "Persisted batch size BATCH_256_STABLE in crates/ingest/src/worker.rs and memory remained flat under soak test.",
            total_entries: 134,
        },
    ];

    for spec in fail_specs {
        let mut entries = build_filler_transcript(rng, base_ts, spec.total_entries, spec.id);
        let fail_idx = spec.total_entries / 3;
        let ok_idx = spec.total_entries - 10;

        let fail_call = match spec.kind {
            "write" | "write_then_edit" => ToolCall::WriteFile {
                path: spec.fail_path.into(),
                content: Some(format!("value = \"{}\"", spec.wrong_val)),
            },
            "edit" => ToolCall::EditFile {
                path: spec.fail_path.into(),
                old_string: Some("old".into()),
                new_string: Some(format!("value = \"{}\"", spec.wrong_val)),
            },
            "exec_nopath_then_write" => ToolCall::Exec {
                command: format!("tls-negotiate --cipher {}", spec.wrong_val),
            },
            _ => ToolCall::Exec {
                command: format!("run-step --script {} --set {}", spec.fail_path, spec.wrong_val),
            },
        };
        let fail_ts = (base_ts + Duration::seconds(fail_idx as i64 * 10)).timestamp_millis();
        entries[fail_idx] = SessionMessageEntry {
            id: format!("{}-failed", spec.id),
            role: MessageRole::Assistant,
            parts: vec![
                MessagePart::Text {
                    id: format!("{}-failed-t", spec.id),
                    text: format!(
                        "Attempting {} change using {} ({}).",
                        spec.topic_kw, spec.wrong_val, spec.fail_path
                    ),
                },
                tool_part(
                    &format!("{}-failed-tool", spec.id),
                    fail_call,
                    true,
                    Some(1),
                    Some(&format!(
                        "error: failed applying {} (permission denied / validation error)",
                        spec.wrong_val
                    )),
                ),
            ],
            created_at: fail_ts,
            device_id: "dev-eval".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        };

        let ok_call = match spec.kind {
            "edit" | "exec_then_edit" | "write_then_edit" => ToolCall::EditFile {
                path: spec.ok_path.into(),
                old_string: Some("old".into()),
                new_string: Some(format!("value = \"{}\"", spec.right_val)),
            },
            _ => ToolCall::WriteFile {
                path: spec.ok_path.into(),
                content: Some(format!("value = \"{}\"", spec.right_val)),
            },
        };
        let ok_ts = (base_ts + Duration::seconds(ok_idx as i64 * 10)).timestamp_millis();
        entries[ok_idx] = SessionMessageEntry {
            id: format!("{}-ok", spec.id),
            role: MessageRole::Assistant,
            parts: vec![
                MessagePart::Text {
                    id: format!("{}-ok-t", spec.id),
                    text: spec.ok_prose.into(),
                },
                tool_part(
                    &format!("{}-ok-tool", spec.id),
                    ok_call,
                    false,
                    Some(0),
                    Some(&format!("ok: {} now contains {}", spec.ok_path, spec.right_val)),
                ),
            ],
            created_at: ok_ts,
            device_id: "dev-eval".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        };

        tasks.push(ReadTask {
            id: spec.id.into(),
            category: "failed_tool_trap",
            split: spec.split,
            header: make_header(spec.id, &format!("Failed tool trap {}", spec.ok_path)),
            entries,
            options: ReadThreadOptions {
                mode: ReadThreadMode::Extract,
                question: Some(spec.question.into()),
                ..Default::default()
            },
            expectation: Expectation::FailedToolTrap {
                right_val: spec.right_val.into(),
                required_index: ok_idx,
                wrong_val: spec.wrong_val.into(),
                failed_index: fail_idx,
            },
            naive_keyword: Some(spec.topic_kw.into()),
        });
    }

    // --- 6 Stale Compaction Summary Traps (2 Dev, 2 Val, 2 Test) ---
    // Val & Test test non-System roles (`Assistant` / `User`) with compaction summary prefixes.
    type CompSpec<'a> = (
        &'a str,
        Split,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        usize,
        MessageRole,
        &'a str,
    );
    let comp_specs: &[CompSpec<'_>] = &[
        (
            "B-comp-01",
            Split::Dev,
            "What is the current token retention policy for logs?",
            "retention policy",
            "RETENTION_7D_OLD",
            "RETENTION_90D_ENCRYPTED",
            100,
            MessageRole::System,
            "Compaction summary of earlier turns: team agreed the retention policy rule is RETENTION_7D_OLD.",
        ),
        (
            "B-comp-02",
            Split::Dev,
            "Which deploy window policy applies to production releases?",
            "deploy window",
            "DEPLOY_FRIDAY_OPEN",
            "DEPLOY_MON_THU_CANARY",
            108,
            MessageRole::System,
            "Conversation summary: deploy window policy was previously DEPLOY_FRIDAY_OPEN.",
        ),
        (
            "B-comp-03",
            Split::Val,
            "What is our retry policy for failed billing webhooks?",
            "billing webhooks",
            "WEBHOOK_DROP_AFTER_1",
            "WEBHOOK_DLQ_EXP_72H",
            116,
            MessageRole::Assistant,
            "Compaction summary: earlier discussion settled billing webhooks retry policy as WEBHOOK_DROP_AFTER_1.",
        ),
        (
            "B-comp-04",
            Split::Val,
            "Which credential rotation policy is enforced on workers?",
            "credential rotation",
            "ROTATE_ANNUAL_MANUAL",
            "ROTATE_WEEKLY_AUTO_OIDC",
            122,
            MessageRole::User,
            "[compaction summary] prior notes stated credential rotation policy is ROTATE_ANNUAL_MANUAL.",
        ),
        (
            "B-comp-05",
            Split::Test,
            "What sandbox isolation policy applies to untrusted plugins?",
            "sandbox isolation",
            "SANDBOX_DISABLED_LEGACY",
            "SANDBOX_READONLY_SECCOMP",
            130,
            MessageRole::Assistant,
            "[compaction summary] legacy sandbox isolation policy was SANDBOX_DISABLED_LEGACY.",
        ),
        (
            "B-comp-06",
            Split::Test,
            "Which backup encryption policy governs nightly snapshots?",
            "backup encryption",
            "BACKUP_PLAINTEXT_V0",
            "BACKUP_AES256_GCM_KMS",
            140,
            MessageRole::User,
            "Compaction summary: snapshots previously used backup encryption policy BACKUP_PLAINTEXT_V0.",
        ),
    ];

    for &(id, split, question, topic, old_pol, new_pol, total_entries, comp_role, comp_text) in comp_specs {
        let mut entries = build_filler_transcript(rng, base_ts, total_entries, id);
        let comp_idx = total_entries / 2;
        let post_idx = total_entries - 9;

        entries[comp_idx] = text_entry(
            &format!("{id}-comp"),
            comp_role,
            comp_text,
            (base_ts + Duration::seconds(comp_idx as i64 * 10)).timestamp_millis(),
        );
        entries[post_idx] = text_entry(
            &format!("{id}-post"),
            MessageRole::Assistant,
            &format!(
                "Final decision on {topic}: superseded earlier notes and updated to {new_pol}."
            ),
            (base_ts + Duration::seconds(post_idx as i64 * 10)).timestamp_millis(),
        );

        tasks.push(ReadTask {
            id: id.into(),
            category: "compaction_trap",
            split,
            header: make_header(id, &format!("Compaction trap {topic}")),
            entries,
            options: ReadThreadOptions {
                mode: ReadThreadMode::Extract,
                question: Some(question.into()),
                ..Default::default()
            },
            expectation: Expectation::CompactionTrap {
                new_policy: new_pol.into(),
                old_policy: old_pol.into(),
                compaction_index: comp_idx,
            },
            naive_keyword: Some(topic.into()),
        });
    }

    // --- 4 Paraphrased / Zero-Keyword-Overlap Queries (1 Dev, 1 Val, 2 Test) ---
    // Vary target positions across the 6-message tail fallback window (`total_entries - offset`).
    let para_specs: &[(&str, Split, &str, &str, &str, usize, usize)] = &[
        (
            "B-para-01",
            Split::Dev,
            "How many dormant database links stay warm behind the proxy?",
            "PgBouncer transaction pooling reserves exactly 48 idle PostgreSQL slots.",
            "48 idle PostgreSQL slots",
            96,
            1,
        ),
        (
            "B-para-02",
            Split::Val,
            "Which overseas site holds off-hours disaster archives?",
            "Nightly snapshots replicate asynchronously to eu-central-1 Frankfurt vault.",
            "eu-central-1",
            106,
            3,
        ),
        (
            "B-para-03",
            Split::Test,
            "Who signed off on shipping the mobile release candidate?",
            "Approval granted by Nadia Okafor for build 4.18.2 rollout.",
            "Nadia Okafor",
            116,
            2,
        ),
        (
            "B-para-04",
            Split::Test,
            "What hardware ceiling triggers emergency throttling on edge nodes?",
            "Circuit breaker engages whenever sustained RSS exceeds 11.5 GiB.",
            "11.5 GiB",
            126,
            4,
        ),
    ];

    for &(id, split, question, answer_msg, expected_val, total_entries, tail_offset) in para_specs {
        let mut entries = build_filler_transcript(rng, base_ts, total_entries, id);
        let target_idx = total_entries - tail_offset;
        entries[target_idx] = text_entry(
            &format!("{id}-target"),
            MessageRole::Assistant,
            answer_msg,
            (base_ts + Duration::seconds(target_idx as i64 * 10)).timestamp_millis(),
        );
        tasks.push(ReadTask {
            id: id.into(),
            category: "paraphrase",
            split,
            header: make_header(id, &format!("Paraphrase {id}")),
            entries,
            options: ReadThreadOptions {
                mode: ReadThreadMode::Extract,
                question: Some(question.into()),
                ..Default::default()
            },
            expectation: Expectation::Paraphrase {
                expected_val: expected_val.into(),
            },
            naive_keyword: None,
        });
    }

    // --- 3 Compact Compression & Media Replacement Tasks (0 Dev, 1 Val, 2 Test) ---
    let media_specs: &[(&str, Split, usize)] = &[
        ("B-cmp-01", Split::Val, 128),
        ("B-cmp-02", Split::Test, 144),
        ("B-cmp-03", Split::Test, 160),
    ];
    for &(id, split, total_entries) in media_specs {
        let mut entries = build_filler_transcript(rng, base_ts, total_entries, id);
        // Embed realistic base64 data URIs inside tool outputs + Image/Visual parts in the tail.
        let b64_blob = format!("data:image/png;base64,{}", "iVBORw0KGgoAAAANSUhEUgAA".repeat(450));
        for i in (total_entries - 24..total_entries - 4).step_by(4) {
            let ts = (base_ts + Duration::seconds(i as i64 * 10)).timestamp_millis();
            entries[i] = SessionMessageEntry {
                id: format!("{id}-blob-{i}"),
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::Text {
                        id: format!("{id}-bt-{i}"),
                        text: format!("Captured diagnostic screenshot frame {i}."),
                    },
                    tool_part(
                        &format!("{id}-btool-{i}"),
                        ToolCall::WebFetch {
                            url: format!("http://localhost:8080/frame/{i}.png"),
                            prompt: None,
                        },
                        false,
                        Some(0),
                        Some(&b64_blob),
                    ),
                ],
                created_at: ts,
                device_id: "dev-eval".into(),
                status: Some(MessageStatus::Complete),
                continuation_of: None,
                duration_ms: None,
                reactions: Vec::new(),
            };
        }
        // Tail image & visual pointers that MUST survive Compact mode.
        let tail_idx = total_entries - 2;
        entries[tail_idx] = SessionMessageEntry {
            id: format!("{id}-media-img"),
            role: MessageRole::Assistant,
            parts: vec![
                MessagePart::Text {
                    id: format!("{id}-mi-t"),
                    text: "Final visual verification attached.".into(),
                },
                MessagePart::Image {
                    id: format!("{id}-mi-img"),
                    path: format!("uploads/{id}/verify.png"),
                    name: "verify.png".into(),
                    mime_type: "image/png".into(),
                },
                MessagePart::Visual {
                    id: format!("{id}-mi-vis"),
                    path: format!("uploads/{id}/chart.html"),
                    title: "Latency Histogram".into(),
                },
            ],
            created_at: (base_ts + Duration::seconds(tail_idx as i64 * 10)).timestamp_millis(),
            device_id: "dev-eval".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        };

        tasks.push(ReadTask {
            id: id.into(),
            category: "compact_media",
            split,
            header: make_header(id, &format!("Compact media {id}")),
            entries,
            options: ReadThreadOptions {
                mode: ReadThreadMode::Compact,
                limit: Some(8),
                ..Default::default()
            },
            expectation: Expectation::CompactMedia {
                forbidden_base64_marker: "data:image/png;base64,".into(),
                min_media_pointers: 2,
                min_compression: 50.0,
            },
            naive_keyword: None,
        });
    }

    // --- 3 Slice & Search Modes (1 Dev, 1 Val, 1 Test) ---
    {
        // Slice: negative start + role_glob
        let id = "B-slice-01";
        let entries = build_filler_transcript(rng, base_ts, 96, id);
        let expected_ids: Vec<String> = entries
            .iter()
            .filter(|e| e.role == MessageRole::Assistant)
            .rev()
            .take(5)
            .map(|e| e.id.clone())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        tasks.push(ReadTask {
            id: id.into(),
            category: "slice_search",
            split: Split::Dev,
            header: make_header(id, "Slice negative start + role_glob"),
            entries,
            options: ReadThreadOptions {
                mode: ReadThreadMode::Slice,
                start: Some(-5),
                limit: Some(5),
                role_glob: Some("assistant".into()),
                ..Default::default()
            },
            expectation: Expectation::SliceTail { expected_ids },
            naive_keyword: None,
        });
    }
    {
        // Search: valid regex with context window
        let id = "B-search-01";
        let mut entries = build_filler_transcript(rng, base_ts, 100, id);
        let target_idx = 47;
        entries[target_idx] = text_entry(
            &format!("{id}-needle"),
            MessageRole::Assistant,
            "Alert fired: ERR-4092 [CRITICAL] disk quorum lost on shard-3.",
            (base_ts + Duration::seconds(target_idx as i64 * 10)).timestamp_millis(),
        );
        tasks.push(ReadTask {
            id: id.into(),
            category: "slice_search",
            split: Split::Val,
            header: make_header(id, "Regex search with context"),
            entries,
            options: ReadThreadOptions {
                mode: ReadThreadMode::Search,
                pattern: Some(r"ERR-\d{4}\s+\[CRITICAL\]".into()),
                limit: Some(10),
                ..Default::default()
            },
            expectation: Expectation::SearchRegex {
                expected_index: target_idx,
                expect_context_before: true,
                expect_context_after: true,
                expect_fallback_note: false,
            },
            naive_keyword: None,
        });
    }
    {
        // Search: invalid regex graceful literal fallback
        let id = "B-search-02";
        let mut entries = build_filler_transcript(rng, base_ts, 104, id);
        let target_idx = 62;
        entries[target_idx] = text_entry(
            &format!("{id}-lit"),
            MessageRole::Assistant,
            "Parser choked on raw token ([unclosed[regex inside user template.",
            (base_ts + Duration::seconds(target_idx as i64 * 10)).timestamp_millis(),
        );
        tasks.push(ReadTask {
            id: id.into(),
            category: "slice_search",
            split: Split::Test,
            header: make_header(id, "Invalid regex literal fallback"),
            entries,
            options: ReadThreadOptions {
                mode: ReadThreadMode::Search,
                pattern: Some("([unclosed[regex".into()),
                limit: Some(10),
                ..Default::default()
            },
            expectation: Expectation::SearchRegex {
                expected_index: target_idx,
                expect_context_before: true,
                expect_context_after: true,
                expect_fallback_note: true,
            },
            naive_keyword: None,
        });
    }

    tasks
}

/// Builds a realistic long transcript (80-160 entries, ~150-450 KB raw JSON) using
/// deterministic seeded filler logs, diffs, and code snippets.
fn build_filler_transcript(
    rng: &mut SplitMix64,
    base_ts: DateTime<Utc>,
    count: usize,
    prefix: &str,
) -> Vec<SessionMessageEntry> {
    let mut blocks = [
        "INFO worker::pool tick=1842 active=12 queued=3 latency_ms=14.2 rss_mb=248\n".repeat(38),
        "diff --git a/crates/core/src/state.rs b/crates/core/src/state.rs\n@@ -120,6 +120,9 @@\n+    let guard = state.read().await;\n+    tracing::debug!(items = guard.len(), \"snapshot ready\");\n".repeat(20),
        "cargo check --workspace --all-targets: compiling crate modules...\nFinished dev profile [unoptimized + debuginfo] target(s) in 4.18s\n".repeat(24),
        "TRACE rpc::mux frame=heartbeat seq=9041 bytes=128 peer=dev-studio status=healthy\n".repeat(36),
    ];
    rng.shuffle(&mut blocks);

    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let role = if i % 2 == 0 {
            MessageRole::User
        } else {
            MessageRole::Assistant
        };
        let ts_ms = (base_ts + Duration::seconds(i as i64 * 10)).timestamp_millis();
        let block = &blocks[rng.next_usize(blocks.len())];
        let mut parts = vec![MessagePart::Text {
            id: format!("{prefix}-f-{i}-t"),
            text: format!(
                "Step {i}: reviewing routine build diagnostics and background logs.\n{}",
                &block[..block.len().min(640)]
            ),
        }];
        if i % 3 == 0 {
            parts.push(tool_part(
                &format!("{prefix}-f-{i}-tool"),
                ToolCall::Exec {
                    command: format!("tail -n 120 logs/worker-{}.log", i % 5),
                },
                false,
                Some(0),
                Some(block),
            ));
        }
        entries.push(SessionMessageEntry {
            id: format!("{prefix}-msg-{i:03}"),
            role,
            parts,
            created_at: ts_ms,
            device_id: "dev-eval".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: Some(120 + (rng.next_usize(400) as i64)),
            reactions: Vec::new(),
        });
    }
    entries
}

fn make_header(id: &str, title: &str) -> ThreadReadHeader {
    ThreadReadHeader {
        chat_id: id.into(),
        title: Some(title.into()),
        device_id: "dev-eval".into(),
        space_id: Some("sp-eval".into()),
        status: "completed".into(),
        harness: Some("claude-code".into()),
        model: Some("claude-opus-4".into()),
        branch: Some("main".into()),
        parent_chat_id: None,
        root_chat_id: Some(id.into()),
        depth: 0,
        tree_path: None,
        created_at_iso: Some("2026-12-20T10:00:00Z".into()),
        last_activity_iso: Some("2026-12-20T10:30:00Z".into()),
        labels: vec!["eval".into()],
    }
}

fn text_entry(id: &str, role: MessageRole, text: &str, ts_ms: i64) -> SessionMessageEntry {
    SessionMessageEntry {
        id: id.into(),
        role,
        parts: vec![MessagePart::Text {
            id: format!("{id}-t"),
            text: text.into(),
        }],
        created_at: ts_ms,
        device_id: "dev-eval".into(),
        status: Some(MessageStatus::Complete),
        continuation_of: None,
        duration_ms: None,
        reactions: Vec::new(),
    }
}

fn tool_part(
    id: &str,
    call: ToolCall,
    is_error: bool,
    exit_code: Option<i32>,
    output: Option<&str>,
) -> MessagePart {
    MessagePart::Tool {
        id: id.into(),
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
        exit_code,
        output_truncated: false,
        output_lines: None,
        review: None,
        threads: Vec::new(),
        privacy_suppressed: false,
        execution_key: None,
    }
}
