use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use pacific_doc::{MessagePart, MessageRole, SessionCommandPayload, SessionMessageEntry};
use pacific_engine::delegation::Timing;
use pacific_engine::desktop_notify::SessionNotificationState;
use pacific_engine::opening::opening_id;
use pacific_engine::{EngineCore, HarnessRegistry};
use pacific_harness::{Harness, HarnessError, RunControls};
use pacific_proto::delegation::{is_opening, wake_notice};
use pacific_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, Session, SessionStatus, SteeringMode, Thread,
    ToolCall, UserInputQuestion,
};
use pacific_rpc::methods;

const SPACE: &str = "space";

#[derive(Clone)]
enum Step {
    Say(&'static str),
    Tool(&'static str),
    Reply(&'static str),
    React(&'static str),
    Silent,
    Ask,
    Hold(&'static str),
    Fail,
}
use Step::{Ask, Fail, Hold, React, Reply, Say, Silent, Tool};

#[derive(Default)]
struct Stage {
    turns: Mutex<VecDeque<Vec<Step>>>,
    prompts: Mutex<Vec<String>>,
    refusals: Mutex<Vec<String>>,
    gates: Mutex<HashMap<&'static str, watch::Sender<bool>>>,
    engine: Mutex<Option<Arc<pacific_rpc::RpcClient>>>,
}

impl Stage {
    fn next(&self, steps: impl Into<Vec<Step>>) {
        self.turns.lock().unwrap().push_back(steps.into());
    }

    fn gate(&self, name: &'static str) -> watch::Receiver<bool> {
        self.gates.lock().unwrap().entry(name).or_insert_with(|| watch::channel(false).0).subscribe()
    }

    fn open(&self, name: &'static str) {
        drop(self.gate(name));
        self.gates.lock().unwrap()[name].send_replace(true);
    }

    async fn call(&self, method: &str, params: Value) {
        let client = self.engine.lock().unwrap().clone().unwrap();
        if let Err(error) = client.call(method, params).await {
            self.refusals.lock().unwrap().push(error.to_string());
        }
    }
}

struct Scripted {
    id: HarnessId,
    stage: Arc<Stage>,
}

type Sent = mpsc::Sender<Result<AgentEvent, HarnessError>>;

fn done(status: DoneStatus, error: Option<String>) -> AgentEvent {
    AgentEvent::Done { status, result: None, error, session_id: Some("provider-session".into()) }
}

impl Scripted {
    async fn play(id: HarnessId, stage: &Stage, prompt: &str, tx: &Sent, controls: &mut RunControls) -> bool {
        let steps = if id == HarnessId::Mock {
            stage.prompts.lock().unwrap().push(prompt.to_owned());
            stage.turns.lock().unwrap().pop_front().unwrap_or_else(|| vec![Say("Nothing scripted.")])
        } else {
            vec![Say("The parser "), Tool("t"), Say("is done.")]
        };
        for step in steps {
            match step {
                Say(text) => drop(tx.send(Ok(AgentEvent::TextDelta { text: text.into() })).await),
                Tool(id) => {
                    let call = ToolCall::Exec { command: "ls".into() };
                    let _ = tx.send(Ok(AgentEvent::ToolCall { id: id.into(), call })).await;
                    let result = AgentEvent::ToolResult {
                        id: id.into(),
                        output: Some("ok".into()),
                        is_error: false,
                        exit_code: Some(0),
                        diff: None,
                        preview_paths: Vec::new(),
                        image_payloads: Vec::new(),
                    };
                    let _ = tx.send(Ok(result)).await;
                }
                Reply(text) => {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    stage.call(methods::REPLY, json!({ "chatId": SPACE, "text": text })).await;
                }
                React(emoji) => {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    stage.call(methods::REACT, json!({ "chatId": SPACE, "emoji": emoji })).await;
                }
                Silent => {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    stage.call(methods::STAY_SILENT, json!({ "chatId": SPACE })).await;
                }
                Ask => {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    let question = UserInputQuestion {
                        id: "q1".into(),
                        header: "Branch".into(),
                        question: "Which branch?".into(),
                        options: vec!["main".into(), "next".into()],
                        multi_select: false,
                        prefill: None,
                        multiline: false,
                        note: None,
                    };
                    let _ = (controls.request_input)(vec![question]).await;
                }
                Hold(name) => {
                    let mut gate = stage.gate(name);
                    tokio::select! {
                        () = async { drop(gate.wait_for(|open| *open).await) } => {}
                        _ = controls.interrupt.cancelled() => {
                            let _ = tx.send(Ok(done(DoneStatus::Interrupted, None))).await;
                            return false;
                        }
                    }
                }
                Fail => {
                    let _ = tx.send(Ok(done(DoneStatus::Errored, Some("not signed in".into())))).await;
                    return false;
                }
            }
        }
        let _ = tx.send(Ok(done(DoneStatus::Completed, None))).await;
        true
    }
}

#[async_trait]
impl Harness for Scripted {
    fn id(&self) -> HarnessId {
        self.id
    }
    fn display_name(&self) -> &str {
        "Scripted"
    }
    fn supports_steering(&self) -> bool {
        true
    }
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[]
    }
    fn deterministic_turn_end(&self) -> bool {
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
        let (tx, rx) = mpsc::channel(16);
        let (id, stage) = (self.id, self.stage.clone());
        tokio::spawn(async move {
            if !Self::play(id, &stage, &request.prompt, &tx, &mut controls).await {
                return;
            }
            loop {
                tokio::select! {
                    steer = controls.steering.recv() => {
                        let Some(steer) = steer else { return };
                        let steered = AgentEvent::Steered { assistant_message_id: None, next_assistant_message_id: None };
                        let _ = tx.send(Ok(steered)).await;
                        if !Self::play(id, &stage, &steer.prompt, &tx, &mut controls).await {
                            return;
                        }
                    }
                    _ = controls.interrupt.cancelled() => {
                        let _ = tx.send(Ok(done(DoneStatus::Interrupted, None))).await;
                        return;
                    }
                }
            }
        });
        Ok(futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) }).boxed())
    }
}

struct Rig {
    core: EngineCore,
    stage: Arc<Stage>,
}

impl Rig {
    fn new(dir: &Path, stage: &Arc<Stage>) -> Self {
        Self::with_edge(dir, stage, None)
    }

