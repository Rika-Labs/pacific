use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use tokio::sync::mpsc;

use pacific_engine::{EngineCore, HarnessRegistry};
use pacific_harness::{Harness, HarnessError, RunControls, TurnControl};
use pacific_proto::{
    AgentEvent, ChildKind, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SessionStatus, SteeringMode,
};
use pacific_rpc::{memory_client, methods};

const THREAD: &str = "thread-delete-ends-run";

#[derive(Default)]
struct Ledger {
    pids: Mutex<std::collections::HashMap<String, u32>>,
    turns: Mutex<std::collections::HashMap<String, TurnControl>>,
}

struct ChildHarness {
    ledger: Arc<Ledger>,
}

fn done(status: DoneStatus) -> AgentEvent {
    AgentEvent::Done {
        status,
        result: None,
        error: None,
        session_id: Some("provider-session".into()),
    }
}

#[async_trait]
impl Harness for ChildHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }
    fn display_name(&self) -> &str {
        "Child"
    }
    fn supports_steering(&self) -> bool {
        true
    }
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::StepBoundary
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[ReasoningLevel::Medium]
    }
    fn deterministic_turn_end(&self) -> bool {
        true
    }
    fn stops_turn_in_place(&self) -> bool {
        true
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(vec![])
    }
    async fn run(
        &self,
        request: RunRequest,
        mut controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let mut child = tokio::process::Command::new("/bin/sleep")
            .arg("600")
            .kill_on_drop(true)
            .spawn()
            .expect("spawn the agent stand-in");
        let key = request.prompt.clone();
        self.ledger.pids.lock().unwrap().insert(key.clone(), child.id().unwrap());
        self.ledger.turns.lock().unwrap().insert(key, controls.turn.clone());
        let (tx, rx) = mpsc::channel::<Result<AgentEvent, HarnessError>>(64);
        tokio::spawn(async move {
            let send = |event: AgentEvent| {
                let tx = tx.clone();
                async move { tx.send(Ok(event)).await.is_ok() }
            };
            let _ = send(AgentEvent::SessionStarted {
                harness: HarnessId::Mock,
                model: "child".into(),
                tools: vec![],
                cwd: request.cwd.clone(),
                session_id: "provider-session".into(),
                assistant_message_id: "a0".into(),
            })
            .await;
            let _ = send(AgentEvent::TextDelta { text: "on it".into() }).await;
            if !request.prompt.contains("hold") && !send(done(DoneStatus::Completed)).await {
                let _ = child.kill().await;
                return;
            }
            loop {
                tokio::select! {
                    biased;
                    _ = controls.interrupt.cancelled() => {
                        let _ = child.kill().await;
                        let _ = send(done(DoneStatus::Interrupted)).await;
                        return;
                    }
                    _ = controls.turn.stop_requested() => {
                        if !send(done(DoneStatus::Interrupted)).await {
                            break;
                        }
                    }
                    steer = controls.steering.recv() => {
                        if steer.is_none() {
                            break;
                        }
                    }
                }
            }
            let _ = child.kill().await;
        });
        Ok(
            futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) })
                .boxed(),
        )
    }
}

struct Rig {
    core: EngineCore,
    ledger: Arc<Ledger>,
    _dir: tempfile::TempDir,
}

fn rig() -> Rig {
    let ledger = Arc::new(Ledger::default());
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(ChildHarness {
        ledger: ledger.clone(),
    }));
    let dir = tempfile::tempdir().unwrap();
    let core = EngineCore::assemble(dir.path(), Arc::new(registry), HarnessId::Mock, None)
        .expect("engine core assembles");
    create_thread(&core, THREAD, None);
    Rig {
        core,
        ledger,
        _dir: dir,
    }
}

fn create_thread(core: &EngineCore, thread: &str, parent: Option<(&str, ChildKind)>) {
    let here = core.workspace.device_id().to_string();
    core.workspace
        .create_thread_hosted(
            thread,
            None,
            Some(&here),
            Some(&here),
            None,
            Some("/tmp".into()),
            parent.map(|(p, _)| p.to_owned()),
            parent.map(|(_, kind)| kind),
        )
        .unwrap();
}

fn request(prompt: &str) -> RunRequest {
    RunRequest {
        mcp: None,
        env: Default::default(),
        prompt: prompt.into(),
        harness: Some(HarnessId::Mock),
        model: Some("child-1".into()),
        reasoning: Some(ReasoningLevel::Medium),
        model_options: Default::default(),
        cwd: "/tmp".into(),
        sandbox: SandboxLevel::WorkspaceWrite,
        auto_approve: false,
        access: Default::default(),
        plan: false,
        code_mode: false,
        pacific_mcp_only: false,
        attachments: Vec::new(),
        worktree: None,
        resume: None,
        extra_mcp: Vec::new(),
        system_instructions: None,
        disable_native_subagents: false,
    }
}

fn status(core: &EngineCore, thread: &str) -> Option<SessionStatus> {
    core.sessions.session_status(thread).map(|s| s.status)
}

fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

