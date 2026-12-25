//! `pacific-eval`: Strict 6-suite empirical evaluation and hill-climbing harness for Pacific.
//!
//! Exercises the real Pacific subsystems (`pacific-engine`, `pacific-mcp`, `pacific-codemode`,
//! `pacific-proto`, `pacific-doc`, `pacific-rpc`) against adversarial
//! tasks. They test the current build; `scripts/eval/live-ab.sh` compares two builds:
//! - Suite A: `DiscoverBench` (40 tasks)
//! - Suite B: `ReadThreadBench` (30 tasks)
//! - Suite C: `ToolModeBench` (40 tasks)
//! - Suite D: `NestRLMBench` (30 tasks)
//! - Suite E: `CoordBench` (40 tasks)
//! - Suite F: `ExternalBench` & Harness-Tax Gate (50 tasks)

pub mod harness;
pub mod live;
pub mod report;
pub mod stats;
pub mod suites;
pub mod types;

pub use live::{
    LiveCheck, LiveEvalConfig, LiveEvalReport, LiveTaskResult, LiveTransportMode,
    render_live_markdown, run_live_campaign,
};
pub use report::{render_markdown_scorecard, run_campaign};
pub use types::{
    ArmOutcome, CampaignReport, EvalConfig, GateCheck, Split, SuiteEvaluation, SuiteStats,
    TaskResult,
};
