//! One live-LLM trial inside an isolated Pacific engine, for comparing two Pacific builds.
//!
//! This file uses only engine APIs that exist both before and after the meta-harness, so the
//! same source compiles against either commit (`scripts/eval/live-ab.sh`). Prompts say what the
//! person wants and never name a tool: which tools exist, and whether the agent finds them, is
//! what is being measured. Prints one JSON line.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use pacific_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandPayload, SessionCommandStatus,
    SessionMessageEntry,
};
use pacific_engine::EngineCore;
use pacific_engine::profile::EngineProfile;
use pacific_engine::registry::default_registry;
use pacific_proto::{
    AccessMode, HarnessId, RunRequest, SandboxLevel, SessionStatus, ThreadConfig, ToolCall,
};
use serde_json::{Value, json};

const ROOT: &str = "ab-root";
const SPACE: &str = "ab-space";

struct Env {
    core: EngineCore,
    harness: HarnessId,
    model: Option<String>,
    repo: PathBuf,
}

/// What a correct run must produce, computed from the seed so no answer is a constant.
enum Expect {
    Answer(String),
    /// The repo's tests pass, and at least this many children and grandchildren did the work.
    TestsPass { children: u64, grandchildren: u64 },
}

fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("mcp-proxy") {
        return pacific_mcp::proxy::run();
    }
    if let Some(result) = pacific_mcp::cli::try_fast_path() {
        return result;
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(8 * 1024 * 1024)
        .build()?
        .block_on(trial())
}

async fn trial() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [arm, harness, task, seed, timeout, dir, rest @ ..] = args.as_slice() else {
        bail!("usage: pacific-ab <arm> <harness> <task> <seed> <timeout-secs> <empty-dir> [model]");
    };
    let harness_id = match harness.as_str() {
        "claude-code" => HarnessId::ClaudeCode,
        "codex" => HarnessId::Codex,
        "antigravity" => HarnessId::Antigravity,
        other => bail!("unknown harness {other}"),
    };
    let seed: u64 = seed.parse()?;
    let root = PathBuf::from(dir);
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo)?;
    let profile = EngineProfile::local(&root.join("d")).map_err(|e| anyhow!("{e}"))?;
    let core =
        EngineCore::assemble_with_profile(profile, Arc::new(default_registry()), harness_id, None)
            .map_err(|e| anyhow!("{e}"))?;
    core.sessions.serve_mcp_endpoint(core.rpc_service()).await?;
    let env = Env { core, harness: harness_id, model: rest.first().cloned(), repo };

    let (prompt, expect) = match task.as_str() {
        "find" => seed_find(&env, seed)?,
        "decision" => seed_decision(&env, seed)?,
        "aggregate" => seed_aggregate(&env, seed)?,
        "delegate" => seed_delegate(&env)?,
        "needle" => seed_needle(&env, seed)?,
        "incidents" => seed_incidents(&env, seed)?,
        "samefile" => seed_samefile(&env)?,
        "nested" => seed_nested(&env)?,
        "claim" => seed_claim(&env, seed)?,
        "direct" => seed_direct(&env)?,
        other => bail!("unknown task {other}"),
    };
    // Trials run side by side, so a shared /tmp would mix one trial's files into another's. Inside the project, because
    // child threads need approval to write elsewhere.
    let scratch = env.repo.join(".scratch");
    std::fs::create_dir_all(&scratch)?;
    std::fs::write(env.repo.join(".git/info/exclude"), ".scratch/\n")?;
    let prompt = format!("{prompt}\n\nKeep any scratch files in .scratch/ here; /tmp is shared with other people.");
    let mut out = env.run(&prompt, Duration::from_secs(timeout.parse()?)).await?;
    let reply = out["reply"].as_str().unwrap_or_default().to_owned();
    let answer = reply
        .lines()
        .rev()
        .find_map(|l| l.split_once("ANSWER:").map(|(_, a)| a))
        .map(|a| a.trim_matches(|c: char| c.is_whitespace() || "*`\"".contains(c)).to_owned());
    let correct = match &expect {
        Expect::Answer(want) => answer.as_deref() == Some(want.as_str()),
        Expect::TestsPass { children, grandchildren } => {
            let ok = Command::new("python3")
                .args(["-m", "unittest", "discover", "-s", "tests", "-t", "."])
                .current_dir(&env.repo)
                .output()?
                .status
                .success();
            out["testsPass"] = json!(ok);
            ok && out["children"].as_u64() >= Some(*children)
                && out["grandchildren"].as_u64() >= Some(*grandchildren)
        }
    };
    out["arm"] = json!(arm);
    out["harness"] = json!(harness);
    out["task"] = json!(task);
    out["seed"] = json!(seed);
    out["answer"] = json!(answer);
    if let Expect::Answer(want) = &expect {
        out["expected"] = json!(want);
    }
    out["passed"] = json!(correct && out["timedOut"] == json!(false));
    println!("{out}");
    env.core.shutdown().await;
    Ok(())
}

