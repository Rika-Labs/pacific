//! CLI binary for running Pacific's strict 6-suite empirical evaluation harness
//! (deterministic offline suites AND `--live` real-LLM evaluations inside Pacific).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Parser;
use pacific_eval::{
    EvalConfig, LiveEvalConfig, LiveTransportMode, render_live_markdown,
    render_markdown_scorecard, run_campaign, run_live_campaign,
};
use pacific_proto::HarnessId;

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

fn parse_harness(raw: &str) -> Result<HarnessId> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claudecode" => Ok(HarnessId::ClaudeCode),
        "codex" => Ok(HarnessId::Codex),
        "antigravity" | "agy" | "gemini" => Ok(HarnessId::Antigravity),
        "opencode" => Ok(HarnessId::Opencode),
        other => bail!(
            "unsupported live harness {other:?} (expected claude-code, codex, antigravity, or opencode)"
        ),
    }
}

fn parse_transport_mode(raw: &str) -> Result<LiveTransportMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cli" | "cli-only" => Ok(LiveTransportMode::Cli),
        "bridge" | "compact-bridge" | "mcp" => Ok(LiveTransportMode::Bridge),
        other => bail!("unsupported transport mode {other:?} (expected cli or bridge)"),
    }
}

fn write_output_file(path: &Path, contents: &str, label: &str) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create parent directory for {label} {}",
                path.display()
            )
        })?;
    }
    fs::write(path, contents)
        .with_context(|| format!("failed to write {label} to {}", path.display()))
}

#[derive(Debug, Parser)]
#[command(
    name = "pacific-eval",
    about = "Strict 6-suite empirical evaluation and live-LLM harness for Pacific"
)]
struct Cli {
    /// Run live end-to-end evaluations with real LLM calls inside an isolated Pacific engine.
    #[arg(long)]
    live: bool,

    /// Live-LLM harness to execute (`claude-code`, `codex`, `antigravity`, or `opencode`).
    #[arg(long, default_value = "claude-code")]
    harness: String,

    /// Optional model override for `--live` runs.
    #[arg(long)]
    model: Option<String>,

    /// Tool transport mode for `--live` runs (`cli` or `bridge`).
    #[arg(long, default_value = "cli")]
    mode: String,

    /// Subset of live tasks to execute (repeatable; empty runs all live tasks).
    #[arg(long = "task")]
    task: Vec<String>,

    /// Per-task timeout in seconds for `--live` runs.
    #[arg(long = "timeout-secs", default_value_t = 180)]
    timeout_secs: u64,

    /// Number of independent seeded repeats per task (must be >= 3 in --strict mode).
    #[arg(long, default_value_t = 3)]
    runs: usize,

    /// Base RNG seed (decimal or 0x-prefixed hex).
    #[arg(long, default_value_t = DEFAULT_SEED, value_parser = parse_seed)]
    seed: u64,

    /// Subset of deterministic suites to execute (repeatable; empty runs all 6 suites A -> F).
    #[arg(short = 's', long = "suite")]
    suite: Vec<String>,

    /// Enforce strict mode: require runs >= 3 (deterministic) or 100% pass (live) and exit 1 on failure.
    #[arg(long)]
    strict: bool,

    /// Optional output path for the full JSON report.
    #[arg(long = "json-out")]
    json_out: Option<PathBuf>,

    /// Optional output path for the rendered Markdown scorecard.
    #[arg(long = "markdown-out")]
    markdown_out: Option<PathBuf>,

    /// Suppress printing the Markdown scorecard to stdout.
    #[arg(long)]
    quiet: bool,
}

fn main() -> Result<()> {
    // Allow `pacific-eval` to act as the isolated `pacific` CLI shim / MCP proxy binary
    // when live LLM agents execute `pacific tool ...`, `pacific exec ...`, or `pacific mcp-proxy`.
    if std::env::args().nth(1).as_deref() == Some("mcp-proxy") {
        return pacific_mcp::proxy::run();
    }
    if let Some(result) = pacific_mcp::cli::try_fast_path() {
        return result;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(8 * 1024 * 1024)
        .build()
        .context("failed to initialize tokio runtime")?;

    rt.block_on(async_main())
}

async fn async_main() -> Result<()> {
    let cli = Cli::parse();

    if cli.live {
        let cfg = LiveEvalConfig {
            harness: parse_harness(&cli.harness)?,
            model: cli.model,
            mode: parse_transport_mode(&cli.mode)?,
            tasks: cli.task,
            timeout_secs: cli.timeout_secs,
        };
        let report = run_live_campaign(&cfg).await?;
        let markdown = render_live_markdown(&report);

        if let Some(json_path) = &cli.json_out {
            let json = serde_json::to_string_pretty(&report)
                .context("failed to serialize LiveEvalReport as JSON")?;
            write_output_file(json_path, &json, "live JSON report")?;
        }
        if let Some(md_path) = &cli.markdown_out {
            write_output_file(md_path, &markdown, "live Markdown report")?;
        }
        if !cli.quiet {
            print!("{markdown}");
        }
        if cli.strict && report.passed_tasks != report.total_tasks {
            std::process::exit(1);
        }
        return Ok(());
    }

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
