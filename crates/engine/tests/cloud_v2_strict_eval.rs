//! Strict, adversarial, end-to-end Rust evaluation suite for Pacific Cloud v2.
//!
//! Uses real git repos (`git init --bare` + source + target), real child processes
//! for `.agents/setup` and `.agents/resume`, real SQLite WAL stores, real Loro CRDT
//! docs, real PTYs, and real `EngineCore` / `EngineRpc` wiring.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use flate2::Compression;
use flate2::write::GzEncoder;
use futures::StreamExt;
use futures::stream::BoxStream;
use pacific_doc::{
    HostHandoffMeta, MessagePart, MessageRole, MessageStatus, SessionCommandPayload,
    SessionMessageEntry,
};
use pacific_engine::cloud_disk::{self, BOATIGNORE_END, BOATIGNORE_ENTRIES, BOATIGNORE_START};
use pacific_engine::cloud_hooks::{self, HookOutcome, ResumeOpts, SetupOpts, WakeKind};
use pacific_engine::handoff::{
    HANDOFF_VERSION, HandoffError, MAX_UNTRACKED_FILE_BYTES, NativeSessionExportRequest,
    NativeSessionRoots, apply_handoff_bundle, build_handoff_bundle, encode_claude_project_dir,
    remap_jsonl_cwd,
};
use pacific_engine::wake_update::{self, Found, Limits, Steps};
use pacific_engine::{EngineCore, HarnessRegistry};
use pacific_harness::{Harness, HarnessError, RunControls};
use pacific_preview::catalog::Catalog;
use pacific_preview::discovery::Listener;
use pacific_proto::{
    AgentEvent, CLOUD_HARNESSES, CloudSession, CloudSnapshotInfo, CloudState, DoneStatus,
    HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel, SteeringMode,
};
use pacific_rpc::{Caller, RpcService, methods};
use tokio::sync::Notify;

// Serializes tests that temporarily mutate process-global env vars (e.g. AMP_ORB).
static ENV_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl EnvRestore {
    fn set(vars: &[(&'static str, &str)]) -> Self {
        let mut prev = Vec::with_capacity(vars.len());
        for &(k, v) in vars {
            prev.push((k, std::env::var_os(k)));
            unsafe { std::env::set_var(k, v) };
        }
        Self(prev)
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (k, old) in self.0.drain(..) {
            match old {
                Some(v) => unsafe { std::env::set_var(k, v) },
                None => unsafe { std::env::remove_var(k) },
            }
        }
    }
}

#[derive(Clone)]
struct RecordingHarness {
    id: HarnessId,
    requests: Arc<Mutex<Vec<RunRequest>>>,
    session_id: String,
    hold: Arc<AtomicBool>,
    release: Arc<Notify>,
}

impl RecordingHarness {
    fn new(id: HarnessId, session_id: &str) -> Self {
        Self {
            id,
            requests: Arc::new(Mutex::new(Vec::new())),
            session_id: session_id.to_owned(),
            hold: Arc::new(AtomicBool::new(false)),
            release: Arc::new(Notify::new()),
        }
    }

    fn captured(&self) -> Vec<RunRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Harness for RecordingHarness {
    fn id(&self) -> HarnessId {
        self.id
    }
    fn display_name(&self) -> &str {
        self.id.as_str()
    }
    fn supports_steering(&self) -> bool {
        false
    }
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[ReasoningLevel::Medium]
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(vec![])
    }
    async fn run(
        &self,
        request: RunRequest,
        _controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        self.requests.lock().unwrap().push(request.clone());
        let hold = self.hold.load(Ordering::SeqCst) || request.prompt.contains("__HOLD__");
        let release = self.release.clone();
        let harness = self.id;
        let session_id = request
            .resume
            .clone()
            .unwrap_or_else(|| self.session_id.clone());
        let cwd = request.cwd.clone();
        let reply = format!("ok:{}", request.prompt);
        let (tx, rx) = futures::channel::mpsc::unbounded();
        tokio::spawn(async move {
            let _ = tx.unbounded_send(Ok(AgentEvent::SessionStarted {
                harness,
                model: "eval-model".into(),
                tools: vec![],
                cwd,
                session_id: session_id.clone(),
                assistant_message_id: uuid::Uuid::new_v4().to_string(),
            }));
            if hold {
                release.notified().await;
            }
            let _ = tx.unbounded_send(Ok(AgentEvent::TextDelta { text: reply }));
            let _ = tx.unbounded_send(Ok(AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: Some(session_id),
            }));
        });
        Ok(rx.boxed())
    }
}

fn assemble_core(dir: &Path, device_id: &str, harnesses: Vec<Arc<dyn Harness>>) -> EngineCore {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("device-id"), device_id).unwrap();
    let registry = HarnessRegistry::new();
    for h in harnesses {
        registry.register(h);
    }
    let core = EngineCore::assemble(dir, Arc::new(registry), HarnessId::Mock, None)
        .expect("EngineCore::assemble");
    core.sessions.set_no_ipc_port();
    core
}