    fn with_edge(dir: &Path, stage: &Arc<Stage>, edge: Option<pacific_engine::EdgeConfig>) -> Self {
        let registry = HarnessRegistry::new();
        for id in [HarnessId::Mock, HarnessId::Codex] {
            registry.register(Arc::new(Scripted { id, stage: stage.clone() }));
        }
        let core = EngineCore::assemble(dir, Arc::new(registry), HarnessId::Mock, edge).unwrap();
        core.sessions.delegations().set_timing(Timing {
            coalesce: Duration::from_millis(100),
            question_grace: Duration::from_millis(100),
            tick: Duration::from_millis(100),
            reply_local: Duration::from_secs(2),
            reply_remote: Duration::from_millis(300),
        });
        core.sessions.set_no_ipc_port();
        *stage.engine.lock().unwrap() = Some(Arc::new(pacific_rpc::memory_client(core.rpc_service())));
        Self { core, stage: stage.clone() }
    }

    async fn rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        pacific_rpc::memory_client(self.core.rpc_service()).call(method, params).await.map_err(|e| e.to_string())
    }

    async fn create(&self, id: &str, harness: HarnessId, more: Value) {
        let mut params = json!({
            "op": "createChat", "chatId": id, "deviceId": self.core.device_id,
            "cwd": std::env::temp_dir().display().to_string(),
            "config": { "harness": harness, "sandbox": "workspace-write", "access": "full-access" },
        });
        params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        self.rpc(methods::MUTATE, params).await.unwrap();
    }