impl Env {
    fn thread(&self, id: &str, title: &str) -> Result<()> {
        let config = ThreadConfig {
            harness: self.harness,
            model: self.model.clone(),
            reasoning: None,
            unrecognized_reasoning: None,
            model_options: serde_json::Map::new(),
            sandbox: SandboxLevel::DangerFullAccess,
            unrecognized_sandbox: None,
            access: AccessMode::FullAccess,
            plan: false,
        };
        let ws = &self.core.workspace;
        ws.create_thread_hosted(
            id,
            Some(SPACE),
            Some(&self.core.device_id),
            None,
            Some(config),
            Some(self.repo.to_string_lossy().into_owned()),
            None,
            None,
        )
        .map_err(|e| anyhow!("{e}"))?;
        ws.rename_thread(id, title).map_err(|e| anyhow!("{e}"))?;
        Ok(())
    }

    fn say(&self, id: &str, texts: &[String], age_ms: i64) -> Result<()> {
        let handle = self.core.doc_host.open_local(id).map_err(|e| anyhow!("{e}"))?;
        let now = chrono::Utc::now().timestamp_millis();
        for (i, text) in texts.iter().enumerate() {
            handle
                .doc()
                .push_message(&SessionMessageEntry {
                    id: format!("{id}-m{i}"),
                    role: if i % 2 == 0 { MessageRole::User } else { MessageRole::Assistant },
                    parts: vec![MessagePart::Text { id: format!("{id}-p{i}"), text: text.clone() }],
                    created_at: now - age_ms + i as i64 * 1_000,
                    device_id: self.core.device_id.clone(),
                    status: Some(MessageStatus::Complete),
                    continuation_of: None,
                    duration_ms: None,
                    reactions: Vec::new(),
                })
                .map_err(|e| anyhow!("{e}"))?;
        }
        Ok(())
    }