async fn wait_for(mut cond: impl FnMut() -> bool, timeout: Duration, what: &str) {
    let deadline = tokio::time::Instant::now() + timeout;
    while !cond() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out after {timeout:?} waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn queue_run(
    core: &EngineCore,
    chat_id: &str,
    msg_id: &str,
    prompt: &str,
    harness: Option<HarnessId>,
    resume: Option<&str>,
) {
    core.doc_host
        .queue_command(
            chat_id,
            SessionCommandPayload::Run {
                request: RunRequest {
                    mcp: None,
                    prompt: prompt.into(),
                    harness,
                    model: None,
                    reasoning: None,
                    model_options: Default::default(),
                    cwd: "~".into(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    auto_approve: true,
                    access: Default::default(),
                    plan: false,
                    code_mode: false,
                    pacific_mcp_only: false,
                    attachments: Vec::new(),
                    worktree: None,
                    resume: resume.map(str::to_owned),
                    env: Default::default(),
                    extra_mcp: Vec::new(),
                    system_instructions: None,
                    disable_native_subagents: false,
                },
                message_id: msg_id.into(),
            },
        )
        .expect("queue run command");
}

fn push_text(
    handle: &pacific_engine::ThreadDocHandle,
    id: &str,
    role: MessageRole,
    text: &str,
    device_id: &str,
    ts: i64,
) {
    handle
        .doc()
        .push_message(&SessionMessageEntry {
            id: id.into(),
            role,
            parts: vec![MessagePart::Text {
                id: format!("{id}-t0"),
                text: text.into(),
            }],
            created_at: ts,
            device_id: device_id.into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        })
        .unwrap();
}

fn complete_assistant_count(core: &EngineCore, chat_id: &str) -> usize {
    core.doc_host
        .open(chat_id)
        .ok()
        .and_then(|h| h.doc().read_entries().ok())
        .unwrap_or_default()
        .iter()
        .filter(|e| e.role == MessageRole::Assistant && e.status == Some(MessageStatus::Complete))
        .count()
}

fn complete_assistant_texts(core: &EngineCore, chat_id: &str) -> Vec<String> {
    core.doc_host
        .open(chat_id)
        .ok()
        .and_then(|h| h.doc().read_entries().ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.role == MessageRole::Assistant && e.status == Some(MessageStatus::Complete))
        .filter_map(|e| {
            e.parts.into_iter().find_map(|p| match p {
                MessagePart::Text { text, .. } => Some(text),
                _ => None,
            })
        })
        .collect()
}

// ============================================================================
// 1. Park-Not-Kill Sleep, SQLite WAL Checkpoint & Warm Wake
// ============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn inv1_park_refuses_busy_holds_while_parked_checkpoints_wal_and_wakes_losslessly() {
    let tmp = tempfile::tempdir().unwrap();
    let chat = "chat-park-eval";
    let harness = Arc::new(RecordingHarness::new(HarnessId::Mock, "sess-park"));
    let core = assemble_core(tmp.path(), "cloud-park-1", vec![harness.clone()]);
    core.workspace
        .create_thread_hosted(chat, None, Some("cloud-park-1"), None, None, None, None, None)
        .unwrap();
    core.workspace.rename_thread(chat, "Park Eval").unwrap();

    // Busy engine: queue a waiting command while work is held so it sits pending in the chat doc.
    core.doc_host.hold_work();
    queue_run(&core, chat, "m-busy", "waiting before park", None, None);
    let busy_err = core
        .doc_host
        .quiesce_for_sleep_opts(true, false)
        .await
        .expect_err("waiting command in chat doc must cause quiesce_for_sleep_opts(true, false) to refuse");
    assert!(
        busy_err.contains("waiting"),
        "expected waiting-command refusal, got: {busy_err}"
    );
    assert!(!core.doc_host.is_parked(), "refused park must not set is_parked()");

    // Note: refusal lifted quiesce, so the pending message now drains cleanly.
    wait_for(
        || complete_assistant_count(&core, chat) == 1,
        Duration::from_secs(10),
        "pending command to finish after refused park",
    )
    .await;

    // Idle engine: park-not-kill succeeds and marks parked + quiesced.
    assert_eq!(core.doc_host.wake_epoch(), 0);
    core.doc_host
        .quiesce_for_sleep_opts(true, false)
        .await
        .expect("idle engine must park cleanly");
    assert!(core.doc_host.is_parked(), "parked flag must be true");
    assert!(core.doc_host.is_quiesced(), "quiesce must stay held while parked");

    // Flush and checkpoint SQLite WAL cleanly.
    core.doc_host.flush_all();
    core.workspace.flush();
    assert!(
        core.doc_host.checkpoint_store(),
        "SQLite WAL checkpoint must succeed cleanly"
    );

    // Queue 3 commands while parked: none may run and quiesce must NOT auto-lift.
    queue_run(&core, chat, "m-park-1", "parked one", None, None);
    queue_run(&core, chat, "m-park-2", "parked two", None, None);
    queue_run(&core, chat, "m-park-3", "parked three", None, None);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(core.doc_host.is_parked(), "parked must not auto-clear");
    assert!(core.doc_host.is_quiesced(), "quiesce must not auto-lift while parked");
    assert_eq!(
        harness.captured().len(),
        1,
        "no command may execute while engine is parked"
    );

    // Warm wake sequence (mirrors HeadlessRpc WAKE_FROM_SLEEP): bump wake_epoch and wake_from_park().
    let epoch = core.doc_host.next_wake_epoch();
    assert_eq!(epoch, 1);
    assert_eq!(core.doc_host.wake_epoch(), 1);
    assert!(core.doc_host.wake_from_park(), "first wake must report was_parked=true");
    assert!(!core.doc_host.is_parked(), "wake must clear is_parked()");
    assert!(!core.doc_host.is_quiesced(), "wake must lift quiesce");
    assert!(
        !core.doc_host.wake_from_park(),
        "second wake when not parked must return false"
    );

    // All 3 queued commands must drain with zero lost and zero duplicated.
    wait_for(
        || complete_assistant_count(&core, chat) == 4,
        Duration::from_secs(10),
        "all 3 parked commands to drain after wake",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let prompts: Vec<String> = harness
        .captured()
        .into_iter()
        .map(|r| r.prompt)
        .collect();
    assert_eq!(prompts.len(), 4, "zero lost or duplicated commands: {prompts:?}");
    for expected in ["waiting before park", "parked one", "parked two", "parked three"] {
        assert_eq!(
            prompts.iter().filter(|p| p.as_str() == expected).count(),
            1,
            "command {expected:?} must run exactly once: {prompts:?}"
        );
    }

    // Confirm persisted snapshot survived checkpointing by checking the store directly.
    let saved = core.doc_host.store().load_snapshot(chat).unwrap();
    assert!(saved.is_some(), "chat doc snapshot must be persisted in SQLite");
    let texts = complete_assistant_texts(&core, chat);
    for expected in ["ok:parked one", "ok:parked two", "ok:parked three"] {
        assert!(texts.iter().any(|t| t == expected), "missing {expected} in {texts:?}");
    }

    core.shutdown().await;
}

// ============================================================================
// 2. Decoupled `wake_update` & `.boatignore`
// ============================================================================

#[derive(Default)]
struct EvalSteps {
    found: Mutex<Option<anyhow::Result<Found>>>,
    installs: AtomicUsize,
    restarts: AtomicUsize,
    failures: Mutex<Vec<String>>,
    restart_signal: Notify,
}

impl EvalSteps {
    fn new(found: Found) -> Self {
        Self {
            found: Mutex::new(Some(Ok(found))),
            ..Self::default()
        }
    }
}

#[async_trait]
impl Steps for EvalSteps {
    async fn check(&self) -> anyhow::Result<Found> {
        self.found.lock().unwrap().take().expect("checked once")
    }
    fn busy(&self) -> bool {
        false
    }
    async fn install(&self, _limit: Duration) -> anyhow::Result<()> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn install_failed(&self, version: &str) {
        self.failures.lock().unwrap().push(version.to_owned());
    }
    async fn restart(&self, _trial_limit: Duration) -> anyhow::Result<()> {
        self.restarts.fetch_add(1, Ordering::SeqCst);
        self.restart_signal.notify_one();
        Ok(())
    }
    fn restart_never_came(&self) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn inv2_decoupled_wake_update_defers_normal_and_gates_breaking_min_cloud_version() {
    // 1. Normal newer update returns "deferredToBackground" immediately (< 200ms).
    let steps = EvalSteps::new(Found::Deferred("99.0.0".into()));
    let started = Instant::now();
    let result = wake_update::gate(&steps, wake_update::LIMITS).await;
    let elapsed = started.elapsed();
    assert_eq!(result, "deferredToBackground");
    assert!(
        elapsed < Duration::from_millis(200),
        "deferred wake update took too long: {elapsed:?}"
    );
    assert_eq!(steps.installs.load(Ordering::SeqCst), 0);
    assert_eq!(steps.restarts.load(Ordering::SeqCst), 0);
    assert!(steps.failures.lock().unwrap().is_empty());

    // 2. Verify manifest gating logic directly against current_version().
    let current = pacific_update::current_version();
    let cur_semver = semver::Version::parse(current).expect("current_version must be semver");
    let newer_ver = semver::Version::new(cur_semver.major + 1, 0, 0).to_string();
    let breaking_manifest: pacific_update::Manifest = serde_json::from_str(&format!(
        r#"{{"version":"{newer_ver}","minCloudVersion":"{newer_ver}"}}"#
    ))
    .unwrap();
    let equal_manifest: pacific_update::Manifest = serde_json::from_str(&format!(
        r#"{{"version":"{newer_ver}","minCloudVersion":"{current}"}}"#
    ))
    .unwrap();
    let normal_manifest: pacific_update::Manifest =
        serde_json::from_str(&format!(r#"{{"version":"{newer_ver}"}}"#)).unwrap();

    assert!(pacific_update::manifest_requires_cloud_update(
        &breaking_manifest,
        current
    ));
    assert!(!pacific_update::manifest_requires_cloud_update(
        &equal_manifest,
        current
    ));
    assert!(!pacific_update::manifest_requires_cloud_update(
        &normal_manifest,
        current
    ));

    // 3. Breaking minCloudVersion STILL gates wake, installs, and triggers restart.
    let breaking = Arc::new(EvalSteps::new(Found::Newer(newer_ver)));
    let limits = Limits {
        check: Duration::from_millis(200),
        install: Duration::from_millis(200),
        restart: Duration::from_secs(60),
        trial: Duration::from_secs(1),
    };
    let gate_task = {
        let breaking = breaking.clone();
        tokio::spawn(async move { wake_update::gate(breaking.as_ref(), limits).await })
    };
    tokio::time::timeout(Duration::from_secs(2), breaking.restart_signal.notified())
        .await
        .expect("breaking update must trigger restart");
    assert_eq!(breaking.installs.load(Ordering::SeqCst), 1);
    assert_eq!(breaking.restarts.load(Ordering::SeqCst), 1);
    assert!(!gate_task.is_finished(), "work must remain held until restart");
    gate_task.abort();
}

#[test]
fn inv2_ensure_boatignore_is_idempotent_and_preserves_custom_patterns_above_and_below() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let boatignore = home.join(".boatignore");

    // Initial write creates managed block with all entries.
    assert!(cloud_disk::ensure_boatignore(home).unwrap());
    let first = std::fs::read_to_string(&boatignore).unwrap();
    assert!(first.contains(BOATIGNORE_START));
    assert!(first.contains(BOATIGNORE_END));
    for entry in BOATIGNORE_ENTRIES {
        assert!(first.contains(entry), "missing managed entry: {entry}");
    }
    // Second run is strictly a no-op.
    assert!(!cloud_disk::ensure_boatignore(home).unwrap());

    // Custom patterns above and below survive updates and stale managed entries are replaced.
    let initial = format!(
        "# user top comment\ncustom-top/\n\n{BOATIGNORE_START}\nstale-old-entry/\n{BOATIGNORE_END}\n\ncustom-bottom/\n*.local-tmp\n"
    );
    std::fs::write(&boatignore, &initial).unwrap();
    assert!(cloud_disk::ensure_boatignore(home).unwrap());
    let merged = std::fs::read_to_string(&boatignore).unwrap();
    assert!(merged.starts_with("# user top comment\ncustom-top/\n\n"));
    assert!(merged.contains("custom-bottom/\n*.local-tmp\n"));
    assert!(!merged.contains("stale-old-entry/"));
    for entry in BOATIGNORE_ENTRIES {
        assert!(merged.contains(entry), "missing managed entry after merge: {entry}");
    }
    let start_pos = merged.find(BOATIGNORE_START).unwrap();
    let end_pos = merged.find(BOATIGNORE_END).unwrap();
    assert!(merged.find("custom-top/").unwrap() < start_pos);
    assert!(merged.find("custom-bottom/").unwrap() > end_pos);

    // Repeated runs remain strictly idempotent with exact byte equality.
    assert!(!cloud_disk::ensure_boatignore(home).unwrap());
    assert!(!cloud_disk::ensure_boatignore(home).unwrap());
    assert_eq!(std::fs::read_to_string(&boatignore).unwrap(), merged);
}

// ============================================================================
// 3. `.agents/setup` & `.agents/resume` Real Subprocess Adversarial Evals
// ============================================================================

#[cfg(unix)]
fn write_exec_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
fn pid_alive(pid: libc::pid_t) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn inv3_setup_env_strips_amp_orb_kills_orphan_group_and_handles_exit_and_timeout() {
    let _serial = ENV_SERIAL.lock().await;
    let _restore = EnvRestore::set(&[("AMP_ORB", "1"), ("AMP_ORB_TOKEN", "should-be-stripped")]);

    let repo = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let pidfile = data.path().join("orphan.pid");

    // 1. Setup exits 0 after spawning an orphaned background sleeper; verify env + group kill.
    write_exec_script(
        &repo.path().join(".agents/setup"),
        &format!(
            "#!/bin/sh\n\
             echo \"CLOUD=${{PACIFIC_CLOUD:-unset}} PREWARM=${{PACIFIC_CLOUD_PREWARM:-unset}} CHAT=${{PACIFIC_CHAT_ID:-unset}} AMP=${{AMP_ORB:-unset}} AMP_TOK=${{AMP_ORB_TOKEN:-unset}}\"\n\
             sleep 60 </dev/null >/dev/null 2>&1 &\n\
             echo $! > '{}'\n\
             exit 0\n",
            pidfile.display()
        ),
    );
    let outcome = cloud_hooks::run_setup(
        repo.path(),
        data.path(),
        SetupOpts {
            prewarm: true,
            chat_id: Some("chat-setup-1".into()),
            timeout: Duration::from_secs(5),
        },
    )
    .await;
    assert!(matches!(outcome, HookOutcome::Succeeded { .. }), "{outcome:?}");

    let log = cloud_hooks::read_hook_log(data.path(), "setup", 0);
    assert!(log.exists);
    assert!(log.content.contains("CLOUD=1"), "{}", log.content);
    assert!(log.content.contains("PREWARM=1"), "{}", log.content);
    assert!(log.content.contains("CHAT=chat-setup-1"), "{}", log.content);
    assert!(log.content.contains("AMP=unset"), "{}", log.content);
    assert!(log.content.contains("AMP_TOK=unset"), "{}", log.content);

    let orphan_pid: libc::pid_t = std::fs::read_to_string(&pidfile)
        .expect("pidfile written")
        .trim()
        .parse()
        .expect("numeric pid");
    // Give the kernel a brief moment to reap after SIGKILL.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !pid_alive(orphan_pid),
        "orphaned background sleeper pid {orphan_pid} must be DEAD after run_setup returns"
    );

    // 2. Non-zero exit (42) writes output to setup.log and returns Failed without crashing.
    write_exec_script(
        &repo.path().join(".agents/setup"),
        "#!/bin/sh\necho 'setup exploded on stderr' >&2\necho \"PREWARM=${PACIFIC_CLOUD_PREWARM:-unset}\"\nexit 42\n",
    );
    let failed = cloud_hooks::run_setup(
        repo.path(),
        data.path(),
        SetupOpts {
            prewarm: false,
            chat_id: None,
            timeout: Duration::from_secs(5),
        },
    )
    .await;
    assert!(
        matches!(
            failed,
            HookOutcome::Failed {
                exit_code: Some(42),
                timed_out: false,
                ..
            }
        ),
        "{failed:?}"
    );
    let fail_log = cloud_hooks::read_hook_log(data.path(), "setup", 0);
    assert!(fail_log.exists);
    assert!(fail_log.content.contains("setup exploded on stderr"), "{}", fail_log.content);
    assert!(fail_log.content.contains("PREWARM=unset"), "{}", fail_log.content);

    // 3. Timeout kills stray process group and returns Failed { timed_out: true }.
    let timeout_pidfile = data.path().join("timeout-orphan.pid");
    write_exec_script(
        &repo.path().join(".agents/setup"),
        &format!(
            "#!/bin/sh\n\
             echo 'starting long setup'\n\
             sleep 60 </dev/null >/dev/null 2>&1 &\n\
             echo $! > '{}'\n\
             sleep 10\n",
            timeout_pidfile.display()
        ),
    );
    let timed = cloud_hooks::run_setup(
        repo.path(),
        data.path(),
        SetupOpts {
            prewarm: false,
            chat_id: Some("chat-timeout".into()),
            timeout: Duration::from_millis(300),
        },
    )
    .await;
    assert!(
        matches!(timed, HookOutcome::Failed { timed_out: true, .. }),
        "{timed:?}"
    );
    let t_log = cloud_hooks::read_hook_log(data.path(), "setup", 0);
    assert!(t_log.content.contains("starting long setup"), "{}", t_log.content);
    let t_pid: libc::pid_t = std::fs::read_to_string(&timeout_pidfile)
        .expect("timeout pidfile written")
        .trim()
        .parse()
        .expect("numeric timeout pid");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !pid_alive(t_pid),
        "timed-out setup stray sleeper pid {t_pid} must be DEAD"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn inv3_resume_env_wake_kinds_and_background_detachment_plus_log_traversal_rejection() {
    let _serial = ENV_SERIAL.lock().await;
    let _restore = EnvRestore::set(&[("AMP_ORB", "1"), ("AMP_ORB_EXTRA", "leak")]);

    let repo = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();

    // 1. Verify initial | warm | cold wake kinds and strictly unset AMP_ORB.
    write_exec_script(
        &repo.path().join(".agents/resume"),
        "#!/bin/sh\necho \"CLOUD=${PACIFIC_CLOUD:-unset} CHAT=${PACIFIC_CHAT_ID:-unset} KIND=${PACIFIC_WAKE_KIND:-unset} AMP=${AMP_ORB:-unset} AMP_X=${AMP_ORB_EXTRA:-unset}\"\n",
    );
    for (kind, expected_str) in [
        (WakeKind::Initial, "initial"),
        (WakeKind::Warm, "warm"),
        (WakeKind::Cold, "cold"),
    ] {
        let outcome = cloud_hooks::run_resume(
            repo.path(),
            data.path(),
            ResumeOpts {
                chat_id: Some("chat-r1".into()),
                wake_kind: kind,
                block_budget: Duration::from_secs(5),
            },
        )
        .await;
        assert!(matches!(outcome, HookOutcome::Succeeded { .. }), "{outcome:?}");
        let log = cloud_hooks::read_hook_log(data.path(), "resume", 0);
        assert!(log.exists);
        assert!(log.content.contains("CLOUD=1"), "{}", log.content);
        assert!(log.content.contains("CHAT=chat-r1"), "{}", log.content);
        assert!(
            log.content.contains(&format!("KIND={expected_str}")),
            "expected KIND={expected_str} in {}",
            log.content
        );
        assert!(log.content.contains("AMP=unset"), "{}", log.content);
        assert!(log.content.contains("AMP_X=unset"), "{}", log.content);
    }

    // 2. Background detachment: sleeps 1.5s then writes "done" to sentinel file.
    let sentinel = data.path().join("resume-sentinel.txt");
    write_exec_script(
        &repo.path().join(".agents/resume"),
        &format!(
            "#!/bin/sh\nsleep 1.5\nprintf done > '{}'\n",
            sentinel.display()
        ),
    );
    let started = Instant::now();
    let outcome = cloud_hooks::run_resume(
        repo.path(),
        data.path(),
        ResumeOpts {
            chat_id: Some("chat-r2".into()),
            wake_kind: WakeKind::Warm,
            block_budget: Duration::from_millis(300),
        },
    )
    .await;
    let elapsed = started.elapsed();
    assert!(
        matches!(outcome, HookOutcome::Backgrounded { .. }),
        "expected Backgrounded, got {outcome:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(250) && elapsed < Duration::from_millis(1000),
        "expected return around ~300-600ms, got {elapsed:?}"
    );
    assert!(
        !sentinel.exists(),
        "sentinel must not exist yet when returning early at {elapsed:?}"
    );
    wait_for(
        || std::fs::read_to_string(&sentinel).ok().as_deref() == Some("done"),
        Duration::from_millis(2500),
        "detached background .agents/resume to write sentinel",
    )
    .await;

    // 3. read_hook_log rejects path traversal cleanly and reads setup/resume logs accurately.
    std::fs::write(data.path().join("env"), "SECRET_ENV=1").unwrap();
    for bad in ["../env", "../../etc/passwd", "arbitrary", "setup/../resume", "setup.log"] {
        let res = cloud_hooks::read_hook_log(data.path(), bad, 4096);
        assert!(!res.exists, "path traversal hook {bad:?} must be rejected");
        assert!(res.hook.is_empty(), "hook must be empty for {bad:?}");
        assert!(res.content.is_empty(), "content must be empty for {bad:?}");
    }
    std::fs::create_dir_all(data.path().join("logs")).unwrap();
    std::fs::write(data.path().join("logs/setup.log"), "setup-ok-body").unwrap();
    std::fs::write(data.path().join("logs/resume.log"), "resume-ok-body").unwrap();
    let s = cloud_hooks::read_hook_log(data.path(), "setup", 4096);
    assert!(s.exists && s.hook == "setup" && s.content == "setup-ok-body");
    let r = cloud_hooks::read_hook_log(data.path(), "resume", 4096);
    assert!(r.exists && r.hook == "resume" && r.content == "resume-ok-body");
}

// ============================================================================
// 4. Real-Git Adversarial Handoff Bundles + Conflict-Safe Auto-Worktree + Security
// ============================================================================

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn git_allow_fail(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("spawn git")
}

fn init_real_git_topology() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin.git");
    let src = tmp.path().join("src_repo");
    let dst = tmp.path().join("dst_repo");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-b", "main"]);

    git(tmp.path(), &["clone", origin.to_str().unwrap(), src.to_str().unwrap()]);
    git(&src, &["config", "user.name", "Eval Src"]);
    git(&src, &["config", "user.email", "src@example.com"]);
    git(&src, &["checkout", "-b", "main"]);
    std::fs::write(src.join(".gitignore"), ".env\n").unwrap();
    std::fs::write(src.join("staged.txt"), "base staged\n").unwrap();
    std::fs::write(src.join("unstaged.txt"), "base unstaged\n").unwrap();
    std::fs::write(src.join("image.png"), [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]).unwrap();
    git(&src, &["add", "."]);
    git(&src, &["commit", "-m", "initial commit"]);
    git(&src, &["push", "-u", "origin", "main"]);

    git(tmp.path(), &["clone", origin.to_str().unwrap(), dst.to_str().unwrap()]);
    git(&dst, &["config", "user.name", "Eval Dst"]);
    git(&dst, &["config", "user.email", "dst@example.com"]);
    (tmp, origin, src, dst)
}

fn craft_tar_gz(entries: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let enc = GzEncoder::new(&mut out, Compression::fast());
        let mut builder = tar::Builder::new(enc);
        for &(name, etype, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(etype);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            // Write raw path directly into header to bypass tar crate's path validation.
            let bytes = name.as_bytes();
            let old = header.as_old_mut();
            let n = bytes.len().min(old.name.len());
            old.name[..n].copy_from_slice(&bytes[..n]);
            header.set_cksum();
            if etype == tar::EntryType::Regular {
                builder.append(&header, data).unwrap();
            } else {
                builder.append(&header, std::io::empty()).unwrap();
            }
        }
        builder.into_inner().unwrap().finish().unwrap();
    }
    out
}

#[test]
fn inv4_real_git_bundle_roundtrip_excludes_secrets_oversized_and_escaping_symlinks() {
    let (tmp, origin, src, dst) = init_real_git_topology();
    let origin_refs_before = git(&origin, &["for-each-ref"]);

    // Branch feat/cloud-v2 with 3 unpushed commits.
    git(&src, &["checkout", "-b", "feat/cloud-v2"]);
    for i in 1..=3 {
        std::fs::write(src.join(format!("c{i}.txt")), format!("commit {i}\n")).unwrap();
        git(&src, &["add", &format!("c{i}.txt")]);
        git(&src, &["commit", "-m", &format!("unpushed {i}")]);
    }
    let expected_head = git(&src, &["rev-parse", "HEAD"]);

    // Staged text edit + PNG-like binary change.
    std::fs::write(src.join("staged.txt"), "staged edit line\n").unwrap();
    let png_bytes: Vec<u8> = (0u8..=255)
        .cycle()
        .take(512)
        .enumerate()
        .map(|(i, b)| b ^ ((i * 31) as u8))
        .collect();
    let mut binary_payload = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    binary_payload.extend_from_slice(&png_bytes);
    std::fs::write(src.join("image.png"), &binary_payload).unwrap();
    git(&src, &["add", "staged.txt", "image.png"]);

    // Unstaged text edit.
    std::fs::write(src.join("unstaged.txt"), "unstaged edit line\n").unwrap();

    // Untracked normal file, .gitignore'd .env secret, 6 MiB oversized file, escaping symlink.
    std::fs::write(src.join("notes.txt"), "keep me\n").unwrap();
    std::fs::write(src.join(".env"), "API_KEY=super-secret\n").unwrap();
    let six_mib = vec![0x41u8; 6 * 1024 * 1024];
    assert!(six_mib.len() as u64 > MAX_UNTRACKED_FILE_BYTES);
    std::fs::write(src.join("oversized.bin"), &six_mib).unwrap();

    #[cfg(unix)]
    {
        let secret_outside = tmp.path().join("outside-secret.pem");
        std::fs::write(&secret_outside, "PRIVATE KEY MATERIAL\n").unwrap();
        std::os::unix::fs::symlink(&secret_outside, src.join("escape-link")).unwrap();
    }

    let built = build_handoff_bundle(&src, None).expect("build_handoff_bundle");
    assert_eq!(built.manifest.version, HANDOFF_VERSION);
    assert_eq!(built.manifest.branch.as_deref(), Some("feat/cloud-v2"));
    assert_eq!(built.manifest.head_sha, expected_head);
    assert_eq!(built.manifest.unpushed_commits, 3);
    assert!(
        built.manifest.skipped_files.contains(&"oversized.bin".to_owned()),
        "6 MiB file must be in skipped_files: {:?}",
        built.manifest.skipped_files
    );
    #[cfg(unix)]
    assert!(
        built.manifest.skipped_files.contains(&"escape-link".to_owned()),
        "escaping symlink must be in skipped_files: {:?}",
        built.manifest.skipped_files
    );

    // Origin must NEVER have been pushed to before handoff.
    assert_eq!(git(&origin, &["for-each-ref"]), origin_refs_before);

    let worktrees_root = tmp.path().join("worktrees");
    let applied = apply_handoff_bundle(
        &built.bundle_bytes,
        Some(&built.sha256_hex),
        &dst,
        &worktrees_root,
        "chat-v2-roundtrip",
        &NativeSessionRoots::default(),
    )
    .expect("apply_handoff_bundle");

    // Origin must STILL never have been pushed to after handoff.
    assert_eq!(git(&origin, &["for-each-ref"]), origin_refs_before);

    assert!(!applied.created_worktree);
    assert_eq!(applied.branch.as_deref(), Some("feat/cloud-v2"));
    assert_eq!(git(&dst, &["symbolic-ref", "--short", "HEAD"]), "feat/cloud-v2");
    assert_eq!(git(&dst, &["rev-parse", "HEAD"]), expected_head);
    for i in 1..=3 {
        assert_eq!(
            std::fs::read_to_string(dst.join(format!("c{i}.txt"))).unwrap(),
            format!("commit {i}\n")
        );
    }

    let staged_diff = git(&dst, &["diff", "--cached", "--name-only"]);
    let staged_files: Vec<&str> = staged_diff.lines().collect();
    assert!(staged_files.contains(&"staged.txt"), "staged.txt must stay staged: {staged_files:?}");
    assert!(staged_files.contains(&"image.png"), "image.png must stay staged: {staged_files:?}");
    assert!(!staged_files.contains(&"unstaged.txt"), "unstaged.txt must NOT be staged: {staged_files:?}");
    assert_eq!(git(&dst, &["show", ":staged.txt"]), "staged edit line");

    let unstaged_diff = git(&dst, &["diff", "--name-only"]);
    let unstaged_files: Vec<&str> = unstaged_diff.lines().collect();
    assert!(unstaged_files.contains(&"unstaged.txt"), "unstaged.txt must stay unstaged: {unstaged_files:?}");
    assert!(!unstaged_files.contains(&"staged.txt"), "staged.txt must NOT be unstaged: {unstaged_files:?}");
    assert_eq!(std::fs::read_to_string(dst.join("staged.txt")).unwrap(), "staged edit line\n");
    assert_eq!(std::fs::read_to_string(dst.join("unstaged.txt")).unwrap(), "unstaged edit line\n");

    assert_eq!(std::fs::read(dst.join("image.png")).unwrap(), binary_payload);
    assert_eq!(std::fs::read_to_string(dst.join("notes.txt")).unwrap(), "keep me\n");
    assert!(!dst.join(".env").exists(), ".env must never be transferred");
    assert!(!dst.join("oversized.bin").exists(), "6 MiB file must never be transferred");
    assert!(!dst.join("escape-link").exists(), "escaping symlink must never be transferred");
}

#[test]
fn inv4_sha_tampering_and_tar_slip_attacks_are_strictly_rejected() {
    let (tmp, _origin, src, dst) = init_real_git_topology();
    let built = build_handoff_bundle(&src, None).expect("build");
    let wts = tmp.path().join("wts");

    // Flip 1 byte of bundle -> ShaMismatch.
    let mut tampered = built.bundle_bytes.clone();
    let mid = tampered.len() / 2;
    tampered[mid] ^= 0x01;
    let err = apply_handoff_bundle(
        &tampered,
        Some(&built.sha256_hex),
        &dst,
        &wts,
        "chat-tamper",
        &NativeSessionRoots::default(),
    )
    .unwrap_err();
    assert!(matches!(err, HandoffError::ShaMismatch), "expected ShaMismatch, got {err:?}");

    // Outer archive traversal, absolute path, and symlink entry -> UnsafeArchivePath.
    for (label, entries) in [
        ("parent traversal", vec![("../escape.txt", tar::EntryType::Regular, b"pwn".as_slice())]),
        ("absolute path", vec![("/tmp/abs.txt", tar::EntryType::Regular, b"pwn".as_slice())]),
        ("symlink entry", vec![("manifest.json", tar::EntryType::Symlink, b"".as_slice())]),
    ] {
        let evil = craft_tar_gz(&entries);
        let err = apply_handoff_bundle(
            &evil,
            None,
            &dst,
            &wts,
            "chat-evil",
            &NativeSessionRoots::default(),
        )
        .unwrap_err();
        assert!(
            matches!(err, HandoffError::UnsafeArchivePath(_)),
            "{label}: expected UnsafeArchivePath, got {err:?}"
        );
    }

    // Nested untracked.tar traversal, absolute path, and symlink -> UnsafeArchivePath.
    let manifest_json = serde_json::to_vec(&built.manifest).unwrap();
    for (label, raw_name, etype) in [
        ("nested ../escape.txt", "../escape.txt", tar::EntryType::Regular),
        ("nested /tmp/abs.txt", "/tmp/abs.txt", tar::EntryType::Regular),
        ("nested symlink", "evil-link", tar::EntryType::Symlink),
    ] {
        let mut inner_tar = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut inner_tar);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(etype);
            header.set_size(if etype == tar::EntryType::Regular { 3 } else { 0 });
            header.set_mode(0o644);
            let old = header.as_old_mut();
            let b = raw_name.as_bytes();
            old.name[..b.len()].copy_from_slice(b);
            header.set_cksum();
            if etype == tar::EntryType::Regular {
                builder.append(&header, &b"pwn"[..]).unwrap();
            } else {
                builder.append(&header, std::io::empty()).unwrap();
            }
            builder.finish().unwrap();
        }
        let outer = craft_tar_gz(&[
            ("manifest.json", tar::EntryType::Regular, &manifest_json),
            ("untracked.tar", tar::EntryType::Regular, &inner_tar),
        ]);
        let err = apply_handoff_bundle(
            &outer,
            None,
            &dst,
            &wts,
            "chat-evil-inner",
            &NativeSessionRoots::default(),
        )
        .unwrap_err();
        assert!(
            matches!(err, HandoffError::UnsafeArchivePath(_)),
            "{label}: expected UnsafeArchivePath, got {err:?}"
        );
    }
    assert!(!tmp.path().join("escape.txt").exists());
}