    async fn space(&self) {
        self.create(SPACE, HarnessId::Mock, json!({ "role": "coordinator", "goal": "Ship the importer" })).await;
    }

    async fn opened(dir: &Path) -> Self {
        let stage = Arc::new(Stage::default());
        stage.next([Reply("Hello.")]);
        let rig = Self::new(dir, &stage);
        rig.space().await;
        rig.until("the space opens", |r| r.idle() && r.completed().is_some() && !r.thread(SPACE).opening).await;
        rig
    }

    fn send(&self, thread: &str, harness: HarnessId, prompt: &str) -> String {
        let message_id = uuid::Uuid::new_v4().to_string();
        let request: RunRequest = serde_json::from_value(json!({
            "prompt": prompt, "harness": harness, "cwd": std::env::temp_dir().display().to_string(),
            "sandbox": "workspace-write", "access": "full-access",
        }))
        .unwrap();
        let payload = SessionCommandPayload::Run { request, message_id: message_id.clone() };
        self.core.doc_host.queue_command(thread, payload).unwrap();
        message_id
    }

    async fn ask(&self, prompt: &str) {
        let before = self.prompts();
        self.send(SPACE, HarnessId::Mock, prompt);
        self.until("the space hears it", |r| r.prompts() > before && r.idle()).await;
    }

    async fn thread_reports(&self, id: &str) {
        self.create(id, HarnessId::Codex, json!({ "coordinatorId": SPACE })).await;
        let message_id = uuid::Uuid::new_v4().to_string();
        let task = json!({ "chatId": SPACE, "childChatId": id, "messageId": message_id, "title": id });
        self.rpc(methods::REGISTER_DELEGATED_TASK, task).await.unwrap();
        let request: RunRequest = serde_json::from_value(json!({
            "prompt": "go", "harness": "codex", "cwd": std::env::temp_dir().display().to_string(),
            "sandbox": "workspace-write", "access": "full-access",
        }))
        .unwrap();
        self.core.doc_host.queue_command(id, SessionCommandPayload::Run { request, message_id }).unwrap();
    }

    fn row(&self) -> Option<Session> {
        self.core.sessions.session_status(SPACE)
    }

    fn idle(&self) -> bool {
        self.row().is_some_and(|row| row.status == SessionStatus::Idle)
    }

    fn completed(&self) -> Option<String> {
        self.row().and_then(|row| row.last_completed_turn)
    }

    fn prompts(&self) -> usize {
        self.stage.prompts.lock().unwrap().len()
    }

    fn thread(&self, id: &str) -> Thread {
        self.core.workspace.thread(id).unwrap().unwrap()
    }

    fn news(&self) -> (Option<String>, Option<String>, Option<String>) {
        let thread = self.thread(SPACE);
        (self.completed(), thread.last_message_at.map(|at| format!("{at:?}")), thread.last_message_preview)
    }

    fn entries(&self, thread: &str) -> Vec<SessionMessageEntry> {
        self.core.doc_host.open(thread).unwrap().doc().read_entries().unwrap()
    }

    fn openings(&self) -> usize {
        let opens = |e: &SessionMessageEntry| matches!(&e.parts[0], MessagePart::Text { text, .. } if is_opening(text));
        let entries = self.entries(SPACE);
        let found: Vec<_> = entries.iter().filter(|e| e.role == MessageRole::User && opens(e)).collect();
        assert!(found.iter().all(|e| e.id == opening_id(SPACE)));
        found.len()
    }

