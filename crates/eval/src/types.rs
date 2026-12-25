//! Shared data model for Pacific's strict 6-suite evaluation & hill-climbing harness.

use std::collections::BTreeMap;

use pacific_proto::{AdherenceReport, FailureClass};
use serde::{Deserialize, Serialize};

/// Dataset partition for leak-free evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Split {
    Dev,
    Val,
    Test,
}

impl Split {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Val => "val",
            Self::Test => "test",
        }
    }
}

/// Configuration for running an evaluation campaign.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalConfig {
    /// Number of independent seeded repeats (`K >= 3` required in strict mode).
    pub runs: usize,
    /// Base RNG seed; run `r` derives a deterministic seed from `seed ^ r`.
    pub seed: u64,
    /// When true, requires `runs >= 3` and any failed strict gate causes a non-zero exit / error.
    pub strict: bool,
    /// Optional subset of suite names (empty means all 6 suites).
    pub suites: Vec<String>,
}

impl Default for EvalConfig {
    fn default() -> Self {
        Self {
            runs: 3,
            seed: 0x5041_4349_4649_4301, // "PACIFIC\x01"
            strict: true,
            suites: Vec::new(),
        }
    }
}

/// How one task went on one seed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArmOutcome {
    pub passed: bool,
    /// Continuous score in `[0.0, 1.0]` (e.g., Recall@5 or precision; for binary tasks, 0.0 or 1.0).
    pub score: f64,
    /// Number of logical agent/tool turns taken.
    pub turns: f64,
    /// Estimated token cost (bytes / 4) for context + tool I/O.
    pub estimated_tokens: u64,
    /// Raw payload bytes exchanged.
    pub payload_bytes: u64,
    /// Wall-clock duration in milliseconds.
    pub latency_ms: u64,
    /// Optional failure taxonomy when `passed == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<FailureClass>,
    /// Optional 6-axis OpenCollab adherence report (for multi-agent / tree tasks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adherence: Option<AdherenceReport>,
    /// Suite-specific numeric measurements (e.g., `compression_ratio`, `stale_hit`, `orphans`,
    /// `leakage`, `harness_tax_ratio`, `cache_stable`, `sandbox_contained`, `refusal_enforced`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metrics: BTreeMap<String, f64>,
    /// Short diagnostic note explaining pass/fail details.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

impl ArmOutcome {
    pub fn pass(score: f64, turns: f64, payload_bytes: u64, latency_ms: u64) -> Self {
        Self {
            passed: true,
            score: score.clamp(0.0, 1.0),
            turns,
            estimated_tokens: payload_bytes.div_ceil(4),
            payload_bytes,
            latency_ms,
            failure_class: None,
            adherence: None,
            metrics: BTreeMap::new(),
            note: String::new(),
        }
    }

    pub fn fail(
        score: f64,
        turns: f64,
        payload_bytes: u64,
        latency_ms: u64,
        failure_class: FailureClass,
        note: impl Into<String>,
    ) -> Self {
        Self {
            passed: false,
            score: score.clamp(0.0, 1.0),
            turns,
            estimated_tokens: payload_bytes.div_ceil(4),
            payload_bytes,
            latency_ms,
            failure_class: Some(failure_class),
            adherence: None,
            metrics: BTreeMap::new(),
            note: note.into(),
        }
    }

    pub fn with_metric(mut self, key: impl Into<String>, val: f64) -> Self {
        self.metrics.insert(key.into(), val);
        self
    }

    pub fn with_adherence(mut self, report: AdherenceReport) -> Self {
        self.adherence = Some(report);
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = note.into();
        self
    }
}

/// One task on one seeded run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskResult {
    pub suite: String,
    pub task_id: String,
    pub category: String,
    pub split: Split,
    pub run_index: usize,
    pub outcome: ArmOutcome,
}

/// A single strict pass/fail gate checked against suite metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateCheck {
    pub name: String,
    pub observed: f64,
    pub threshold: f64,
    /// Human-readable comparison operator (`">="`, `"<="`, `"=="`, `">"`, `"<"`).
    pub comparator: String,
    pub passed: bool,
    pub detail: String,
}

impl GateCheck {
    pub fn gte(name: impl Into<String>, observed: f64, threshold: f64, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            observed,
            threshold,
            comparator: ">=".to_owned(),
            passed: observed.is_finite() && observed >= threshold,
            detail: detail.into(),
        }
    }

    pub fn lte(name: impl Into<String>, observed: f64, threshold: f64, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            observed,
            threshold,
            comparator: "<=".to_owned(),
            passed: observed.is_finite() && observed <= threshold,
            detail: detail.into(),
        }
    }

    pub fn lt(name: impl Into<String>, observed: f64, threshold: f64, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            observed,
            threshold,
            comparator: "<".to_owned(),
            passed: observed.is_finite() && observed < threshold,
            detail: detail.into(),
        }
    }

    pub fn gt(name: impl Into<String>, observed: f64, threshold: f64, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            observed,
            threshold,
            comparator: ">".to_owned(),
            passed: observed.is_finite() && observed > threshold,
            detail: detail.into(),
        }
    }

    pub fn eq_zero(name: impl Into<String>, observed: f64, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            observed,
            threshold: 0.0,
            comparator: "==".to_owned(),
            passed: observed == 0.0,
            detail: detail.into(),
        }
    }
}

/// Pass rates over a suite's trials.
///
/// These suites check that the current build does what it should. They can't say whether it is
/// better than an earlier one: that takes the earlier build, on the same tasks, with real models
/// (`scripts/eval/live-ab.sh`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SuiteStats {
    pub task_count: usize,
    pub total_trials: usize,
    pub pass_rate: f64,
    /// Fraction of tasks whose outcome changed between seeded runs.
    pub rerun_flip_rate: f64,
    /// Pass rate on the `Test` split alone (`0.0` without `Test` trials, never dev or val).
    pub test_split_pass_rate: f64,
    /// Failure counts by class (`None` counts as `"unclassified"`).
    pub failures: BTreeMap<String, usize>,
}

/// Complete result for one suite across `K` seeded runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteEvaluation {
    pub suite_id: String,
    pub suite_name: String,
    pub description: String,
    pub results: Vec<TaskResult>,
    pub stats: SuiteStats,
    pub gates: Vec<GateCheck>,
    pub all_gates_passed: bool,
    pub extra_metrics: BTreeMap<String, f64>,
}

/// Complete multi-suite campaign report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignReport {
    pub runs: usize,
    pub seed: u64,
    pub strict: bool,
    pub total_unique_tasks: usize,
    pub total_trials: usize,
    pub suites: Vec<SuiteEvaluation>,
    pub pass_rate: f64,
    pub total_gates: usize,
    pub passed_gates: usize,
    pub all_gates_passed: bool,
}