#[test]
fn inv4_real_merge_rebase_and_cherry_pick_conflicts_are_strictly_refused() {
    let (_tmp, _origin, src, _dst) = init_real_git_topology();
    std::fs::write(src.join("conflict.txt"), "base\n").unwrap();
    git(&src, &["add", "conflict.txt"]);
    git(&src, &["commit", "-m", "add conflict.txt"]);

    // Create two diverging commits on conflict.txt.
    git(&src, &["checkout", "-b", "branch-a"]);
    std::fs::write(src.join("conflict.txt"), "from branch a\n").unwrap();
    git(&src, &["add", "conflict.txt"]);
    git(&src, &["commit", "-m", "branch a change"]);
    let branch_a_sha = git(&src, &["rev-parse", "HEAD"]);

    git(&src, &["checkout", "main"]);
    std::fs::write(src.join("conflict.txt"), "from main\n").unwrap();
    git(&src, &["add", "conflict.txt"]);
    git(&src, &["commit", "-m", "main change"]);

    // 1. Real git merge conflict (MERGE_HEAD).
    let merge_out = git_allow_fail(&src, &["merge", "branch-a"]);
    assert!(!merge_out.status.success(), "expected real merge conflict");
    assert!(src.join(".git/MERGE_HEAD").exists());
    let err = build_handoff_bundle(&src, None).unwrap_err();
    assert!(
        matches!(err, HandoffError::RepoInProgress(ref s) if s == "merge"),
        "expected merge RepoInProgress, got {err:?}"
    );
    git(&src, &["merge", "--abort"]);

    // 2. Real git rebase conflict (rebase-merge).
    git(&src, &["checkout", "branch-a"]);
    let rebase_out = git_allow_fail(&src, &["rebase", "main"]);
    assert!(!rebase_out.status.success(), "expected real rebase conflict");
    assert!(src.join(".git/rebase-merge").exists());
    let err = build_handoff_bundle(&src, None).unwrap_err();
    assert!(
        matches!(err, HandoffError::RepoInProgress(ref s) if s == "rebase"),
        "expected rebase RepoInProgress, got {err:?}"
    );
    git(&src, &["rebase", "--abort"]);

    // 3. Real git cherry-pick conflict (CHERRY_PICK_HEAD).
    git(&src, &["checkout", "main"]);
    let cp_out = git_allow_fail(&src, &["cherry-pick", &branch_a_sha]);
    assert!(!cp_out.status.success(), "expected real cherry-pick conflict");
    assert!(src.join(".git/CHERRY_PICK_HEAD").exists());
    let err = build_handoff_bundle(&src, None).unwrap_err();
    assert!(
        matches!(err, HandoffError::RepoInProgress(ref s) if s == "cherry-pick"),
        "expected cherry-pick RepoInProgress, got {err:?}"
    );
    git(&src, &["cherry-pick", "--abort"]);
}