    fn written(&self) -> Vec<String> {
        self.entries(SPACE)
            .iter()
            .filter(|e| e.role == MessageRole::User)
            .filter_map(|e| match &e.parts[0] {
                MessagePart::Text { text, .. } if wake_notice(text).is_none() => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn parts(&self, thread: &str) -> Vec<(&'static str, String)> {
        self.entries(thread)
            .into_iter()
            .filter(|e| e.role == MessageRole::Assistant)
            .flat_map(|e| e.parts)
            .map(|part| match part {
                MessagePart::Text { text, .. } => ("said", text),
                MessagePart::Reasoning { text, .. } => ("note", text),
                MessagePart::Error { message, .. } => ("error", message),
                MessagePart::Tool { .. } => ("tool", String::new()),
                _ => ("other", String::new()),
            })
            .collect()
    }

    fn said(&self) -> Vec<String> {
        self.parts(SPACE).into_iter().filter(|(kind, _)| *kind == "said").map(|(_, text)| text).collect()
    }

    async fn until(&self, what: &str, met: impl Fn(&Self) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !met(self) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "never: {what}\nrow: {:?}\nparts: {:?}\nprompts: {:?}\nrefused: {:?}",
                self.row(),
                self.parts(SPACE),
                self.stage.prompts.lock().unwrap(),
                self.stage.refusals.lock().unwrap(),
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(600)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_space_speaks_first_once_and_not_again_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::opened(dir.path()).await;
    let check = |rig: &Rig| {
        assert_eq!((rig.openings(), rig.prompts()), (1, 1));
        assert_eq!(rig.said(), ["Hello."]);
        assert!(rig.written().is_empty(), "nothing reads as the person's: {:?}", rig.written());
        let thread = rig.thread(SPACE);
        assert_eq!(thread.last_message_preview.as_deref(), Some("Hello."));
        assert_eq!(thread.title, None);
    };
    check(&rig);
    let prompt = rig.stage.prompts.lock().unwrap()[0].clone();
    assert!(is_opening(&prompt) && prompt.contains("Ship the importer") && prompt.contains("`reply`"), "{prompt}");
    let stage = rig.stage.clone();
    rig.core.shutdown().await;
    drop(rig);
    let rig = Rig::new(dir.path(), &stage);
    settle().await;
    check(&rig);
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_space_made_as_the_engine_stops_still_opens_once() {
    for mid_turn in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let stage = Arc::new(Stage::default());
        stage.next(if mid_turn { vec![Hold("never"), Reply("Hello.")] } else { vec![Reply("Hello.")] });
        let rig = Rig::new(dir.path(), &stage);
        rig.space().await;
        if mid_turn {
            rig.until("it began", |r| r.prompts() == 1).await;
        }
        rig.core.shutdown().await;
        drop(rig);
        stage.turns.lock().unwrap().clear();
        stage.next([Reply("Hello.")]);
        let rig = Rig::new(dir.path(), &stage);
        let rests = |r: &Rig| r.row().is_none_or(|row| row.status == SessionStatus::Idle);
        rig.until("it opens", |r| rests(r) && r.said() == ["Hello."] && !r.thread(SPACE).opening).await;
        settle().await;
        assert_eq!((rig.openings(), rig.said().len()), (1, 1), "mid turn: {mid_turn}");
        assert!(rig.written().is_empty());
        rig.core.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_space_that_cant_open_is_still_made_and_says_why_once() {
    let dir = tempfile::tempdir().unwrap();
    let stage = Arc::new(Stage::default());
    stage.next([Fail]);
    let rig = Rig::new(dir.path(), &stage);
    rig.space().await;
    rig.until("the error shows", |r| r.parts(SPACE).iter().any(|(kind, _)| *kind == "error")).await;
    rig.until("it settles", |r| !r.thread(SPACE).opening).await;
    settle().await;
    assert_eq!((rig.openings(), rig.prompts()), (1, 1));
    assert_eq!(rig.row().unwrap().status, SessionStatus::Errored);
    rig.core.shutdown().await;

    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), &Arc::new(Stage::default()));
    rig.create(SPACE, HarnessId::Opencode, json!({ "role": "coordinator" })).await;
    rig.until("the error shows", |r| r.row().is_some_and(|row| row.status == SessionStatus::Errored)).await;
    rig.until("it settles", |r| !r.thread(SPACE).opening).await;
    settle().await;
    assert_eq!(rig.openings(), 1);
    assert_eq!(rig.prompts(), 0);
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_replies_are_messages_and_the_last_one_is_the_preview() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::opened(dir.path()).await;
    rig.stage.next([Say("Let me look."), Tool("k1"), Reply("**One.**"), Reply("Two."), Say("All said.")]);
    rig.ask("How is it going?").await;
    let note = |text: &str| ("note", text.to_owned());
    let said = |text: &str| ("said", text.to_owned());
    assert_eq!(
        rig.parts(SPACE)[1..],
        [note("Let me look."), ("tool", String::new()), said("**One.**"), said("Two."), note("All said.")]
    );
    let preview = rig.thread(SPACE).last_message_preview.unwrap();
    assert!(preview.contains("Two.") && !preview.contains("All said"), "{preview}");
    assert_eq!(rig.written(), ["How is it going?"]);
    assert!(rig.stage.refusals.lock().unwrap().is_empty());
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_direct_question_never_publishes_internal_notes_without_reply() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::opened(dir.path()).await;
    let before = rig.news();
    rig.stage.next([Say("Let me look."), Tool("k1"), Say("It ships on "), Say("Friday.")]);
    rig.ask("When does it ship?").await;
    assert_eq!(rig.said(), ["Hello."]);
    assert_eq!(rig.parts(SPACE)[1], ("note", "Let me look.".to_owned()));
    let after = rig.news();
    assert!(rig.parts(SPACE).contains(&("note", "It ships on Friday.".to_owned())));
    assert!(!after.2.as_deref().unwrap_or_default().contains("Friday"));
    assert_eq!(after.0, before.0, "notes alone do not announce a new answer");
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_woken_space_that_has_nothing_to_say_is_no_news() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::opened(dir.path()).await;
    let before = rig.news();
    let bell = |rig: &Rig| SessionNotificationState::new(&rig.row().unwrap(), chrono::Utc::now());
    let heard = bell(&rig);
    for (nth, steps) in [vec![Say("Noted.")], vec![Say("Still going."), Silent]].into_iter().enumerate() {
        rig.stage.next(steps);
        rig.thread_reports(&format!("thread-{nth}")).await;
        rig.until("the result wakes it", |r| r.prompts() == nth + 2 && r.idle()).await;
        settle().await;
        assert_eq!(rig.news(), before);
        assert!(bell(&rig).ping_since(&heard, false).is_none(), "a quiet turn doesn't notify");
        assert_eq!(rig.said(), ["Hello."]);
    }
    assert!(rig.parts(SPACE).contains(&("note", "Noted.".into())), "the notes are kept");

    rig.stage.next([Say("Good."), Reply("The parser shipped.")]);
    rig.thread_reports("thread-9").await;
    rig.until("it replies", |r| r.said().len() == 2 && r.idle()).await;
    let after = rig.news();
    assert!(bell(&rig).ping_since(&heard, false).is_some());
    assert_ne!(after.0, before.0);
    assert_eq!(after.2.as_deref(), Some("The parser shipped."));
    assert_eq!(rig.parts("thread-9").iter().filter(|(kind, _)| *kind == "said").count(), 2, "its thread writes as ever");
    assert!(rig.stage.refusals.lock().unwrap().is_empty());
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_space_gets_external_reports_without_promoting_notes_or_notifying() {
    use pacific_proto::agent_messages::{agent_message, delegated_message, quote_headers};

    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::opened(dir.path()).await;
    let report = agent_message("Former lead", "outside", "Internal status");
    let handover = delegated_message("Elsewhere", "other", "Internal handover");
    let quote = quote_headers(&report);
    rig.stage.next([Reply("Thanks.")]);
    rig.ask(&quote).await;
    let before = rig.news();
    let bell = || SessionNotificationState::new(&rig.row().unwrap(), chrono::Utc::now());
    let heard = bell();
    for prompt in [&report, &handover] {
        rig.stage.next([Tool("check"), Say("Internal acknowledgement.")]);
        rig.ask(prompt).await;
        assert!(rig.written().contains(prompt), "delivery still records the envelope");
        assert_eq!(rig.news(), before);
        assert!(bell().ping_since(&heard, false).is_none());
    }
    assert_eq!(rig.said(), ["Hello.", "Thanks."]);
    assert!(rig.parts(SPACE).contains(&("note", "Internal acknowledgement.".into())));
    rig.stage.next([React("👍"), Reply("The change is ready.")]);
    rig.ask(&report).await;
    let reacted = rig.entries(SPACE).into_iter().find(|e| !e.reactions.is_empty()).unwrap();
    assert!(matches!(&reacted.parts[0], MessagePart::Text { text, .. } if text == &quote));
    assert_eq!(rig.news().2.as_deref(), Some("The change is ready."));
    assert!(bell().ping_since(&heard, false).is_some());
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quiet_turn_still_asks_what_it_needs() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::opened(dir.path()).await;
    rig.stage.next([Say("Hm."), Ask]);
    rig.thread_reports("a").await;
    rig.until("it asks", |r| r.row().is_some_and(|row| row.status == SessionStatus::AwaitingInput)).await;
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_sent_during_the_opening_is_answered_too() {
    let dir = tempfile::tempdir().unwrap();
    let stage = Arc::new(Stage::default());
    stage.next([Hold("opening"), Reply("Hello.")]);
    stage.next([Say("A question came in."), Reply("Yes.")]);
    let rig = Rig::new(dir.path(), &stage);
    rig.space().await;
    rig.until("it began", |r| r.prompts() == 1).await;
    rig.send(SPACE, HarnessId::Mock, "Are you there?");
    stage.open("opening");
    rig.until("both are said", |r| r.idle() && r.said() == ["Hello.", "Yes."]).await;
    assert_eq!((rig.openings(), rig.written()), (1, vec!["Are you there?".to_owned()]));
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_threads_write_as_they_did() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path(), &Arc::new(Stage::default()));
    rig.create("plain", HarnessId::Codex, json!({})).await;
    settle().await;
    assert!(rig.entries("plain").is_empty(), "nothing opens it");
    rig.send("plain", HarnessId::Codex, "go");
    rig.until("it answers", |r| {
        r.core.sessions.session_status("plain").is_some_and(|row| row.last_completed_turn.is_some())
    })
    .await;
    let said = |text: &str| ("said", text.to_owned());
    assert_eq!(rig.parts("plain"), [said("The parser "), ("tool", String::new()), said("is done.")]);
    for (method, params) in [
        (methods::REPLY, json!({ "chatId": "plain", "text": "x" })),
        (methods::REACT, json!({ "chatId": "plain", "emoji": "👍" })),
        (methods::STAY_SILENT, json!({ "chatId": "plain" })),
    ] {
        assert!(rig.rpc(method, params).await.unwrap_err().contains("only a space"));
    }
    rig.core.shutdown().await;

    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::opened(dir.path()).await;
    let late = rig.rpc(methods::REPLY, json!({ "chatId": SPACE, "text": "x" })).await.unwrap_err();
    assert!(!late.contains("only a space"), "{late}");
    let blank = rig.rpc(methods::REPLY, json!({ "chatId": SPACE, "text": " " })).await.unwrap_err();
    assert!(blank.contains("needs text"), "{blank}");
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_space_can_react_with_any_emoji_without_replying_or_can_react_then_reply() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::opened(dir.path()).await;

    // 1. Short acknowledgment: react with any emoji, no reply, notes stay hidden.
    rig.stage.next([Say("Just an ack."), React("🙌")]);
    rig.ask("Nice!").await;
    assert_eq!(rig.said(), ["Hello."], "reaction alone doesn't promote notes to a text reply");
    let user_msg = rig
        .entries(SPACE)
        .into_iter()
        .rev()
        .find(|e| e.role == MessageRole::User)
        .unwrap();
    assert_eq!(user_msg.reactions, vec!["🙌"]);

    // 2. React early with 👀 (and a custom emoji 🔥) and then reply cleanly.
    rig.stage.next([React("👀"), React("🔥"), Say("Checking."), Reply("Shipped it.")]);
    rig.ask("Can you check the importer?").await;
    assert_eq!(rig.said(), ["Hello.", "Shipped it."]);
    let second_user = rig
        .entries(SPACE)
        .into_iter()
        .rev()
        .find(|e| e.role == MessageRole::User)
        .unwrap();
    assert_eq!(second_user.reactions, vec!["👀", "🔥"]);

    // 3. Remove a reaction via RPC.
    rig.rpc(
        methods::REACT,
        json!({ "chatId": SPACE, "messageId": second_user.id, "emoji": "👀", "remove": true }),
    )
    .await
    .unwrap();
    let updated = rig
        .entries(SPACE)
        .into_iter()
        .find(|e| e.id == second_user.id)
        .unwrap();
    assert_eq!(updated.reactions, vec!["🔥"]);
    assert!(rig.stage.refusals.lock().unwrap().is_empty());
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proposed_plan_in_a_space_note_without_a_reply_never_creates_an_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::opened(dir.path()).await;
    rig.stage.next([Say("<proposed_plan>\n# Private outline\n1. Check\n2. Review</proposed_plan>")]);
    rig.ask("What is the plan?").await;
    assert!(rig.thread(SPACE).artifacts.is_empty());
    assert!(!rig.said().iter().any(|s| s.contains("pacific://open/drive/")));
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proposed_plan_saves_only_the_deliberate_reply_and_reuses_its_artifact_id() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::opened(dir.path()).await;
    rig.stage.next([
        Say("<proposed_plan>Private notes</proposed_plan>"),
        Tool("progress"),
        Reply("I have a question."),
    ]);
    rig.ask("Status?").await;
    assert!(rig.thread(SPACE).artifacts.is_empty());

    let first = "<proposed_plan>\n# Importer\n\n- Verify</proposed_plan>";
    rig.stage.next([Reply(first), Say("Private follow-up")]);
    rig.ask("Plan it").await;
    let thread = rig.thread(SPACE);
    assert_eq!(thread.artifacts.len(), 1);
    let saved = &thread.artifacts[0];
    assert!(saved.title.contains("Importer"));
    let preview = thread.last_message_preview.unwrap();
    assert!(preview.contains("Importer") && !preview.contains("proposed_plan") && !preview.contains("Drive"));
    assert!(rig.said().iter().any(|line| line == "Plan saved on this device."));
    assert!(!rig.said().iter().any(|line| line.contains("pacific://open/drive/")), "a local id cannot open a Drive file");
    let params = json!({ "chatId": SPACE, "id": saved.id });
    assert_eq!(rig.rpc(methods::READ_ARTIFACT, params.clone()).await.unwrap()["text"], "# Importer\n\n- Verify");
    rig.stage.next([Reply(first)]);
    rig.ask("Repeat").await;
    assert_eq!(rig.thread(SPACE).artifacts, thread.artifacts);

    rig.core.shutdown().await;
    drop(rig);
    let rig = Rig::new(dir.path(), &Arc::new(Stage::default()));
    rig.stage.next([Reply("<proposed_plan># Revised importer\n\n- Verify again</proposed_plan>")]);
    rig.ask("Edit").await;
    let edited = rig.thread(SPACE);
    assert_eq!(edited.artifacts.len(), 1);
    assert_eq!(edited.artifacts[0].id, saved.id);
    assert_eq!(rig.rpc(methods::READ_ARTIFACT, params).await.unwrap()["text"], "# Revised importer\n\n- Verify again");
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proposed_plan_split_over_tokens_is_clean_before_and_after_done() {
    let dir = tempfile::tempdir().unwrap();
    let stage = Arc::new(Stage::default());
    let rig = Rig::new(dir.path(), &stage);
    rig.create("regular", HarnessId::Mock, json!({})).await;
    stage.next([Say("<pro"), Say("posed_plan>\n# Launch\n\n- Go</pro"), Hold("end"), Say("posed_plan>")]);
    rig.send("regular", HarnessId::Mock, "Plan");
    let words = || rig.parts("regular").into_iter().map(|(_, words)| words).collect::<Vec<_>>();
    rig.until("partial plan", |_| words().iter().any(|s| s.contains("Launch"))).await;
    assert_eq!(words(), ["# Launch\n\n- Go"]);
    assert!(rig.thread("regular").artifacts.is_empty());
    stage.open("end");
    rig.until("plan saved", |r| !r.thread("regular").artifacts.is_empty() && words().len() == 2).await;
    assert_eq!(words()[0], "# Launch\n\n- Go");
    assert_eq!(words()[1], "Plan saved on this device.");
    let replay: String = rig.core.sessions.subscribe("regular", 0).unwrap().0.into_iter()
        .filter_map(|event| match event.event {
            AgentEvent::TextDelta { text } => Some(text),
            _ => None,
        }).collect();
    assert_eq!(replay, "# Launch\n\n- Go");
    rig.core.shutdown().await;
}

#[path = "support/scripted_edge.rs"]
mod edge;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_published_space_plan_links_to_the_drive_file_and_updates_the_same_revision_chain() {
    let (url, seen) = edge::scripted_edge(|request, raw| {
        if request.starts_with("POST /drive/") && request.ends_with("/write") {
            let body: Value = serde_json::from_str(raw).unwrap();
            let rev = body["rev"].as_u64().unwrap_or(0) + 1;
            return (200, json!({"id": "file-123", "path": body["path"], "rev": rev}).to_string());
        }
        (404, json!({"error":"not_found"}).to_string())
    }).await;
    let dir = tempfile::tempdir().unwrap();
    let stage = Arc::new(Stage::default());
    stage.next([Reply("Hello.")]);
    let rig = Rig::with_edge(dir.path(), &stage, Some(pacific_engine::EdgeConfig::with_static_token(url, "test-user")));
    rig.space().await;
    rig.until("opening", |r| r.idle() && r.completed().is_some() && !r.thread(SPACE).opening).await;
    stage.next([Say("Private note"), Reply("<proposed_plan># First</proposed_plan>")]);
    rig.ask("Make the plan").await;
    stage.next([Reply("<proposed_plan># Revised</proposed_plan>")]);
    rig.ask("Revise it").await;
    let artifacts = rig.thread(SPACE).artifacts;
    assert_eq!(artifacts.len(), 1);
    let link = "[Open in Drive](pacific://open/drive/file-123)";
    assert_eq!(rig.said().iter().filter(|line| *line == link).count(), 2);
    let writes: Vec<Value> = seen.lock().unwrap().iter()
        .filter(|(path, _)| path.ends_with("/write"))
        .map(|(_, raw)| serde_json::from_str(raw).unwrap()).collect();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert_eq!(writes[0]["artifactId"], artifacts[0].id);
    assert_eq!(writes[0]["text"], "# First");
    assert!(writes[0].get("rev").is_none());
    assert_eq!(writes[1]["artifactId"], artifacts[0].id);
    assert_eq!(writes[1]["text"], "# Revised");
    assert_eq!(writes[1]["rev"], 1);
    assert_eq!(writes[1]["path"], writes[0]["path"]);
    rig.core.shutdown().await;
}