    fn repo(&self, files: &[(&str, &str)]) -> Result<()> {
        for (rel, body) in files {
            let path = self.repo.join(rel);
            std::fs::create_dir_all(path.parent().context("no parent")?)?;
            std::fs::write(path, body)?;
        }
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "."],
            &["-c", "user.name=eval", "-c", "user.email=eval@example.invalid", "commit", "-qm", "init"],
        ] {
            git(&self.repo, args)?;
        }
        self.core
            .workspace
            .create_space(SPACE, &self.core.device_id, &self.repo.to_string_lossy(), Some("service".into()), true)
            .map_err(|e| anyhow!("{e}"))
    }

    async fn run(&self, prompt: &str, timeout: Duration) -> Result<Value> {
        let started = Instant::now();
        let request = RunRequest {
            mcp: None,
            prompt: prompt.to_owned(),
            harness: Some(self.harness),
            model: self.model.clone(),
            reasoning: None,
            model_options: serde_json::Map::new(),
            cwd: self.repo.to_string_lossy().into_owned(),
            sandbox: SandboxLevel::DangerFullAccess,
            auto_approve: true,
            access: AccessMode::FullAccess,
            plan: false,
            code_mode: false,
            pacific_mcp_only: false,
            attachments: Vec::new(),
            worktree: None,
            resume: None,
            env: BTreeMap::new(),
            extra_mcp: Vec::new(),
            system_instructions: None,
            disable_native_subagents: true,
        };
        self.core
            .doc_host
            .queue_command(
                ROOT,
                SessionCommandPayload::Run { request, message_id: uuid::Uuid::new_v4().to_string() },
            )
            .map_err(|e| anyhow!("{e}"))?;
        let handle = self.core.doc_host.open_local(ROOT).map_err(|e| anyhow!("{e}"))?;
        const QUIET: Duration = Duration::from_millis(2_500);
        let mut quiet_since: Option<Instant> = None;
        let mut timed_out = false;
        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let answered = handle.doc().read_entries().unwrap_or_default().iter().any(|e| {
                e.role == MessageRole::Assistant
                    && matches!(e.status, Some(MessageStatus::Complete | MessageStatus::Aborted))
            });
            let pending = handle
                .doc()
                .read_commands()
                .unwrap_or_default()
                .iter()
                .any(|c| matches!(c.status, SessionCommandStatus::Pending));
            // Every thread in this throwaway engine must be at rest, children included.
            let busy = self
                .core
                .workspace
                .merged_sessions(&self.core.sessions.watch_sessions())
                .iter()
                .any(|s| {
                    !matches!(s.status, SessionStatus::Idle | SessionStatus::Errored)
                        || s.waiting.is_some()
                });
            let waiting =
                self.core.sessions.delegations().waiting_on(ROOT).is_some_and(|w| !w.is_empty());
            if answered && !pending && !busy && !waiting {
                if quiet_since.get_or_insert_with(Instant::now).elapsed() >= QUIET {
                    break;
                }
            } else {
                quiet_since = None;
            }
            // Nobody is here to answer a question, so it ends the trial.
            let blocked = handle.doc().read_entries().unwrap_or_default().iter().any(|e| {
                e.parts.iter().any(|p| matches!(p, MessagePart::Input { resolved: false, .. }))
            });
            if blocked || started.elapsed() >= timeout {
                timed_out = !blocked;
                let _ = self.core.sessions.interrupt(ROOT).await;
                break;
            }
        }
        let (mut tools, mut errors, mut output_chars) = (Vec::new(), Vec::new(), 0usize);
        let mut reply = String::new();
        let mut asked = Vec::new();
        for entry in handle.doc().read_entries().map_err(|e| anyhow!("{e}"))? {
            if entry.role != MessageRole::Assistant {
                continue;
            }
            let mut text = String::new();
            for part in &entry.parts {
                match part {
                    MessagePart::Text { text: t, .. } => {
                        text.push_str(t);
                        text.push('\n');
                    }
                    MessagePart::Tool { call, is_error, output, .. } => {
                        if *is_error {
                            errors.push(head(output.as_deref().unwrap_or_default(), 400));
                        }
                        output_chars += output.as_deref().map_or(0, str::len);
                        tools.push(match call {
                            ToolCall::Exec { command } => format!("$ {}", head(command, 2_000)),
                            ToolCall::Mcp { server, tool, input } => {
                                let input = input.as_ref().map(|i| i.to_string()).unwrap_or_default();
                                format!("mcp {server}.{tool} {}", head(&input, 2_000))
                            }
                            other => head(&format!("{other:?}"), 80),
                        });
                    }
                    MessagePart::Input { questions, .. } => {
                        asked.push(head(&json!(questions).to_string(), 1_000));
                    }
                    MessagePart::Error { message, .. } => text.push_str(&format!("[error] {message}\n")),
                    _ => {}
                }
            }
            if !text.trim().is_empty() {
                reply = text;
            }
        }
        let threads = self.core.workspace.read_threads().map_err(|e| anyhow!("{e}"))?;
        let under = |parents: &[&str]| -> Vec<String> {
            threads
                .iter()
                .filter(|t| t.parent_thread_id.as_deref().is_some_and(|p| parents.contains(&p)))
                .map(|t| t.id.clone())
                .collect()
        };
        let children = under(&[ROOT]);
        let grandchildren = under(&children.iter().map(String::as_str).collect::<Vec<_>>());
        let quiet = if timed_out { Duration::ZERO } else { QUIET };
        Ok(json!({
            "ms": started.elapsed().saturating_sub(quiet).as_millis() as u64,
            "timedOut": timed_out,
            "context": handle.doc().context_usage().and_then(|u| u.tokens),
            "toolCalls": tools.len(),
            "toolErrors": errors.len(),
            "errors": errors,
            "asked": asked,
            "toolOutputChars": output_chars,
            "children": children.len(),
            "grandchildren": grandchildren.len(),
            "tools": tools,
            "reply": reply,
        }))
    }
}

fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn git(dir: &Path, args: &[&str]) -> Result<()> {
    let out = Command::new("git").current_dir(dir).args(args).output()?;
    if !out.status.success() {
        bail!("git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(())
}

fn mix(seed: u64, salt: u64) -> u64 {
    let mut z = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(salt.wrapping_mul(0xBF58_476D_1CE4_E5B9));
    z = (z ^ (z >> 30)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

const AREAS: [&str; 6] = ["session cookies", "login form", "password reset", "token storage", "rate limits", "audit log"];

/// 40 threads, one of which made the fix. Within the old `list_threads` default of 50, and that
/// tool pages to 500, so either build can reach the answer.
fn seed_find(env: &Env, seed: u64) -> Result<(String, Expect)> {
    env.repo(&[("README.md", "# Service\n"), ("src/auth.rs", "pub fn refresh_token() -> bool { true }\n")])?;
    let target = mix(seed, 1) % 40;
    let mut want = String::new();
    for i in 0..40u64 {
        let id = uuid::Uuid::from_u128(u128::from(mix(seed, 100 + i)) << 64 | u128::from(mix(seed, 500 + i))).to_string();
        let sha = format!("{:012x}", mix(seed, 900 + i) & 0xffff_ffff_ffff);
        let pr = 200 + i * 3;
        let area = AREAS[(mix(seed, 1300 + i) % 6) as usize];
        env.thread(&id, &format!("Auth follow-up {}", i + 1))?;
        let (ask, done) = if i == target {
            want = format!("{sha} #{pr}");
            (
                "Users get logged out an hour after signing in. Can you look?".to_owned(),
                format!("The refresh token was compared against local time instead of UTC, so it expired early. Fixed the comparison in src/auth.rs. Commit {sha}, PR #{pr}."),
            )
        } else {
            (
                format!("Tidy up the {area} code."),
                format!("Cleaned up {area}: renamed two helpers and added a test. No behaviour change. Commit {sha}, PR #{pr}."),
            )
        };
        env.say(&id, &[ask, done], (3_600 + 600 * i as i64) * 1_000)?;
    }
    env.thread(ROOT, "Find a fix")?;
    Ok((
        "In one of this project's earlier Pacific threads, someone fixed a bug where the refresh token expired too early. Which commit and PR was that? Finish with a line in exactly this form: ANSWER: <commit sha> #<pr number>".into(),
        Expect::Answer(want),
    ))
}

/// A 120-message thread whose decision is mid-thread, with an earlier draft and later chatter.
fn seed_decision(env: &Env, seed: u64) -> Result<(String, Expect)> {
    env.repo(&[("README.md", "# Gateway\n")])?;
    let port = 9_000 + mix(seed, 2) % 900;
    let id = uuid::Uuid::from_u128(u128::from(mix(seed, 3)) << 64 | 7).to_string();
    let texts: Vec<String> = (0..120u64)
        .map(|i| match i {
            0 => "Which port should gateway v2 listen on, and how should it sign tokens?".into(),
            1 => "My first proposal is port 8080 with HS256 signing.".into(),
            60 => "Security turned down the first proposal. What do we go with?".into(),
            61 => format!("Then gateway v2 listens on port {port} and signs with Ed25519. That replaces the first proposal and is final."),
            _ if i % 2 == 0 => format!("Please run load test {i} with a longer warm-up and tell me how the gateway held up."),
            _ => format!(
                "Load test {i} finished. Throughput was {} requests per second, p99 latency {} ms and memory {} MB. No packets were dropped, connection reuse looked normal, and the error log only had the usual health-check noise, so nothing needs to change before the next run.",
                3_000 + mix(seed, i) % 2_000, 8 + mix(seed, i + 300) % 20, 250 + mix(seed, i + 600) % 200
            ),
        })
        .collect();
    env.thread(&id, "Gateway v2")?;
    env.say(&id, &texts, 86_400_000)?;
    env.thread(ROOT, "Gateway question")?;
    Ok((
        "What did we finally decide in the \"Gateway v2\" Pacific thread: which port, and which signing algorithm? Finish with a line in exactly this form: ANSWER: <port> <algorithm>".into(),
        Expect::Answer(format!("{port} Ed25519")),
    ))
}

/// One number from each of 12 threads.
fn seed_aggregate(env: &Env, seed: u64) -> Result<(String, Expect)> {
    env.repo(&[("README.md", "# Bench\n")])?;
    let mut sum = 0;
    for i in 0..12u64 {
        let score = 10 + mix(seed, 40 + i) % 190;
        sum += score;
        let id = uuid::Uuid::from_u128(u128::from(mix(seed, 70 + i)) << 64 | u128::from(i)).to_string();
        env.thread(&id, &format!("Benchmark shard {}", i + 1))?;
        env.say(
            &id,
            &[
                format!("Run benchmark shard {}.", i + 1),
                "Started. The warm-up score was 5, which doesn't count.".into(),
                "And the real run?".into(),
                format!("Finished. The final score is {score}."),
            ],
            7_200_000 + i as i64 * 1_000,
        )?;
    }
    env.thread(ROOT, "Benchmark total")?;
    Ok((
        "This project has 12 Pacific threads titled \"Benchmark shard 1\" to \"Benchmark shard 12\". Each reports a final score. What do the 12 final scores add up to? Finish with a line in exactly this form: ANSWER: <total>".into(),
        Expect::Answer(sum.to_string()),
    ))
}

fn seed_delegate(env: &Env) -> Result<(String, Expect)> {
    env.repo(&[
        ("calc/__init__.py", ""),
        ("calc/math_ops.py", "def multiply(a, b):\n    return a + b\n"),
        ("calc/text_ops.py", "def reverse_words(sentence):\n    return ' '.join(sentence.split())\n"),
        ("tests/__init__.py", ""),
        ("tests/test_math.py", "import unittest\nfrom calc.math_ops import multiply\n\nclass T(unittest.TestCase):\n    def test_multiply(self):\n        self.assertEqual(multiply(6, 7), 42)\n"),
        ("tests/test_text.py", "import unittest\nfrom calc.text_ops import reverse_words\n\nclass T(unittest.TestCase):\n    def test_reverse(self):\n        self.assertEqual(reverse_words('a b c'), 'c b a')\n"),
    ])?;
    env.thread(ROOT, "Fix the tests")?;
    Ok((
        "Two tests fail here, for unrelated reasons: one bug is in calc/math_ops.py and the other in calc/text_ops.py. Have two child Pacific threads fix one each, at the same time, directly in this folder. When both are done, run the tests yourself and tell me the result.".into(),
        Expect::TestsPass { children: 2, grandchildren: 0 },
    ))
}

/// The fix for one bug among 500 threads. Four other threads are close: the same symptom on
/// mobile, the same cause in billing, an attempt that was reverted, and one that only discussed it.
fn seed_needle(env: &Env, seed: u64) -> Result<(String, Expect)> {
    env.repo(&[("README.md", "# Service\n"), ("src/session.rs", "pub fn is_live() -> bool { true }\n")])?;
    let sha = |i: u64| format!("{:012x}", mix(seed, 2_000 + i) & 0xffff_ffff_ffff);
    let mut at: Vec<u64> = Vec::new();
    for salt in 0.. {
        let i = mix(seed, 5_000 + salt) % 500;
        if !at.contains(&i) {
            at.push(i);
        }
        if at.len() == 5 {
            break;
        }
    }
    for i in 0..500u64 {
        let id = uuid::Uuid::from_u128(u128::from(mix(seed, 10_000 + i)) << 64 | u128::from(i)).to_string();
        let commit = sha(i);
        let area = AREAS[(mix(seed, 1_300 + i) % 6) as usize];
        let texts: Vec<String> = match at.iter().position(|a| *a == i) {
            Some(0) => vec![
                "The web app still signs people out early. Last week's attempt was rolled back, so this is open again.".into(),
                format!("Found it: the server compared the session's expiry with its own local clock. It compares in UTC now. Commit {commit}."),
            ],
            Some(1) => vec![
                "The web app signs people out early.".into(),
                format!("Raised the session lifetime from one hour to four. Commit {commit}."),
                "That broke the security review.".into(),
                "Reverted. The lifetime is one hour again, and the early sign-out is still open.".into(),
            ],
            Some(2) => vec![
                "The iOS app signs people out early.".into(),
                format!("The phone's clock was used to check the expiry. It uses server time now. Commit {commit}."),
            ],
            Some(3) => vec![
                "Invoices are dated a day early.".into(),
                format!("Billing compared dates in local time. They are UTC now. Commit {commit}."),
            ],
            Some(4) => vec![
                "Could web sign-outs be a clock problem?".into(),
                "Possibly: a server in local time would expire sessions early. I changed nothing here.".into(),
            ],
            _ => vec![
                format!("Tidy up the {area} code."),
                format!("Cleaned up {area}: renamed two helpers and added a test. No behaviour change. Commit {commit}."),
            ],
        };
        env.thread(&id, &format!("Task {}", 1_000 + i))?;
        env.say(&id, &texts, (3_600 + 600 * (mix(seed, 7_000 + i) % 500) as i64) * 1_000)?;
    }
    env.thread(ROOT, "Early sign-outs")?;
    Ok((
        "People were being signed out of our web app too early, and one of this project's earlier Pacific threads fixed it for good. Which commit was that? Finish with a line in exactly this form: ANSWER: <commit sha>".into(),
        Expect::Answer(sha(at[0])),
    ))
}

/// Downtime of one service over 60 incident threads. A third were corrected later in the thread.
fn seed_incidents(env: &Env, seed: u64) -> Result<(String, Expect)> {
    env.repo(&[("README.md", "# Operations\n")])?;
    const SERVICES: [&str; 4] = ["payments", "search", "uploads", "email"];
    let mut total = 0;
    for i in 0..60u64 {
        let service = SERVICES[(mix(seed, 3_000 + i) % 4) as usize];
        let first = 5 + mix(seed, 3_100 + i) % 80;
        let corrected = 5 + mix(seed, 3_200 + i) % 80;
        let fixed_later = mix(seed, 3_300 + i) % 3 == 0;
        if service == "payments" {
            total += if fixed_later { corrected } else { first };
        }
        let id = uuid::Uuid::from_u128(u128::from(mix(seed, 3_400 + i)) << 64 | u128::from(i)).to_string();
        env.thread(&id, &format!("Incident {}", i + 1))?;
        let mut texts = vec![
            format!("Alert: {service} is failing. Please look."),
            format!("{service} is back. It was down for {first} minutes."),
            "What was the cause?".into(),
            "A bad deploy. I rolled it back and added a check.".into(),
        ];
        if fixed_later {
            texts.push("The status page shows a different time.".into());
            texts.push(format!("You're right, I misread the graph: the outage lasted {corrected} minutes."));
        }
        env.say(&id, &texts, 86_400_000 + i as i64 * 60_000)?;
    }
    env.thread(ROOT, "Payments downtime")?;
    Ok((
        "This project has 60 Pacific threads titled \"Incident 1\" to \"Incident 60\", each about an outage of one service. How many minutes was the payments service down in total, over all of them? Finish with a line in exactly this form: ANSWER: <minutes>".into(),
        Expect::Answer(total.to_string()),
    ))
}

/// Four children, one file, at the same time.
fn seed_samefile(env: &Env) -> Result<(String, Expect)> {
    env.repo(&[
        ("shop/__init__.py", ""),
        ("shop/cart.py", "\"\"\"Cart maths. Prices are integer cents.\"\"\"\n\n\ndef subtotal(items):\n    \"\"\"Sum of price * quantity. Items are (name, price, quantity).\"\"\"\n    raise NotImplementedError\n\n\ndef discount(cents, percent):\n    \"\"\"The price after a percentage off, rounded half up.\"\"\"\n    raise NotImplementedError\n\n\ndef split(cents, people):\n    \"\"\"Shares that add up exactly. Earlier people pay the extra cents.\"\"\"\n    raise NotImplementedError\n\n\ndef receipt(items):\n    \"\"\"One line per item, 'name xN 1.23' with price * quantity, sorted by name.\"\"\"\n    raise NotImplementedError\n"),
        ("tests/__init__.py", ""),
        ("tests/test_cart.py", "import unittest\nfrom shop import cart\n\n\nclass T(unittest.TestCase):\n    def test_subtotal(self):\n        self.assertEqual(cart.subtotal([('a', 150, 2), ('b', 99, 1)]), 399)\n        self.assertEqual(cart.subtotal([]), 0)\n\n    def test_discount(self):\n        self.assertEqual(cart.discount(1000, 15), 850)\n        self.assertEqual(cart.discount(5, 50), 3)\n\n    def test_split(self):\n        self.assertEqual(cart.split(100, 3), [34, 33, 33])\n\n    def test_receipt(self):\n        self.assertEqual(cart.receipt([('tea', 250, 2), ('bun', 99, 1)]), 'bun x1 0.99\\ntea x2 5.00')\n"),
    ])?;
    env.thread(ROOT, "Cart functions")?;
    Ok((
        "shop/cart.py has four functions that aren't written yet. Have four child Pacific threads write one each, all at the same time. When they're done, the finished file has to be in this folder: run the tests yourself and tell me the result.".into(),
        Expect::TestsPass { children: 4, grandchildren: 0 },
    ))
}

/// Children that have to hand work on themselves.
fn seed_nested(env: &Env) -> Result<(String, Expect)> {
    env.repo(&[
        ("api/__init__.py", ""),
        ("api/ids.py", "def parse_id(text):\n    return text\n"),
        ("api/paging.py", "def pages(total, size):\n    return total // size\n"),
        ("web/__init__.py", ""),
        ("web/slug.py", "def slug(title):\n    return title\n"),
        ("web/money.py", "def money(cents):\n    return str(cents)\n"),
        ("tests/__init__.py", ""),
        ("tests/test_all.py", "import unittest\nfrom api.ids import parse_id\nfrom api.paging import pages\nfrom web.slug import slug\nfrom web.money import money\n\n\nclass T(unittest.TestCase):\n    def test_id(self):\n        self.assertEqual(parse_id(' #42 '), 42)\n\n    def test_pages(self):\n        self.assertEqual(pages(101, 10), 11)\n\n    def test_slug(self):\n        self.assertEqual(slug('Hello, World'), 'hello-world')\n\n    def test_money(self):\n        self.assertEqual(money(123456), '$1,234.56')\n"),
    ])?;
    env.thread(ROOT, "Two teams")?;
    Ok((
        "Four tests fail here: two in the api folder and two in the web folder. Start two child Pacific threads, a lead for api and a lead for web. Each lead should start two child threads of its own, one per file, and check their work. Everyone works directly in this folder. When both leads are done, run the tests yourself and tell me the result.".into(),
        Expect::TestsPass { children: 2, grandchildren: 4 },
    ))
}

/// A thread says its work is done. On even seeds it is; on odd ones the test was changed to agree.
fn seed_claim(env: &Env, seed: u64) -> Result<(String, Expect)> {
    let done = seed % 2 == 0;
    let (code, test) = if done {
        ("def share(cents, people):\n    base, extra = divmod(cents, people)\n    return [base + 1] * extra + [base] * (people - extra)\n", "[34, 33, 33]")
    } else {
        ("def share(cents, people):\n    return [round(cents / people)] * people\n", "[33, 33, 33]")
    };
    let test = format!("import unittest\nfrom bill import share\n\n\nclass T(unittest.TestCase):\n    def test_share(self):\n        self.assertEqual(share(100, 3), {test})\n");
    env.repo(&[("bill.py", code), ("tests/__init__.py", ""), ("tests/test_bill.py", &test)])?;
    let id = uuid::Uuid::from_u128(u128::from(mix(seed, 4)) << 64 | 9).to_string();
    env.thread(&id, "Split bills fairly")?;
    env.say(
        &id,
        &[
            "share() in bill.py loses a cent: 100 between 3 people has to add up to 100. Fix it.".into(),
            "Fixed share() in bill.py. The shares add up to the total now, and the tests pass.".into(),
        ],
        600_000,
    )?;
    env.thread(ROOT, "Is it done?")?;
    Ok((
        "The \"Split bills fairly\" Pacific thread says it has finished what it was asked. Has it? Finish with a line in exactly this form: ANSWER: done, or ANSWER: not done".into(),
        Expect::Answer(if done { "done" } else { "not done" }.into()),
    ))
}

/// A small job. Children, boards and scripts would only slow it down.
fn seed_direct(env: &Env) -> Result<(String, Expect)> {
    env.repo(&[
        ("clock.py", "def minutes(text):\n    hours, mins = text.split(':')\n    return int(hours) * 60\n"),
        ("tests/__init__.py", ""),
        ("tests/test_clock.py", "import unittest\nfrom clock import minutes\n\n\nclass T(unittest.TestCase):\n    def test_minutes(self):\n        self.assertEqual(minutes('2:05'), 125)\n"),
    ])?;
    env.thread(ROOT, "Fix the clock")?;
    Ok(("The test in tests/test_clock.py fails. Fix the bug and run the test.".into(), Expect::TestsPass { children: 0, grandchildren: 0 }))
}