#[test]
fn inv4_dirty_target_repo_never_clobbers_local_work_and_uses_sibling_worktree() {
    let (tmp, _origin, src, dst) = init_real_git_topology();
    git(&src, &["checkout", "-b", "feat/incoming"]);
    std::fs::write(src.join("incoming.txt"), "from cloud\n").unwrap();
    git(&src, &["add", "incoming.txt"]);
    git(&src, &["commit", "-m", "incoming"]);

    // Dirty dst_repo with uncommitted precious.txt.
    std::fs::write(dst.join("precious.txt"), "DO NOT CLOBBER ME\n").unwrap();

    let built = build_handoff_bundle(&src, None).expect("build");
    let worktrees_root = tmp.path().join("worktrees_root");
    let applied = apply_handoff_bundle(
        &built.bundle_bytes,
        Some(&built.sha256_hex),
        &dst,
        &worktrees_root,
        "chat-dirty-safe",
        &NativeSessionRoots::default(),
    )
    .expect("apply");

    assert!(applied.created_worktree);
    assert_ne!(applied.cwd, dst);
    assert!(applied.cwd.starts_with(&worktrees_root));
    assert_eq!(
        std::fs::read_to_string(applied.cwd.join("incoming.txt")).unwrap(),
        "from cloud\n"
    );
    assert_eq!(
        std::fs::read_to_string(dst.join("precious.txt")).unwrap(),
        "DO NOT CLOBBER ME\n"
    );
    assert!(!dst.join("incoming.txt").exists());
}

