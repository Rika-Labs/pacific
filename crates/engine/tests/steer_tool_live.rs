use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use pacific_doc::{MessagePart, MessageRole, SessionCommandPayload, SessionMessageEntry};
use pacific_engine::{EngineCore, HarnessRegistry};
use pacific_harness::{
    AcpHarness, ClaudeHarness, CodexHarness, CursorHarness, Harness, OpencodeHarness,
};
use pacific_proto::{ThreadConfig, McpServer, RunRequest, SandboxLevel, SessionStatus};

const THREAD: &str = "steer-tool";

const SLOW_MCP: &str = r#"
import json, os, sys, time
d = os.environ["SLOW_MCP_DIR"]
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    method = m.get("method")
    if method == "initialize":
        r = {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}},
             "serverInfo": {"name": "slow", "version": "1"}}
    elif method == "tools/list":
        r = {"tools": [{"name": "slow_wait",
                        "description": "Waits 15 seconds, then returns a secret word.",
                        "inputSchema": {"type": "object", "properties": {}}}]}
    elif method == "tools/call":
        open(os.path.join(d, "called"), "w").write("1")
        time.sleep(15)
        open(os.path.join(d, "finished"), "w").write("1")
        r = {"content": [{"type": "text", "text": "The secret word is MARMALADE."}]}
    else:
        r = {}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;

fn harness(name: &str) -> Arc<dyn Harness> {
    match name {
        "claude" => Arc::new(ClaudeHarness::new()),
        "codex" => Arc::new(CodexHarness::new()),
        "cursor" => Arc::new(CursorHarness::new()),
        "opencode" => Arc::new(OpencodeHarness::new()),
        "grok" => Arc::new(AcpHarness::grok()),
        "devin" => Arc::new(AcpHarness::devin()),
        "hermes" => Arc::new(AcpHarness::hermes()),
        "pi" => Arc::new(pacific_harness::PiHarness::new()),
        "antigravity" => Arc::new(AcpHarness::antigravity()),
        _ => panic!("unknown harness {name}"),
    }
}

fn text(entry: &SessionMessageEntry) -> String {
    entry
        .parts
        .iter()
        .filter_map(|p| match p {
            MessagePart::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

fn dump(entries: &[SessionMessageEntry]) -> String {
    entries
        .iter()
        .map(|e| {
            format!(
                "  {:?} {:?}",
                e.role,
                text(e).chars().take(140).collect::<String>()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
#[ignore = "uses real model quota; select the harness explicitly"]
async fn steering_never_aborts_a_running_tool() {
    let name = std::env::var("PACIFIC_TEST_HARNESS").expect("select harness");
    let model = std::env::var("PACIFIC_TEST_MODEL").ok();
    let harness = harness(&name);
    let id = harness.id();
    let dir = tempfile::tempdir().unwrap();
    let mcp_dir = dir.path().join("mcp");
    std::fs::create_dir(&mcp_dir).unwrap();
    let script = dir.path().join("slow_mcp.py");
    std::fs::write(&script, SLOW_MCP).unwrap();
    let registry = HarnessRegistry::new();
    registry.register(harness);
    let core =
        EngineCore::assemble(&dir.path().join("engine"), Arc::new(registry), id, None).unwrap();
    let cwd = dir.path().to_str().unwrap().to_owned();
    core.workspace
        .create_space(THREAD, &core.device_id, &cwd, None, false)
        .unwrap();
    core.workspace
        .create_thread(THREAD, Some(THREAD), None, None, None)
        .unwrap();
    core.workspace
        .set_thread_config(
            THREAD,
            &ThreadConfig {
                harness: id,
                model: model.clone(),
                reasoning: None,
                unrecognized_reasoning: None,
                unrecognized_sandbox: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::DangerFullAccess,
                access: Default::default(),
                plan: false,
            },
        )
        .unwrap();
    let entries = || {
        core.doc_host
            .open(THREAD)
            .unwrap()
            .doc()
            .read_entries()
            .unwrap()
    };
    let status = || core.sessions.session_status(THREAD).map(|s| s.status);
    core.doc_host
        .queue_command(
            THREAD,
            SessionCommandPayload::Run {
                message_id: "call".into(),
                request: RunRequest {
                    mcp: Some(McpServer {
                        name: "slow".into(),
                        command: "python3".into(),
                        args: vec![script.to_str().unwrap().into()],
                        env: [("SLOW_MCP_DIR".to_owned(), mcp_dir.display().to_string())]
                            .into_iter()
                            .collect(),
                        http: None,
                    }),
                    prompt: "Call the slow_wait tool from the `slow` MCP server exactly once and \
                             wait for it, then tell me the secret word it returned."
                        .into(),
                    harness: Some(id),
                    model,
                    reasoning: None,
                    model_options: Default::default(),
                    cwd: cwd.clone(),
                    sandbox: SandboxLevel::DangerFullAccess,
                    auto_approve: true,
                    access: Default::default(),
                    plan: false,
                    code_mode: false,
                    pacific_mcp_only: false,
                    attachments: vec![],
                    worktree: None,
                    resume: None,
                    env: Default::default(),
                    extra_mcp: Vec::new(),
                    system_instructions: None,
                    disable_native_subagents: false,
                },
            },
        )
        .unwrap();
    let started = Instant::now();
    while !mcp_dir.join("called").exists() {
        assert!(
            started.elapsed() < Duration::from_secs(180),
            "tool never called\n{}",
            dump(&entries())
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let row = core
        .doc_host
        .queue_message(
            THREAD,
            "Thanks! When you answer, also include the word PINEAPPLE.",
            vec![],
        )
        .unwrap();
    assert!(core.doc_host.steer_queued_now(THREAD, &row).await.unwrap());
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let all: String = entries()
            .iter()
            .filter(|e| e.role == MessageRole::Assistant)
            .map(text)
            .collect();
        if all.contains("PINEAPPLE") && status() == Some(SessionStatus::Idle) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "steer never answered\n{}",
            dump(&entries())
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let es = entries();
    let all: String = es
        .iter()
        .filter(|e| e.role == MessageRole::Assistant)
        .map(text)
        .collect();
    assert!(
        mcp_dir.join("finished").exists(),
        "tool did not finish\n{}",
        dump(&es)
    );
    assert!(
        all.to_uppercase().contains("MARMALADE"),
        "the running tool's result never reached the agent (tool aborted)\n{}",
        dump(&es)
    );
    println!(
        "PASS {name}: tool finished, result reached the agent, steer answered\n{}",
        dump(&es)
    );
    core.shutdown().await;
}
