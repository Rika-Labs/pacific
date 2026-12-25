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
    "stale_hit_rate_upgraded",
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

    let mut base_passes = 0.0_f64;
    let mut upg_passes = 0.0_f64;
    let mut pass_weight_total = 0.0_f64;

    let all_have_results = !suites.is_empty() && suites.iter().all(|s| !s.results.is_empty());

    let (overall_token_reduction, overall_turn_reduction) = if all_have_results {
        let mut base_tok_sum = 0_u128;
        let mut upg_tok_sum = 0_u128;
        let mut base_turns_sum = 0.0_f64;
        let mut upg_turns_sum = 0.0_f64;

        for suite in &suites {
            for r in &suite.results {
                if r.baseline.passed {
                    base_passes += 1.0;
                }
                if r.upgraded.passed {
                    upg_passes += 1.0;
                }
                pass_weight_total += 1.0;
                base_tok_sum += r.baseline.estimated_tokens as u128;
                upg_tok_sum += r.upgraded.estimated_tokens as u128;
                base_turns_sum += r.baseline.turns;
                upg_turns_sum += r.upgraded.turns;
            }
        }

        let tok_red = if base_tok_sum == 0 {
            0.0
        } else {
            (base_tok_sum as f64 - upg_tok_sum as f64) / (base_tok_sum as f64)
        };
        let turn_red = if base_turns_sum <= 0.0 {
            0.0
        } else {
            (base_turns_sum - upg_turns_sum) / base_turns_sum
        };
        (tok_red, turn_red)
    } else {
        let mut tok_red_weighted = 0.0_f64;
        let mut turn_red_weighted = 0.0_f64;
        for suite in &suites {
            let w = suite.stats.total_trials as f64;
            base_passes += suite.stats.baseline_pass_rate * w;
            upg_passes += suite.stats.upgraded_pass_rate * w;
            tok_red_weighted += suite.stats.token_reduction * w;
            turn_red_weighted += suite.stats.turn_reduction * w;
            pass_weight_total += w;
        }
        if pass_weight_total > 0.0 {
            (
                tok_red_weighted / pass_weight_total,
                turn_red_weighted / pass_weight_total,
            )
        } else {
            (0.0, 0.0)
        }
    };

    let overall_baseline_pass_rate = if pass_weight_total > 0.0 {
        base_passes / pass_weight_total
    } else {
        0.0
    };
    let overall_upgraded_pass_rate = if pass_weight_total > 0.0 {
        upg_passes / pass_weight_total
    } else {
        0.0
    };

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
        overall_baseline_pass_rate,
        overall_upgraded_pass_rate,
        overall_token_reduction,
        overall_turn_reduction,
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

fn clean_zero_gain(val: f64) -> f64 {
    if val.abs() < 0.0005 { 0.0 } else { val }
}

fn fmt_pct(frac: f64) -> String {
    format!("{:.1}%", clean_zero_pct(frac * 100.0))
}

fn fmt_signed_pct(frac: f64) -> String {
    let pct = clean_zero_pct(frac * 100.0);
    if pct == 0.0 {
        "0.0%".to_owned()
    } else {
        format!("{pct:+.1}%")
    }
}

/// Format a reduction fraction (`(base - upg) / base`) as a signed change (`(upg - base) / base`).
fn fmt_delta_from_reduction(reduction: f64) -> String {
    fmt_signed_pct(-reduction)
}