// ============================================================================
// 5. Tier B (All 11 Harnesses!) + Tier A (Claude Code & Codex) + hostEpoch Fencing
// ============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn inv5_tier_b_all_11_cloud_harnesses_and_latest_switch_and_dedupe() {
    assert_eq!(CLOUD_HARNESSES.len(), 11, "expected 11 cloud harnesses: {CLOUD_HARNESSES:?}");

    let tmp = tempfile::tempdir().unwrap();
    let mut harness_impls: Vec<(HarnessId, Arc<RecordingHarness>)> = Vec::new();
    let mut dyn_harnesses: Vec<Arc<dyn Harness>> = Vec::new();
    for &slug in CLOUD_HARNESSES {
        let id = HarnessId::from_slug(slug).unwrap_or_else(|| panic!("unknown slug {slug}"));
        let rec = Arc::new(RecordingHarness::new(id, "new-sid"));
        harness_impls.push((id, rec.clone()));
        dyn_harnesses.push(rec);
    }

    let core = assemble_core(tmp.path(), "mac-tier-b", dyn_harnesses);

    for (idx, (id, rec)) in harness_impls.into_iter().enumerate() {
        let chat = format!("chat-tier-b-{idx}-{}", id.as_str());
        core.workspace
            .create_thread_hosted(&chat, None, Some("mac-tier-b"), None, None, None, None, None)
            .unwrap();
        let handle = core.doc_host.open(&chat).unwrap();
        push_text(
            &handle,
            "u1",
            MessageRole::User,
            &format!("Please implement task for {}", id.as_str()),
            "cloud-1",
            1,
        );
        push_text(
            &handle,
            "a1",
            MessageRole::Assistant,
            "Created the initial module skeleton.",
            "cloud-1",
            2,
        );

        // Seed a provider switch before the machine move (from Codex -> target, or Claude -> Codex).
        let prev_harness = if id == HarnessId::Codex {
            HarnessId::ClaudeCode
        } else {
            HarnessId::Codex
        };
        assert!(
            handle
                .write_provider_switch(
                    (prev_harness, prev_harness.as_str()),
                    (id, id.as_str()),
                    3,
                    None,
                )
                .unwrap()
        );

        let meta = HostHandoffMeta {
            from_device_id: "cloud-1".into(),
            to_device_id: "mac-tier-b".into(),
            host_epoch: 1,
            branch: Some("feat/tier-b".into()),
            cwd: Some("/Users/dev/work/repo".into()),
            unpushed_commits: 2,
            changed_files: 3,
            skipped_files: vec!["big.bin".into()],
            native_session_transferred: false,
        };
        assert!(handle.write_machine_switch("Cloud", "Mac", &meta, 4).unwrap());

        // Turn 1: fresh session on this harness gets full Tier B preamble + transcript.
        queue_run(&core, &chat, "u2", "Finish the tests", Some(id), None);
        wait_for(
            || rec.captured().len() == 1,
            Duration::from_secs(10),
            &format!("Tier B turn 1 for {}", id.as_str()),
        )
        .await;
        let first_prompt = rec.captured()[0].prompt.clone();
        assert!(first_prompt.contains("cloud-1"), "{}: {first_prompt}", id.as_str());
        assert!(first_prompt.contains("mac-tier-b"), "{}: {first_prompt}", id.as_str());
        assert!(first_prompt.contains("feat/tier-b"), "{}: {first_prompt}", id.as_str());
        assert!(first_prompt.contains("2 unpushed commit"), "{}: {first_prompt}", id.as_str());
        assert!(first_prompt.contains("3 changed file"), "{}: {first_prompt}", id.as_str());
        assert!(first_prompt.contains("big.bin"), "{}: {first_prompt}", id.as_str());
        assert!(first_prompt.contains("no longer running"), "{}: {first_prompt}", id.as_str());
        assert!(
            first_prompt.contains(&format!("Please implement task for {}", id.as_str())),
            "{}: {first_prompt}",
            id.as_str()
        );
        assert!(
            first_prompt.contains("Created the initial module skeleton."),
            "{}: {first_prompt}",
            id.as_str()
        );
        assert!(first_prompt.contains("Finish the tests"), "{}: {first_prompt}", id.as_str());

        // latest_switch() was NOT confused by machine-move switch -> no extra provider switch added.
        let switch_parts: Vec<_> = handle
            .doc()
            .read_entries()
            .unwrap()
            .into_iter()
            .flat_map(|e| e.parts)
            .filter_map(|p| match p {
                MessagePart::Switch { switch_kind, to_harness, .. } => Some((switch_kind, to_harness)),
                _ => None,
            })
            .collect();
        let non_machine_switches = switch_parts
            .iter()
            .filter(|(kind, _)| kind.as_deref() != Some("machine"))
            .count();
        assert_eq!(
            non_machine_switches, 1,
            "machine switch must not confuse latest_switch() for {}: {switch_parts:?}",
            id.as_str()
        );

        // Turn 2: after host_moved_session("{epoch}:new-sid") is recorded, do NOT re-inject handoff history.
        handle
            .doc()
            .set_host_moved_session(&format!("{}:new-sid", meta.host_epoch))
            .unwrap();
        queue_run(&core, &chat, "u3", "Follow-up question", Some(id), Some("new-sid"));
        wait_for(
            || rec.captured().len() == 2,
            Duration::from_secs(10),
            &format!("Tier B turn 2 for {}", id.as_str()),
        )
        .await;
        let second_prompt = rec.captured()[1].prompt.clone();
        assert_eq!(
            second_prompt, "Follow-up question",
            "must not re-inject handoff history after host_moved_session is set for {}",
            id.as_str()
        );
    }

    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn inv5_host_epoch_fences_cloud_host_and_drops_command_draining() {
    let tmp = tempfile::tempdir().unwrap();
    let chat = "chat-epoch-fence";
    let harness = Arc::new(RecordingHarness::new(HarnessId::Mock, "sess-fence"));
    let core = assemble_core(tmp.path(), "cloud-1", vec![harness.clone()]);
    core.workspace
        .create_thread_hosted(chat, None, Some("cloud-1"), None, None, None, None, None)
        .unwrap();
    let handle = core.doc_host.open(chat).unwrap();

    // Initially cloud-1 hosts at epoch 0.
    queue_run(&core, chat, "m0", "while hosted", None, None);
    wait_for(
        || harness.captured().len() == 1,
        Duration::from_secs(10),
        "initial command on cloud-1",
    )
    .await;

    // Move chat to mac-1 at epoch 1 -> cloud-1 must refuse draining immediately.
    core.workspace
        .set_chat_host_moved(chat, "mac-1", Some("/local"), Some("main"), 1, None)
        .unwrap();
    queue_run(&core, chat, "m1", "after move to mac-1", None, None);
    core.doc_host.drain_commands(&handle).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        harness.captured().len(),
        1,
        "cloud-1 must refuse draining after move to mac-1 at epoch 1"
    );

    // Stale regression back to cloud-1 at epoch 0 -> still fenced!
    core.workspace
        .set_chat_host_moved(chat, "cloud-1", Some("/work"), Some("main"), 0, None)
        .unwrap();
    core.doc_host.drain_commands(&handle).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        harness.captured().len(),
        1,
        "cloud-1 must stay fenced on regressed epoch 0"
    );

    // Legitimate move back to cloud-1 at epoch 2 -> draining resumes!
    core.workspace
        .set_chat_host_moved(chat, "cloud-1", Some("/work"), Some("main"), 2, None)
        .unwrap();
    core.doc_host.drain_commands(&handle).await;
    wait_for(
        || harness.captured().len() == 2,
        Duration::from_secs(10),
        "command after legitimate move back at epoch 2",
    )
    .await;

    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn inv5_tier_a_claude_and_codex_jsonl_roundtrip_corrupt_fallback_and_concise_notice() {
    let (tmp, _origin, src, dst) = init_real_git_topology();

    // Verify remap_jsonl_cwd across exact /home/user/repo -> /Users/dev/work/repo paths.
    let nested_raw = concat!(
        r#"{"uuid":"uuid-1","cwd":"/home/user/repo","type":"user","message":{"content":[{"type":"tool_use","input":{"file_path":"/home/user/repo/src/main.rs","note":"ignore /home/user/repo2/x"}}]}}"#,
        "\n",
    );
    let remapped = remap_jsonl_cwd(nested_raw, "/home/user/repo", "/Users/dev/work/repo")
        .expect("remap_jsonl_cwd");
    let parsed: serde_json::Value = serde_json::from_str(remapped.trim()).unwrap();
    assert_eq!(parsed["uuid"], "uuid-1");
    assert_eq!(parsed["cwd"], "/Users/dev/work/repo");
    assert_eq!(
        parsed["message"]["content"][0]["input"]["file_path"],
        "/Users/dev/work/repo/src/main.rs"
    );
    assert_eq!(
        parsed["message"]["content"][0]["input"]["note"],
        "ignore /home/user/repo2/x"
    );

    // --- Claude Code round-trip with nested cwd, tool_use path, and subagent sidecar ---
    let src_claude = tmp.path().join("src-claude");
    let dst_claude = tmp.path().join("dst-claude");
    let claude_sid = "claude-uuid-abc123";
    let src_proj = src_claude
        .join("projects")
        .join(encode_claude_project_dir(&src));
    std::fs::create_dir_all(src_proj.join(claude_sid).join("subagents")).unwrap();
    let src_cwd_str = src.to_string_lossy();
    let main_jsonl = format!(
        "{{\"uuid\":\"m-uuid-1\",\"sessionId\":\"{claude_sid}\",\"cwd\":\"{src_cwd_str}\",\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Read\",\"input\":{{\"file_path\":\"{src_cwd_str}/staged.txt\"}}}}]}}}}\n"
    );
    let sidecar_jsonl = format!(
        "{{\"uuid\":\"s-uuid-2\",\"parentUuid\":\"m-uuid-1\",\"cwd\":\"{src_cwd_str}\",\"type\":\"assistant\",\"message\":\"read {src_cwd_str}/unstaged.txt\"}}\n"
    );
    std::fs::write(src_proj.join(format!("{claude_sid}.jsonl")), &main_jsonl).unwrap();
    std::fs::write(
        src_proj.join(claude_sid).join("subagents").join("sub-1.jsonl"),
        &sidecar_jsonl,
    )
    .unwrap();

    let built_claude = build_handoff_bundle(
        &src,
        Some(&NativeSessionExportRequest {
            harness: "claude-code".into(),
            session_id: claude_sid.into(),
            from_cwd: src.clone(),
            claude_dir: Some(src_claude.clone()),
            codex_home: None,
        }),
    )
    .expect("build claude bundle");
    let applied_claude = apply_handoff_bundle(
        &built_claude.bundle_bytes,
        Some(&built_claude.sha256_hex),
        &dst,
        &tmp.path().join("wts"),
        "chat-claude-a",
        &NativeSessionRoots {
            claude_dir: Some(dst_claude.clone()),
            codex_home: None,
        },
    )
    .expect("apply claude bundle");
    assert!(applied_claude.native_session_transferred);
    let dst_cwd_str = applied_claude.cwd.to_string_lossy();
    let dst_proj = dst_claude
        .join("projects")
        .join(encode_claude_project_dir(&applied_claude.cwd));
    let main_out: serde_json::Value = serde_json::from_str(
        std::fs::read_to_string(dst_proj.join(format!("{claude_sid}.jsonl")))
            .unwrap()
            .trim(),
    )
    .unwrap();
    assert_eq!(main_out["uuid"], "m-uuid-1");
    assert_eq!(main_out["cwd"], dst_cwd_str.as_ref());
    assert_eq!(
        main_out["message"]["content"][0]["input"]["file_path"],
        format!("{dst_cwd_str}/staged.txt")
    );
    let sidecar_out: serde_json::Value = serde_json::from_str(
        std::fs::read_to_string(dst_proj.join(claude_sid).join("subagents/sub-1.jsonl"))
            .unwrap()
            .trim(),
    )
    .unwrap();
    assert_eq!(sidecar_out["uuid"], "s-uuid-2");
    assert_eq!(sidecar_out["cwd"], dst_cwd_str.as_ref());
    // Prose inside `message` string must NOT be rewritten (R1-A M2).
    assert_eq!(sidecar_out["message"], format!("read {src_cwd_str}/unstaged.txt"));

    // --- Codex rollout JSONL round-trip ---
    let src_codex = tmp.path().join("src-codex");
    let dst_codex = tmp.path().join("dst-codex");
    let codex_sid = "019c-codex-roundtrip";
    let rel = PathBuf::from("2026/12/24").join(format!("rollout-{codex_sid}.jsonl"));
    let src_rollout = src_codex.join("sessions").join(&rel);
    std::fs::create_dir_all(src_rollout.parent().unwrap()).unwrap();
    std::fs::write(
        &src_rollout,
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{codex_sid}\",\"cwd\":\"{src_cwd_str}\"}}}}\n\
             {{\"type\":\"turn_context\",\"payload\":{{\"cwd\":\"{src_cwd_str}\",\"path\":\"{src_cwd_str}/staged.txt\"}}}}\n"
        ),
    )
    .unwrap();
    let built_codex = build_handoff_bundle(
        &src,
        Some(&NativeSessionExportRequest {
            harness: "codex".into(),
            session_id: codex_sid.into(),
            from_cwd: src.clone(),
            claude_dir: None,
            codex_home: Some(src_codex.clone()),
        }),
    )
    .expect("build codex bundle");
    let applied_codex = apply_handoff_bundle(
        &built_codex.bundle_bytes,
        Some(&built_codex.sha256_hex),
        &dst,
        &tmp.path().join("wts"),
        "chat-codex-a",
        &NativeSessionRoots {
            claude_dir: None,
            codex_home: Some(dst_codex.clone()),
        },
    )
    .expect("apply codex bundle");
    assert!(applied_codex.native_session_transferred);
    let dst_lines: Vec<serde_json::Value> =
        std::fs::read_to_string(dst_codex.join("sessions").join(&rel))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
    assert_eq!(dst_lines.len(), 2);
    assert_eq!(dst_lines[0]["payload"]["id"], codex_sid);
    assert_eq!(dst_lines[0]["payload"]["cwd"], dst_cwd_str.as_ref());
    assert_eq!(dst_lines[1]["payload"]["path"], format!("{dst_cwd_str}/staged.txt"));

    // --- Corrupt JSONL falls back seamlessly to Tier B without failing git handoff ---
    let dst_claude_bad = tmp.path().join("dst-claude-bad");
    std::fs::write(src_proj.join(format!("{claude_sid}.jsonl")), "{corrupt json\n").unwrap();
    let built_bad = build_handoff_bundle(
        &src,
        Some(&NativeSessionExportRequest {
            harness: "claude-code".into(),
            session_id: claude_sid.into(),
            from_cwd: src.clone(),
            claude_dir: Some(src_claude),
            codex_home: None,
        }),
    )
    .expect("build corrupt bundle");
    let applied_bad = apply_handoff_bundle(
        &built_bad.bundle_bytes,
        Some(&built_bad.sha256_hex),
        &dst,
        &tmp.path().join("wts"),
        "chat-corrupt-fallback",
        &NativeSessionRoots {
            claude_dir: Some(dst_claude_bad),
            codex_home: None,
        },
    )
    .expect("git handoff must still succeed on corrupt native JSONL");
    assert!(!applied_bad.native_session_transferred);
    assert!(applied_bad.native_session_id.is_none());

    // --- Tier A prompt check via real EngineCore: concise move notice ONLY ---
    let core_dir = tempfile::tempdir().unwrap();
    let claude = Arc::new(RecordingHarness::new(HarnessId::ClaudeCode, claude_sid));
    let core = assemble_core(core_dir.path(), "mac-tier-a", vec![claude.clone()]);
    let chat = "chat-tier-a-prompt";
    core.workspace
        .create_thread_hosted(chat, None, Some("mac-tier-a"), None, None, None, None, None)
        .unwrap();
    let handle = core.doc_host.open(chat).unwrap();
    push_text(
        &handle,
        "u1",
        MessageRole::User,
        "SECRET_LONG_TRANSCRIPT_MUST_NOT_APPEAR_IN_TIER_A",
        "cloud-1",
        1,
    );
    let meta = HostHandoffMeta {
        from_device_id: "cloud-1".into(),
        to_device_id: "mac-tier-a".into(),
        host_epoch: 2,
        branch: Some("feat/tier-a".into()),
        cwd: Some(dst_cwd_str.into_owned()),
        unpushed_commits: 1,
        changed_files: 0,
        skipped_files: Vec::new(),
        native_session_transferred: true,
    };
    assert!(handle.write_machine_switch("Cloud", "Mac", &meta, 2).unwrap());
    queue_run(
        &core,
        chat,
        "u2",
        "Continue from native session",
        Some(HarnessId::ClaudeCode),
        Some(claude_sid),
    );
    wait_for(
        || claude.captured().len() == 1,
        Duration::from_secs(10),
        "Tier A resumed turn",
    )
    .await;
    let prompt = claude.captured()[0].prompt.clone();
    assert!(prompt.contains("cloud-1"), "{prompt}");
    assert!(prompt.contains("mac-tier-a"), "{prompt}");
    assert!(prompt.contains("Continue from native session"), "{prompt}");
    assert!(
        !prompt.contains("SECRET_LONG_TRANSCRIPT_MUST_NOT_APPEAR_IN_TIER_A"),
        "Tier A must send concise notice only, not full transcript dump: {prompt}"
    );
    core.shutdown().await;
}

