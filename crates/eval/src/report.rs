//! Campaign runner and publication-grade Markdown scorecard reporter for `pacific-eval`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::{Result, bail};

use crate::suites::{coord, discover, external, nest_rlm, read_thread, tool_mode};
use crate::types::{CampaignReport, EvalConfig, GateCheck, SuiteEvaluation};

/// Canonical ordering of the 6 strict evaluation suites (A -> F).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SuiteId {
    Discover,
    ReadThread,
    ToolMode,
    NestRlm,
    Coord,
    External,
}

impl SuiteId {
    const ALL: [Self; 6] = [
        Self::Discover,
        Self::ReadThread,
        Self::ToolMode,
        Self::NestRlm,
        Self::Coord,
        Self::External,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Discover => "discover",
            Self::ReadThread => "read_thread",
            Self::ToolMode => "tool_mode",
            Self::NestRlm => "nest_rlm",
            Self::Coord => "coord",
            Self::External => "external",
        }
    }

    fn from_filter(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "discover" | "discoverbench" => Some(Self::Discover),
            "read_thread" | "readthreadbench" => Some(Self::ReadThread),
            "tool_mode" | "toolmodebench" => Some(Self::ToolMode),
            "nest_rlm" | "nestrlmbench" => Some(Self::NestRlm),
            "coord" | "coordbench" => Some(Self::Coord),
            "external" | "externalbench" | "externalbench & harness-tax gate" => {
                Some(Self::External)
            }
            _ => None,
        }
    }

    async fn run(self, runs: usize, base_seed: u64) -> Result<SuiteEvaluation> {
        match self {
            Self::Discover => discover::run_suite(runs, base_seed).await,
            Self::ReadThread => read_thread::run_suite(runs, base_seed).await,
            Self::ToolMode => tool_mode::run_suite(runs, base_seed).await,
            Self::NestRlm => nest_rlm::run_suite(runs, base_seed).await,
            Self::Coord => coord::run_suite(runs, base_seed).await,
            Self::External => external::run_suite(runs, base_seed).await,
        }
    }
}

/// Highlighted suite-level metrics rendered first in the scorecard.
const PRIORITY_EXTRA_METRICS: &[&str] = &[
    "stale_hit_rate",
    "mean_compression_ratio",
    "sandbox_containment",
    "cascade_cancel_orphans",
    "cace",
    "blind_verifier_author_leakage",
    "harness_tax_ratio",
    "prefix_cache_stability",
];

/// Canonical 6-class failure taxonomy keys matching `pacific_proto::FailureClass` serde names.
const CANONICAL_FAILURE_CLASSES: &[&str] = &[
    "reason",
    "verify",
    "time",
    "max_turns",
    "hang",
    "error",
];

