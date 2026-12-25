//! CLI binary for running Pacific's strict 6-suite empirical evaluation harness.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Parser;
use pacific_eval::{EvalConfig, render_markdown_scorecard, run_campaign};

const DEFAULT_SEED: u64 = 0x5041_4349_4649_4301;

fn parse_seed(raw: &str) -> std::result::Result<u64, String> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        let clean = hex.replace('_', "");
        u64::from_str_radix(&clean, 16)
            .map_err(|e| format!("invalid hex seed {raw:?}: {e}"))
    } else {
        let clean = trimmed.replace('_', "");
        clean
            .parse::<u64>()
            .map_err(|e| format!("invalid seed {raw:?}: {e}"))
    }
}

fn write_output_file(path: &Path, contents: &str, label: &str) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create parent directory for {label} {}", path.display()))?;
    }
    fs::write(path, contents)
        .with_context(|| format!("failed to write {label} to {}", path.display()))
}

#[derive(Debug, Parser)]
#[command(
    name = "pacific-eval",
    about = "Strict 6-suite empirical evaluation and hill-climbing harness for Pacific"
)]
struct Cli {
    /// Number of independent seeded repeats per task (must be >= 3 in --strict mode).
    #[arg(long, default_value_t = 3)]
    runs: usize,

    /// Base RNG seed (decimal or 0x-prefixed hex).
    #[arg(long, default_value_t = DEFAULT_SEED, value_parser = parse_seed)]
    seed: u64,

    /// Subset of suites to execute (repeatable; empty runs all 6 suites A -> F).
    #[arg(short = 's', long = "suite")]
    suite: Vec<String>,

    /// Enforce strict mode: require runs >= 3 and exit with status 1 if any gate fails.
    #[arg(long)]
    strict: bool,

    /// Optional output path for the full JSON CampaignReport.
    #[arg(long = "json-out")]
    json_out: Option<PathBuf>,

    /// Optional output path for the rendered Markdown scorecard.
    #[arg(long = "markdown-out")]
    markdown_out: Option<PathBuf>,

    /// Suppress printing the Markdown scorecard to stdout.
    #[arg(long)]
    quiet: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = EvalConfig {
        runs: cli.runs,
        seed: cli.seed,
        strict: cli.strict,
        suites: cli.suite,
    };

    let report = run_campaign(&config).await?;
    let markdown = render_markdown_scorecard(&report);

    if let Some(json_path) = &cli.json_out {
        let json = serde_json::to_string_pretty(&report)
            .context("failed to serialize CampaignReport as JSON")?;
        write_output_file(json_path, &json, "JSON report")?;
    }

    if let Some(md_path) = &cli.markdown_out {
        write_output_file(md_path, &markdown, "Markdown scorecard")?;
    }

    if !cli.quiet {
        print!("{markdown}");
    }

    if cli.strict && !report.all_gates_passed {
        std::process::exit(1);
    }

    Ok(())
}