// ============================================================================
// 6. Security Caller Gating, Boat Previews, Shared Terminals & Contracts
// ============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn inv6_cloud_peer_is_strictly_refused_all_four_handoff_rpcs_on_local_mac() {
    let tmp = tempfile::tempdir().unwrap();
    let core = assemble_core(tmp.path(), "mac-local-gate", vec![]);
    let rpc = core.rpc_service();
    let evil = Caller::Peer {
        device: Some("cloud-evil".into()),
    };

    for (method, params) in [
        (
            methods::MOVE_CHAT_HOST,
            serde_json::json!({ "chatId": "c1", "target": "cloud" }),
        ),
        (
            methods::PREPARE_HANDOFF_BUNDLE,
            serde_json::json!({ "chatId": "c1", "epoch": 1 }),
        ),
        (
            methods::APPLY_HANDOFF_BUNDLE,
            serde_json::json!({ "chatId": "c1", "epoch": 1 }),
        ),
        (
            methods::ABORT_HANDOFF_QUIESCE,
            serde_json::json!({ "chatId": "c1" }),
        ),
    ] {
        let err = match pacific_rpc::with_caller(evil.clone(), rpc.handle(method, params)).await {
            Ok(_) => panic!("{method} must refuse cloud-evil peer"),
            Err(err) => err,
        };
        let msg = format!("{err:?}");
        assert!(
            msg.contains("Cloud machines cannot invoke host handoff operations"),
            "{method} returned unexpected error: {msg}"
        );
    }
    core.shutdown().await;
}