fn resolve_suites(filters: &[String]) -> Result<Vec<SuiteId>> {
    if filters.is_empty() {
        return Ok(SuiteId::ALL.to_vec());
    }

    let mut selected = Vec::new();
    for raw in filters {
        let Some(id) = SuiteId::from_filter(raw) else {
            bail!(
                "unknown suite filter {:?}; valid ids are: {}",
                raw,
                SuiteId::ALL
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        };
        if !selected.contains(&id) {
            selected.push(id);
        }
    }

    // Preserve canonical A -> F ordering.
    Ok(SuiteId::ALL
        .into_iter()
        .filter(|id| selected.contains(id))
        .collect())
}

fn aggregate_campaign(config: &EvalConfig, suites: Vec<SuiteEvaluation>) -> CampaignReport {
    let total_unique_tasks: usize = suites.iter().map(|s| s.stats.task_count).sum();
    let total_trials: usize = suites.iter().map(|s| s.stats.total_trials).sum();

    let passed: f64 = suites.iter().map(|s| s.stats.pass_rate * s.stats.total_trials as f64).sum();
    let pass_rate = if total_trials == 0 { 0.0 } else { passed / total_trials as f64 };

    let total_gates: usize = suites.iter().map(|s| s.gates.len()).sum();
    let passed_gates: usize = suites
        .iter()
        .map(|s| s.gates.iter().filter(|g| g.passed).count())
        .sum();
    let all_gates_passed = !suites.is_empty()
        && suites
            .iter()
            .all(|s| s.all_gates_passed && s.gates.iter().all(|g| g.passed));

    CampaignReport {
        runs: config.runs,
        seed: config.seed,
        strict: config.strict,
        total_unique_tasks,
        total_trials,
        suites,
        pass_rate,
        total_gates,
        passed_gates,
        all_gates_passed,
    }
}

/// Run the selected evaluation suites with the given configuration and aggregate a campaign report.
pub async fn run_campaign(config: &EvalConfig) -> Result<CampaignReport> {
    if config.runs < 1 {
        bail!("evaluation campaign requires runs >= 1, got {}", config.runs);
    }
    if config.strict && config.runs < 3 {
        bail!(
            "strict evaluation mode requires runs >= 3 for rerun flip-rate and statistical rigor, got {}",
            config.runs
        );
    }

    let selected = resolve_suites(&config.suites)?;
    let mut evaluations = Vec::with_capacity(selected.len());
    for suite_id in selected {
        let eval = suite_id.run(config.runs, config.seed).await?;
        evaluations.push(eval);
    }

    Ok(aggregate_campaign(config, evaluations))
}

fn clean_zero_pct(pct: f64) -> f64 {
    if pct.abs() < 0.05 { 0.0 } else { pct }
}

fn fmt_pct(frac: f64) -> String {
    format!("{:.1}%", clean_zero_pct(frac * 100.0))
}

fn fmt_scalar(v: f64) -> String {
    if !v.is_finite() {
        return format!("{v}");
    }
    if v == 0.0 {
        "0".to_owned()
    } else if v.abs() < 1e-4 {
        format!("{v:.2e}")
    } else if (v - v.round()).abs() < 1e-9 && v.abs() < 1e9 {
        format!("{:.0}", v.round())
    } else {
        format!("{v:.4}")
    }
}

fn escape_cell(text: &str) -> String {
    text.replace('|', "\\|")
}

fn render_gate_line(out: &mut String, gate: &GateCheck) {
    let badge = if gate.passed { "PASS" } else { "FAIL" };
    let _ = write!(
        out,
        "- [{badge}] **{}**: `{}` {} `{}`",
        gate.name,
        fmt_scalar(gate.observed),
        gate.comparator,
        fmt_scalar(gate.threshold)
    );
    if !gate.detail.is_empty() {
        let _ = write!(out, " — {}", gate.detail);
    }
    out.push('\n');
}

/// Render a publication-grade Markdown scorecard summarizing a `CampaignReport`.
pub fn render_markdown_scorecard(report: &CampaignReport) -> String {
    let mut out = String::new();
    let verdict = if report.all_gates_passed {
        "PASS"
    } else {
        "FAIL"
    };

    let _ = writeln!(out, "# Pacific Eval — Hill-Climbing Scorecard\n");

    // 1. Executive Summary
    let _ = writeln!(out, "## Executive Summary\n");
    let _ = writeln!(out, "| Metric | Value |");
    let _ = writeln!(out, "| --- | --- |");
    let _ = writeln!(out, "| Verdict | **{verdict}** |");
    let _ = writeln!(out, "| Strict Mode | `{}` |", report.strict);
    let _ = writeln!(out, "| Runs (K) | `{}` |", report.runs);
    let _ = writeln!(out, "| Base Seed | `0x{:016x}` |", report.seed);
    let _ = writeln!(out, "| Suites Run | `{}` |", report.suites.len());
    let _ = writeln!(out, "| Unique Tasks | `{}` |", report.total_unique_tasks);
    let _ = writeln!(out, "| Total Trials | `{}` |", report.total_trials);
    let _ = writeln!(out, "| Pass Rate | {} |", fmt_pct(report.pass_rate));
    let _ = writeln!(
        out,
        "| Strict Gates Passed | `{}/{}` |\n",
        report.passed_gates, report.total_gates
    );

    // 2. Per-suite results
    let _ = writeln!(out, "## Suites\n");
    let _ = writeln!(out, "| Suite | Tasks | Pass | Test Split | Flip % | Gates |");
    let _ = writeln!(out, "| --- | ---: | ---: | ---: | ---: | ---: |");
    for suite in &report.suites {
        let s = &suite.stats;
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {}/{} |",
            escape_cell(&suite.suite_name),
            s.task_count,
            fmt_pct(s.pass_rate),
            fmt_pct(s.test_split_pass_rate),
            fmt_pct(s.rerun_flip_rate),
            suite.gates.iter().filter(|g| g.passed).count(),
            suite.gates.len()
        );
    }
    let _ = writeln!(
        out,
        "\n*These suites test the current build only. `scripts/eval/live-ab.sh` compares it with an earlier one.*\n"
    );

    // 3. Detailed Strict Gate Breakdown
    let _ = writeln!(out, "## Strict Gate Breakdown\n");
    for suite in &report.suites {
        let passed = suite.gates.iter().filter(|g| g.passed).count();
        let total = suite.gates.len();
        let suite_verdict = if suite.all_gates_passed && passed == total {
            "PASS"
        } else {
            "FAIL"
        };
        let _ = writeln!(
            out,
            "### {} (`{}`) — {} ({}/{})\n",
            suite.suite_name, suite.suite_id, suite_verdict, passed, total
        );
        if !suite.description.is_empty() {
            let _ = writeln!(out, "{}\n", suite.description);
        }
        if suite.gates.is_empty() {
            let _ = writeln!(out, "- *(no gates configured)*");
        } else {
            for gate in &suite.gates {
                render_gate_line(&mut out, gate);
            }
        }
        out.push('\n');
    }

    // 4. Extra Suite Metrics
    if report.suites.iter().any(|s| !s.extra_metrics.is_empty()) {
        let _ = writeln!(out, "## Extra Suite Metrics\n");
        let _ = writeln!(out, "| Suite | Metric | Value |");
        let _ = writeln!(out, "| --- | --- | ---: |");
        for suite in &report.suites {
            if suite.extra_metrics.is_empty() {
                continue;
            }
            for &key in PRIORITY_EXTRA_METRICS {
                if let Some(&val) = suite.extra_metrics.get(key) {
                    let _ = writeln!(
                        out,
                        "| {} | `{}` | {} |",
                        escape_cell(&suite.suite_name),
                        key,
                        fmt_scalar(val)
                    );
                }
            }
            for (key, &val) in &suite.extra_metrics {
                if !PRIORITY_EXTRA_METRICS.contains(&key.as_str()) {
                    let _ = writeln!(
                        out,
                        "| {} | `{}` | {} |",
                        escape_cell(&suite.suite_name),
                        key,
                        fmt_scalar(val)
                    );
                }
            }
        }
        out.push('\n');
    }

    // 5. 6-Class Failure Fingerprint Summary (only when there are failures)
    let mut totals_by_class: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_failures = 0usize;
    for suite in &report.suites {
        for (cls, &count) in &suite.stats.failures {
            if count > 0 {
                *totals_by_class.entry(cls.clone()).or_default() += count;
                total_failures += count;
            }
        }
    }

    if total_failures > 0 {
        let _ = writeln!(out, "## Failure Fingerprint Summary\n");
        let _ = writeln!(
            out,
            "Total failures: **{total_failures}**\n"
        );
        let _ = writeln!(out, "| Failure Class | Count | Share |");
        let _ = writeln!(out, "| --- | ---: | ---: |");
        for &cls in CANONICAL_FAILURE_CLASSES {
            let count = totals_by_class.get(cls).copied().unwrap_or(0);
            let share = count as f64 / total_failures as f64;
            let _ = writeln!(out, "| `{cls}` | {count} | {} |", fmt_pct(share));
        }
        for (cls, &count) in &totals_by_class {
            if !CANONICAL_FAILURE_CLASSES.contains(&cls.as_str()) {
                let share = count as f64 / total_failures as f64;
                let _ = writeln!(out, "| `{cls}` | {count} | {} |", fmt_pct(share));
            }
        }

        let _ = writeln!(out, "\n### Failures by Suite\n");
        for suite in &report.suites {
            let suite_total: usize = suite.stats.failures.values().sum();
            if suite_total == 0 {
                continue;
            }
            let breakdown = suite
                .stats
                .failures
                .iter()
                .filter(|(_, count)| **count > 0)
                .map(|(cls, count)| format!("`{cls}`={count}"))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(
                out,
                "- **{}** ({suite_total}): {breakdown}",
                suite.suite_name
            );
        }
        out.push('\n');
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats;
    use crate::types::SuiteStats;

    #[test]
    fn cace_is_the_pass_rate_gap_between_adherent_and_other_runs() {
        assert!((stats::compute_cace(9, 10, 1, 5) - 0.7).abs() < 1e-12);
        assert_eq!(stats::compute_cace(0, 0, 0, 0), 0.0);
    }

    fn synthetic_suite(
        id: &str,
        name: &str,
        gates: Vec<GateCheck>,
        extra_metrics: BTreeMap<String, f64>,
        failures: BTreeMap<String, usize>,
    ) -> SuiteEvaluation {
        let all_gates_passed = gates.iter().all(|g| g.passed);
        SuiteEvaluation {
            suite_id: id.to_owned(),
            suite_name: name.to_owned(),
            description: format!("Synthetic {name} evaluation"),
            results: Vec::new(),
            stats: SuiteStats {
                task_count: 40,
                total_trials: 120,
                pass_rate: 0.95,
                rerun_flip_rate: 0.0,
                test_split_pass_rate: 0.94,
                failures,
            },
            gates,
            all_gates_passed,
            extra_metrics,
        }
    }

    #[test]
    fn render_markdown_scorecard_all_pass_and_failing_gate() {
        let mut extra = BTreeMap::new();
        extra.insert("stale_hit_rate".to_owned(), 0.0);
        extra.insert("mean_compression_ratio".to_owned(), 64.0);
        extra.insert("harness_tax_ratio".to_owned(), 0.12);
        extra.insert("prefix_cache_stability".to_owned(), 1.0);

        let passing_suite = synthetic_suite(
            "discover",
            "DiscoverBench",
            vec![GateCheck::gte("recall_at_5", 0.95, 0.90, "meets recall bar")],
            extra.clone(),
            BTreeMap::new(),
        );
        let pass_cfg = EvalConfig::default();
        let pass_report = aggregate_campaign(&pass_cfg, vec![passing_suite]);
        let pass_md = render_markdown_scorecard(&pass_report);

        assert!(pass_md.contains("| Verdict | **PASS** |"));
        assert!(pass_md.contains("| Strict Gates Passed | `1/1` |"));
        assert!(pass_md.contains("DiscoverBench"));
        assert!(pass_md.contains("[PASS] **recall_at_5**"));
        assert!(pass_md.contains("stale_hit_rate"));
        assert!(pass_md.contains("mean_compression_ratio"));
        assert!(pass_md.contains("harness_tax_ratio"));
        assert!(pass_md.contains("prefix_cache_stability"));
        assert!(pass_md.contains("| Pass Rate | 95.0% |"));
        assert!(!pass_md.contains("## Failure Fingerprint Summary"));

        let max_turns_key = serde_json::to_value(pacific_proto::FailureClass::MaxTurns)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned();
        let mut failures = BTreeMap::new();
        failures.insert("verify".to_owned(), 2);
        failures.insert(max_turns_key.clone(), 1);
        let failing_suite = synthetic_suite(
            "coord",
            "CoordBench",
            vec![
                GateCheck::eq_zero("cascade_cancel_orphans", 1.0, "orphan task leaked"),
                GateCheck::gte("cace", 0.80, 0.50, "strong adherence effect"),
            ],
            extra,
            failures,
        );
        let fail_report = aggregate_campaign(&pass_cfg, vec![failing_suite]);
        assert!(!fail_report.all_gates_passed);
        assert_eq!(fail_report.passed_gates, 1);
        assert_eq!(fail_report.total_gates, 2);

        let fail_md = render_markdown_scorecard(&fail_report);
        assert!(fail_md.contains("| Verdict | **FAIL** |"));
        assert!(fail_md.contains("| Strict Gates Passed | `1/2` |"));
        assert!(fail_md.contains("[FAIL] **cascade_cancel_orphans**"));
        assert!(fail_md.contains("orphan task leaked"));
        assert!(fail_md.contains("## Failure Fingerprint Summary"));
        assert!(fail_md.contains("`verify` | 2 |"));
        assert!(!pass_md.contains(&format!("`{max_turns_key}`")));
        assert!(fail_md.contains(&format!("`{max_turns_key}` | 1 |")));
    }

    #[test]
    fn splitmix_stays_in_bounds() {
        let mut rng = stats::SplitMix64::new(0x1234_5678_9ABC_DEF0);
        for bound in [0, 1, 2, 3, 7, 13, 100] {
            for _ in 0..500 {
                assert!(rng.next_usize(bound) < bound.max(1));
            }
        }
    }

    #[test]
    fn stats_count_flips_splits_and_unclassified_failures() {
        use crate::types::{ArmOutcome, Split, TaskResult};
        use pacific_proto::FailureClass;

        let trial = |task_id: &str, run_index, outcome: ArmOutcome| TaskResult {
            suite: "test".into(),
            task_id: task_id.into(),
            category: "cat".into(),
            split: Split::Dev,
            run_index,
            outcome,
        };
        let pass = || ArmOutcome::pass(1.0, 1.0, 50, 1);
        let fail = || ArmOutcome::fail(0.0, 1.0, 50, 1, FailureClass::Verify, "no");
        let st = stats::compute_stats(&[
            trial("steady", 0, pass()),
            trial("steady", 1, pass()),
            trial("flips", 0, pass()),
            trial("flips", 1, ArmOutcome { failure_class: None, ..fail() }),
            trial("fails", 0, fail()),
            trial("fails", 1, fail()),
        ]);
        assert_eq!((st.task_count, st.total_trials), (3, 6));
        assert_eq!(st.pass_rate, 0.5);
        assert!((st.rerun_flip_rate - 1.0 / 3.0).abs() < 1e-12);
        assert_eq!(st.test_split_pass_rate, 0.0, "no Test trials must not borrow dev's rate");
        assert_eq!(st.failures, BTreeMap::from([("unclassified".to_owned(), 1), ("verify".to_owned(), 2)]));
    }

    #[tokio::test]
    async fn run_campaign_validates_config_and_suite_filters() {
        let zero_runs = EvalConfig {
            runs: 0,
            strict: false,
            ..EvalConfig::default()
        };
        assert!(run_campaign(&zero_runs).await.is_err());

        let strict_low_runs = EvalConfig {
            runs: 2,
            strict: true,
            ..EvalConfig::default()
        };
        let err = run_campaign(&strict_low_runs).await.unwrap_err().to_string();
        assert!(err.contains("runs >= 3"), "unexpected error: {err}");

        let bad_suite = EvalConfig {
            runs: 3,
            strict: true,
            suites: vec!["nonexistent_suite".to_owned()],
            ..EvalConfig::default()
        };
        let err = run_campaign(&bad_suite).await.unwrap_err().to_string();
        assert!(err.contains("unknown suite"), "unexpected error: {err}");

        // Case-insensitive short id and full suite name resolution.
        let resolved = resolve_suites(&[
            "ExternalBench".to_owned(),
            "DISCOVER".to_owned(),
            "discoverbench".to_owned(),
            "read_thread".to_owned(),
        ])
        .unwrap();
        assert_eq!(
            resolved,
            vec![SuiteId::Discover, SuiteId::ReadThread, SuiteId::External]
        );
    }
}