fn fmt_p_value(p: f64) -> String {
    if !p.is_finite() {
        "n/a".to_owned()
    } else if p > 0.0 && p < 0.0001 {
        format!("{p:.2e}")
    } else {
        format!("{p:.4}")
    }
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
    let overall_delta = report.overall_upgraded_pass_rate - report.overall_baseline_pass_rate;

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
    let _ = writeln!(
        out,
        "| Overall Pass Rate | {} -> {} ({}) |",
        fmt_pct(report.overall_baseline_pass_rate),
        fmt_pct(report.overall_upgraded_pass_rate),
        fmt_signed_pct(overall_delta)
    );
    let _ = writeln!(
        out,
        "| Overall Token Reduction | {} |",
        fmt_pct(report.overall_token_reduction)
    );
    let _ = writeln!(
        out,
        "| Overall Turn Reduction | {} |",
        fmt_pct(report.overall_turn_reduction)
    );
    let _ = writeln!(
        out,
        "| Strict Gates Passed | `{}/{}` |\n",
        report.passed_gates, report.total_gates
    );

    // 2. Per-Suite Comparison Table
    let _ = writeln!(out, "## Per-Suite Comparison\n");
    let _ = writeln!(
        out,
        "| Suite | Tasks | Base Pass | Upg Pass | Delta (95% CI) | McNemar p | Gain g | Test Split | Flip % | Tok Δ | Turn Δ | Gates |"
    );
    let _ = writeln!(
        out,
        "| --- | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );

    for suite in &report.suites {
        let s = &suite.stats;
        let passed = suite.gates.iter().filter(|g| g.passed).count();
        let total = suite.gates.len();
        let delta_ci = format!(
            "{} ([{}, {}])",
            fmt_signed_pct(s.delta_pass_rate),
            fmt_signed_pct(s.ci95_low),
            fmt_signed_pct(s.ci95_high)
        );
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {:.3} | {} | {} | {} | {} | {}/{} |",
            escape_cell(&suite.suite_name),
            s.task_count,
            fmt_pct(s.baseline_pass_rate),
            fmt_pct(s.upgraded_pass_rate),
            delta_ci,
            fmt_p_value(s.mcnemar_p_value),
            clean_zero_gain(s.normalized_gain),
            fmt_pct(s.test_split_pass_rate),
            fmt_pct(s.rerun_flip_rate),
            fmt_delta_from_reduction(s.token_reduction),
            fmt_delta_from_reduction(s.turn_reduction),
            passed,
            total
        );
    }
    let _ = writeln!(
        out,
        "\n*Note: Negative `Tok Δ` / `Turn Δ` indicates a reduction relative to baseline.*\n"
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

    // 5. 6-Class Failure Fingerprint Summary (only when upgraded failures exist)
    let mut totals_by_class: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_failures = 0usize;
    for suite in &report.suites {
        for (cls, &count) in &suite.stats.upgraded_failures {
            if count > 0 {
                *totals_by_class.entry(cls.clone()).or_default() += count;
                total_failures += count;
            }
        }
    }

    if total_failures > 0 {
        let _ = writeln!(out, "## Failure Fingerprint Summary (Upgraded Arm)\n");
        let _ = writeln!(
            out,
            "Total upgraded failures across campaign: **{total_failures}**\n"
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
            let suite_total: usize = suite.stats.upgraded_failures.values().sum();
            if suite_total == 0 {
                continue;
            }
            let breakdown = suite
                .stats
                .upgraded_failures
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
    use crate::types::PairedStats;

    #[test]
    fn mcnemar_exact_two_sided_matches_analytical_values() {
        // b=10, c=0 => 2 * (0.5)^10 = 2 / 1024 = 0.001953125
        let p_10_0 = stats::mcnemar_exact_two_sided(10, 0);
        assert!(
            (p_10_0 - (2.0 / 1024.0)).abs() < 1e-12,
            "expected 2/1024 = 0.001953125, got {p_10_0}"
        );

        // Symmetric cases
        assert_eq!(stats::mcnemar_exact_two_sided(0, 0), 1.0);
        assert!((stats::mcnemar_exact_two_sided(5, 5) - 1.0).abs() < 1e-12);
        assert_eq!(
            stats::mcnemar_exact_two_sided(0, 10),
            stats::mcnemar_exact_two_sided(10, 0)
        );

        // Large n=500 must not overflow or produce NaN
        let p_large_balanced = stats::mcnemar_exact_two_sided(250, 250);
        assert!(p_large_balanced.is_finite());
        assert!((p_large_balanced - 1.0).abs() < 1e-6);

        let p_large_skewed = stats::mcnemar_exact_two_sided(500, 0);
        assert!(p_large_skewed.is_finite());
        assert!((0.0..1e-100).contains(&p_large_skewed));
    }

    #[test]
    fn paired_bootstrap_ci_is_deterministic_and_bounded() {
        let positives = vec![0.2, 0.3, 0.4, 0.25, 0.35, 0.5, 0.15, 0.45];
        let (lo1, hi1) = stats::paired_bootstrap_ci(&positives, 2_000, 0xABCD_1234);
        let (lo2, hi2) = stats::paired_bootstrap_ci(&positives, 2_000, 0xABCD_1234);
        assert_eq!((lo1, hi1), (lo2, hi2), "bootstrap must be bit-exact deterministic");
        assert!(lo1 > 0.0, "all positive deltas should have lo > 0, got {lo1}");
        assert!(lo1 <= hi1);
        assert!(hi1 <= 0.5);

        let identical = vec![0.42; 20];
        let (lo_eq, hi_eq) = stats::paired_bootstrap_ci(&identical, 2_000, 99);
        assert!(
            (lo_eq - hi_eq).abs() < 1e-12 && (lo_eq - 0.42).abs() < 1e-12,
            "identical deltas should yield lo == hi == 0.42, got ({lo_eq}, {hi_eq})"
        );
    }

    #[test]
    fn normalized_gain_and_cace_formulas() {
        assert!((stats::normalized_gain(0.6, 0.9) - 0.75).abs() < 1e-12);
        assert!((stats::normalized_gain(0.5, 0.5) - 0.0).abs() < 1e-12);
        assert_eq!(stats::normalized_gain(1.0, 1.0), 1.0);
        assert_eq!(stats::normalized_gain(1.0, 0.9), -1.0);

        // P(pass | adherent) = 9/10 = 0.9, P(pass | non-adherent) = 1/5 = 0.2 => 0.7
        assert!((stats::compute_cace(9, 10, 1, 5) - 0.7).abs() < 1e-12);
        assert_eq!(stats::compute_cace(0, 0, 0, 0), 0.0);
    }

    fn synthetic_suite(
        id: &str,
        name: &str,
        gates: Vec<GateCheck>,
        extra_metrics: BTreeMap<String, f64>,
        upgraded_failures: BTreeMap<String, usize>,
    ) -> SuiteEvaluation {
        let all_gates_passed = gates.iter().all(|g| g.passed);
        SuiteEvaluation {
            suite_id: id.to_owned(),
            suite_name: name.to_owned(),
            description: format!("Synthetic {name} evaluation"),
            results: Vec::new(),
            stats: PairedStats {
                task_count: 40,
                total_trials: 120,
                baseline_pass_rate: 0.55,
                upgraded_pass_rate: 0.95,
                baseline_mean_score: 0.60,
                upgraded_mean_score: 0.96,
                delta_pass_rate: 0.40,
                ci95_low: 0.25,
                ci95_high: 0.55,
                mcnemar_p_value: 2.0 / 1024.0,
                discordant_upgraded_wins: 10,
                discordant_baseline_wins: 0,
                normalized_gain: stats::normalized_gain(0.55, 0.95),
                rerun_flip_rate: 0.0,
                test_split_pass_rate: 0.94,
                token_reduction: 0.625,
                turn_reduction: 0.50,
                upgraded_failures,
            },
            gates,
            all_gates_passed,
            extra_metrics,
        }
    }

    #[test]
    fn render_markdown_scorecard_all_pass_and_failing_gate() {
        let mut extra = BTreeMap::new();
        extra.insert("stale_hit_rate_upgraded".to_owned(), 0.0);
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
        assert!(pass_md.contains("stale_hit_rate_upgraded"));
        assert!(pass_md.contains("mean_compression_ratio"));
        assert!(pass_md.contains("harness_tax_ratio"));
        assert!(pass_md.contains("prefix_cache_stability"));
        assert!(pass_md.contains("-62.5%"));
        assert!(pass_md.contains("-50.0%"));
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
    fn pct_formatting_never_emits_negative_zero_and_preserves_small_gain() {
        for v in [-0.0, -0.00001, -0.0004, -0.00049, 0.00049] {
            assert_eq!(fmt_pct(v), "0.0%", "fmt_pct({v})");
            assert_eq!(fmt_signed_pct(v), "0.0%", "fmt_signed_pct({v})");
            assert_eq!(
                fmt_delta_from_reduction(v),
                "0.0%",
                "fmt_delta_from_reduction({v})"
            );
        }
        assert_eq!(fmt_signed_pct(-0.00051), "-0.1%");
        assert_eq!(fmt_delta_from_reduction(0.00051), "-0.1%");
        assert_eq!(format!("{:.3}", clean_zero_gain(-0.0001)), "0.000");
        assert_eq!(format!("{:.3}", clean_zero_gain(0.04)), "0.040");
    }

    #[test]
    fn splitmix_next_usize_bounds_and_paired_stats_edge_cases() {
        use crate::types::{ArmOutcome, PairedTaskResult, Split};
        use pacific_proto::FailureClass;

        let mut rng = stats::SplitMix64::new(0x1234_5678_9ABC_DEF0);
        for bound in [0, 1, 2, 3, 7, 13, 100] {
            for _ in 0..500 {
                let v = rng.next_usize(bound);
                if bound <= 1 {
                    assert_eq!(v, 0);
                } else {
                    assert!(v < bound, "value {v} out of bounds for {bound}");
                }
            }
        }

        // Even K=2 ties must be skipped from discordant pairs, no Test split yields 0.0,
        // and failure_class: None is bucketed under "unclassified".
        let make_trial = |task_id: &str, run_index: usize, base_pass: bool, upg_pass: bool, fc: Option<FailureClass>| {
            let baseline = if base_pass {
                ArmOutcome::pass(1.0, 1.0, 100, 1)
            } else {
                ArmOutcome::fail(0.0, 2.0, 200, 1, FailureClass::Reason, "base fail")
            };
            let upgraded = if upg_pass {
                ArmOutcome::pass(1.0, 1.0, 50, 1)
            } else {
                ArmOutcome {
                    passed: false,
                    score: 0.0,
                    turns: 1.0,
                    estimated_tokens: 13,
                    payload_bytes: 50,
                    latency_ms: 1,
                    failure_class: fc,
                    adherence: None,
                    metrics: BTreeMap::new(),
                    note: "upg fail".to_owned(),
                }
            };
            PairedTaskResult {
                suite: "test".to_owned(),
                task_id: task_id.to_owned(),
                category: "cat".to_owned(),
                split: Split::Dev,
                run_index,
                baseline,
                upgraded,
            }
        };

        let results = vec![
            // Task t1: base ties 1/2 (0.5), upg passes 2/2 (1.0) -> skipped!
            make_trial("t1", 0, true, true, None),
            make_trial("t1", 1, false, true, None),
            // Task t2: base passes 2/2 (1.0), upg ties 1/2 (0.5) -> skipped!
            make_trial("t2", 0, true, true, None),
            make_trial("t2", 1, true, false, None),
            // Task t3: base fails 0/2 (0.0), upg passes 2/2 (1.0) -> discordant upgraded win!
            make_trial("t3", 0, false, true, None),
            make_trial("t3", 1, false, true, None),
            // Task t4: base passes 2/2 (1.0), upg fails 0/2 (0.0) with typed + None classes
            make_trial("t4", 0, true, false, Some(FailureClass::Verify)),
            make_trial("t4", 1, true, false, None),
        ];

        let st = stats::compute_paired_stats(&results, 42);
        assert_eq!(st.discordant_upgraded_wins, 1, "t1/t2 ties must be skipped");
        assert_eq!(st.discordant_baseline_wins, 1, "t1/t2 ties must be skipped");
        assert_eq!(st.test_split_pass_rate, 0.0, "empty Test split must return 0.0, not upgraded_pass_rate");
        assert_eq!(st.upgraded_failures.get("unclassified"), Some(&2));
        assert_eq!(st.upgraded_failures.get("verify"), Some(&1));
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