#[test]
fn inv6_preview_catalog_validates_public_urls_and_preserves_across_replace_local() {
    let tmp = tempfile::tempdir().unwrap();
    let catalog = Catalog::open(
        tmp.path().join("previews.json"),
        "cloud-1".into(),
        "Cloud Box".into(),
    )
    .unwrap();
    let listener = Listener {
        pid: 4242,
        parent: 1,
        cwd: "/work/app".into(),
        args: vec!["vite".into(), "--port".into(), "5173".into()],
        started_at: 100,
        address: ([127, 0, 0, 1], 5173).into(),
        pacific_owned: true,
        origin: Some("chat:c1".into()),
        thread_id: Some("c1".into()),
        signing_in: false,
        test_run: false,
    };
    catalog
        .replace_local(vec![(PathBuf::from("/work/app"), listener.clone())])
        .unwrap();

    // Reject insecure / dangerous schemes.
    for bad_url in ["http://evil.com", "javascript:alert(1)"] {
        catalog.set_public_url(5173, bad_url.into());
        assert_eq!(
            catalog.local_services()[0].public_url,
            None,
            "set_public_url must reject {bad_url}"
        );
    }

    // Accept valid Boat HTTPS URL.
    let good_url = "https://abc-5173.on.boat.dev?_token=tok";
    catalog.set_public_url(5173, good_url.into());
    assert_eq!(
        catalog.local_services()[0].public_url.as_deref(),
        Some(good_url)
    );

    // Preserved across replace_local.
    catalog
        .replace_local(vec![(PathBuf::from("/work/app"), listener)])
        .unwrap();
    assert_eq!(
        catalog.local_services()[0].public_url.as_deref(),
        Some(good_url)
    );

    // set_remote rejects bad public URLs and accepts valid Boat HTTPS URL.
    let mut remote = catalog.local_services()[0].clone();
    remote.device_id = "cloud-peer-2".into();
    for bad_url in ["http://evil.com", "javascript:alert(1)"] {
        let mut bad_remote = remote.clone();
        bad_remote.public_url = Some(bad_url.into());
        assert!(
            catalog.set_remote("cloud-peer-2", vec![bad_remote]).is_err(),
            "set_remote must reject {bad_url}"
        );
    }
    remote.public_url = Some(good_url.into());
    catalog
        .set_remote("cloud-peer-2", vec![remote])
        .expect("set_remote must accept valid Boat HTTPS URL");
}