async fn wait_for(mut predicate: impl FnMut() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !predicate() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn start_in(rig: &Rig, thread: &str, prompt: &str, ready: SessionStatus) -> u32 {
    rig.core
        .sessions
        .dispatch(thread, HarnessId::Mock, request(prompt), None)
        .await
        .unwrap();
    wait_for(
        || {
            status(&rig.core, thread) == Some(ready)
                && rig.ledger.pids.lock().unwrap().contains_key(prompt)
        },
        "the run to start",
    )
    .await;
    let pid = rig.ledger.pids.lock().unwrap()[prompt];
    assert!(alive(pid), "the agent process runs");
    pid
}

async fn start(rig: &Rig, prompt: &str, ready: SessionStatus) -> u32 {
    start_in(rig, THREAD, prompt, ready).await
}

async fn delete_thread(rig: &Rig) {
    let client = memory_client(rig.core.rpc_service());
    let _: serde_json::Value = client
        .call_as(
            methods::MUTATE,
            serde_json::json!({ "op": "deleteChat", "chatId": THREAD }),
        )
        .await
        .unwrap();
    assert!(rig.core.workspace.thread(THREAD).unwrap().is_none());
}

async fn assert_ended_in(rig: &Rig, thread: &str, pid: u32) {
    wait_for(|| !alive(pid), "the agent process to exit").await;
    wait_for(|| !rig.core.sessions.has_run(thread), "the run to end").await;
}

async fn assert_ended(rig: &Rig, pid: u32) {
    assert_ended_in(rig, THREAD, pid).await;
}

async fn assert_stays_deleted(rig: &Rig, thread: &str) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(rig.core.workspace.thread(thread).unwrap().is_none(), "{thread}'s row came back");
    assert!(
        !rig.core.workspace.watch_session_rows().borrow().iter().any(|s| s.thread_id == thread),
        "{thread}'s status row came back"
    );
}

#[tokio::test]
async fn deleting_a_parked_thread_ends_its_agent_process() {
    let rig = rig();
    let pid = start(&rig, "do the thing", SessionStatus::Idle).await;
    assert!(rig.core.sessions.has_run(THREAD), "the run parks warm");
    delete_thread(&rig).await;
    assert_ended(&rig, pid).await;
}

#[tokio::test]
async fn deleting_a_thread_mid_turn_ends_its_agent_process() {
    let rig = rig();
    let pid = start(&rig, "hold on", SessionStatus::Working).await;
    delete_thread(&rig).await;
    assert_ended(&rig, pid).await;
    assert_stays_deleted(&rig, THREAD).await;
}

#[tokio::test]
async fn deleting_a_thread_whose_agent_holds_background_work_ends_it() {
    let rig = rig();
    let pid = start(&rig, "do the thing", SessionStatus::Idle).await;
    let turn = rig.ledger.turns.lock().unwrap()["do the thing"].clone();
    turn.set_background(1);
    delete_thread(&rig).await;
    assert_ended(&rig, pid).await;
}

#[tokio::test]
async fn a_thread_row_removed_by_sync_ends_its_agent_process() {
    let rig = rig();
    let pid = start(&rig, "do the thing", SessionStatus::Idle).await;
    rig.core.workspace.delete_thread(THREAD).unwrap();
    assert_ended(&rig, pid).await;
    assert_stays_deleted(&rig, THREAD).await;
}

#[tokio::test]
async fn a_message_queued_behind_a_deleted_threads_turn_starts_no_run() {
    let rig = rig();
    let pid = start(&rig, "hold on", SessionStatus::Working).await;
    rig.core
        .doc_host
        .queue_message(THREAD, "after that", Vec::new())
        .unwrap();
    rig.core.workspace.delete_thread(THREAD).unwrap();
    assert_ended(&rig, pid).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !rig.ledger.pids.lock().unwrap().contains_key("after that"),
        "the queued message started a new agent"
    );
    assert!(!rig.core.sessions.has_run(THREAD));
    assert_stays_deleted(&rig, THREAD).await;
}

#[tokio::test]
async fn archiving_a_thread_keeps_its_run() {
    let rig = rig();
    let pid = start(&rig, "do the thing", SessionStatus::Idle).await;
    let client = memory_client(rig.core.rpc_service());
    let _: serde_json::Value = client
        .call_as(
            methods::MUTATE,
            serde_json::json!({ "op": "setChatArchived", "chatId": THREAD, "archived": true }),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(alive(pid), "an archived thread's agent stays warm");
    assert!(rig.core.sessions.has_run(THREAD));
}

#[tokio::test]
async fn deleting_a_parent_deletes_its_local_children_and_ends_their_runs() {
    let rig = rig();
    create_thread(&rig.core, "subagent", Some((THREAD, ChildKind::Subagent)));
    create_thread(&rig.core, "side", Some((THREAD, ChildKind::Side)));
    create_thread(&rig.core, "grandchild", Some(("subagent", ChildKind::Subagent)));
    create_thread(&rig.core, "stranger", None);
    let parent = start(&rig, "parent work", SessionStatus::Idle).await;
    let subagent = start_in(&rig, "subagent", "subagent work", SessionStatus::Idle).await;
    let side = start_in(&rig, "side", "side work", SessionStatus::Idle).await;
    let stranger = start_in(&rig, "stranger", "stranger work", SessionStatus::Idle).await;
    delete_thread(&rig).await;
    for gone in [THREAD, "subagent", "side", "grandchild"] {
        assert!(rig.core.workspace.thread(gone).unwrap().is_none(), "{gone} survived");
    }
    assert_ended_in(&rig, THREAD, parent).await;
    assert_ended_in(&rig, "subagent", subagent).await;
    assert_ended_in(&rig, "side", side).await;
    assert!(rig.core.workspace.thread("stranger").unwrap().is_some(), "an unrelated thread stays");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(alive(stranger) && rig.core.sessions.has_run("stranger"), "and keeps its run");
}