#[test]
fn inv6_cross_layer_cloud_snapshot_info_and_cloud_session_deserialization() {
    // CloudSnapshotInfo accepts Edge's `repoFullName` alias.
    let snap_json = serde_json::json!({
        "repoFullName": "rika-labs/pacific",
        "baseBranch": "main",
        "snapshotName": "snap-v2-001",
        "bakedSha": "abc123",
        "setupHash": "hash-xyz",
        "baseTemplate": "ubuntu-24",
        "status": "ready",
        "builtAt": 1700000000,
        "lastUsedAt": 1700000100
    });
    let snap: CloudSnapshotInfo = serde_json::from_value(snap_json).unwrap();
    assert_eq!(snap.repo, "rika-labs/pacific");
    assert_eq!(snap.base_branch, "main");
    assert_eq!(snap.snapshot_name, "snap-v2-001");
    assert_eq!(snap.baked_sha.as_deref(), Some("abc123"));
    assert_eq!(snap.status, "ready");

    // CloudSession with all v2 fields.
    let v2_json = serde_json::json!({
        "chatId": "c-v2",
        "deviceId": "cloud-abc",
        "spaceId": "sp-1",
        "repo": "rika-labs/pacific",
        "path": "/work/repo",
        "state": "ready",
        "createdAt": 1700000000,
        "lastActiveAt": 1700000500,
        "machine": "std-4",
        "reach": "devices",
        "disk": { "usedGiB": 12.5, "capacityGiB": 50.0, "level": "ok" },
        "wakeBlocked": { "reason": "quota", "neededGiB": 2.0 },
        "expiresAt": 1800000000.0,
        "stage": "setup",
        "storeRecoveredAt": 1700000400.0,
        "detached": true,
        "keepAwakeUntil": 1700003600.0,
        "warmUntil": 1700001200.0,
        "diskHydrating": true,
        "healthCode": "ok",
        "snapshotName": "snap-v2-001",
        "snapshotSha": "def456"
    });
    let v2: CloudSession = serde_json::from_value(v2_json).unwrap();
    assert_eq!(v2.state, CloudState::Ready);
    assert!(v2.detached);
    assert!(v2.disk_hydrating);
    assert_eq!(v2.keep_awake_until, Some(1700003600.0));
    assert_eq!(v2.warm_until, Some(1700001200.0));
    assert_eq!(v2.health_code.as_deref(), Some("ok"));
    assert_eq!(v2.snapshot_name.as_deref(), Some("snap-v2-001"));
    assert_eq!(v2.snapshot_sha.as_deref(), Some("def456"));

    // Old Edge JSON missing all v2 fields deserializes cleanly with defaults.
    let old_json = serde_json::json!({
        "chatId": "c-old",
        "deviceId": "cloud-old",
        "spaceId": "sp-0",
        "state": "sleeping",
        "createdAt": 1700000000
    });
    let old: CloudSession = serde_json::from_value(old_json).unwrap();
    assert_eq!(old.state, CloudState::Sleeping);
    assert!(!old.detached);
    assert!(!old.disk_hydrating);
    assert_eq!(old.keep_awake_until, None);
    assert_eq!(old.warm_until, None);
    assert_eq!(old.health_code, None);
    assert_eq!(old.snapshot_name, None);
    assert_eq!(old.snapshot_sha, None);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn inv6_terminals_read_screen_captures_real_pty_and_caps_at_500_lines() {
    let terminals = pacific_engine::Terminals::new();
    let dir = tempfile::tempdir().unwrap();
    let session = terminals
        .open_with_command(
            dir.path().to_str().unwrap(),
            80,
            24,
            &Default::default(),
            "i=1; while [ $i -le 600 ]; do printf 'LINE-%03d\\n' $i; i=$((i+1)); done; sleep 2",
        )
        .expect("open real PTY");

    let tid = session.id.clone();
    wait_for(
        || {
            terminals
                .read_screen(&tid, 50)
                .ok()
                .and_then(|v| v.get("text").and_then(|t| t.as_str()).map(|s| s.contains("LINE-600")))
                .unwrap_or(false)
        },
        Duration::from_secs(10),
        "real PTY to emit LINE-600",
    )
    .await;

    let default_cap = terminals.read_screen(&tid, 0).expect("read_screen default");
    let default_lines = default_cap["lines"].as_array().unwrap();
    assert_eq!(default_lines.len(), 120, "default max_lines=0 must cap at 120");
    assert_eq!(default_lines.last().unwrap().as_str(), Some("LINE-600"));

    let max_cap = terminals.read_screen(&tid, 999).expect("read_screen max");
    let max_lines = max_cap["lines"].as_array().unwrap();
    assert_eq!(max_lines.len(), 500, "max_lines must be strictly capped at 500");
    assert_eq!(max_lines.last().unwrap().as_str(), Some("LINE-600"));
    assert_eq!(max_lines.first().unwrap().as_str(), Some("LINE-101"));

    let _ = terminals.close(&tid);
}
