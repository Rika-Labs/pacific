mod support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use loro::{ExportMode, LoroDoc};
use support::mock_edge::MockEdge;
use pacific_client::events::NullListener;
use pacific_client::{
    ThreadIndicator, Client, ClientConfig, ConnectivityState, Credentials, MessageRole, SendOutcome,
    SendRequest,
};
use pacific_doc::{
    MessagePart, RegistryDoc, SessionCommandPayload, SessionCommandStatus, SessionDoc,
    SessionMessageEntry,
};
use pacific_proto::{Thread, ThreadConfig, Device, HarnessId, SandboxLevel, Space};
use pacific_sync::RegistryClient;

const HOST: &str = "dev-mac";
const THREAD: &str = "thread-live";
const SPACE: &str = "space-live";

fn wait_for(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn host_rows(now: chrono::DateTime<Utc>) -> (Device, Space, Thread) {
    let device = Device {
        id: HOST.into(),
        name: "MacBook Pro".into(),
        platform: "macos".into(),
        last_seen_at: Some(now),
        created_at: Some(now),
        version: Some(env!("CARGO_PKG_VERSION").into()),
        cursor_sdk_version: None,
        capabilities: pacific_client::rpc::capability::ALL_QUEUE
            .iter()
            .map(|c| (*c).to_owned())
            .collect(),
    };
    let space = Space {
        id: SPACE.into(),
        device_id: HOST.into(),
        path: "/Users/dev/live".into(),
        name: Some("Live".into()),
        git_detected: true,
        git_checked_at: None,
        checkout_id: None,
        repository_id: None,
        github_repo: None,
        icon: None,
        created_at: now,
    };
    let thread = Thread {
        id: THREAD.into(),
        device_id: HOST.into(),
        title: Some("Live thread".into()),
        archived: false,
        cwd: Some("/Users/dev/live".into()),
        branch: Some("main".into()),
        checkout_id: None,
        source_context: Some(pacific_proto::ConversationSourceContext {
            checkout_id: "co-live".into(),
            repo_root: "/Users/dev/live".into(),
            cwd: "/Users/dev/live".into(),
            branch: "feature/live".into(),
            head_sha: None,
            observed_at: now,
        }),
        config: Some(ThreadConfig {
            harness: HarnessId::ClaudeCode,
            model: Some("claude-opus-5".into()),
            reasoning: None,
            unrecognized_reasoning: None,
            unrecognized_sandbox: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            access: Default::default(),
            plan: false,
        }),
        last_message_preview: None,
        last_message_at: Some(now),
        created_at: now,
        harness_session_id: None,
        harness_session_cwd: None,
        harness_session_harness: None,
        space_id: Some(SPACE.into()),
        last_seen_at: Some(now),
        room_gen: Some(2),
        parent_thread_id: None,
        child_kind: None,
        sleep: None,
        host_epoch: 0,
        dormant_cloud_device_id: None,
        role: None,
        goal: None,
        coordinator_id: None,
        archived_at: None,
        artifacts: Vec::new(),
        opening: false,
        root_chat_id: None,
        depth: 0,
        tree_path: None,
        isolation: None,
        stacked_on: None,
        draft: false,
        labels: Vec::new(),
    };
    (device, space, thread)
}

struct HostRegistry {
    doc: Arc<Mutex<RegistryDoc>>,
    client: RegistryClient,
}

impl HostRegistry {
    async fn start(edge: &MockEdge) -> Self {
        let doc = Arc::new(Mutex::new(RegistryDoc::new(HOST)));
        {
            let (device, space, thread) = host_rows(Utc::now());
            let mut doc = doc.lock().unwrap();
            doc.upsert_device(&device).unwrap();
            doc.upsert_space(&space).unwrap();
            doc.upsert_thread(&thread).unwrap();
        }
        let client = RegistryClient::connect(&edge.registry.url(), doc.clone(), HOST)
            .await
            .unwrap();
        client.nudge();
        client.set_presence(pacific_client_now());
        Self { doc, client }
    }
}

fn pacific_client_now() -> i64 {
    Utc::now().timestamp_millis()
}

fn phone(edge: &MockEdge, dir: &std::path::Path) -> Client {
    let mut config = ClientConfig::new(edge.edge_url(), dir);
    config.device_id = "ios-live".into();
    config.device_name = "Live iPhone".into();
    Client::new(
        config,
        Credentials::Dev {
            user_id: "user-1".into(),
            org_id: "org-1".into(),
        },
        Arc::new(NullListener),
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registry_mirrors_writes_both_ways_and_persists() {
    let edge = MockEdge::start().await;
    let host = HostRegistry::start(&edge).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());

    tokio::task::spawn_blocking({
        let client = client.clone();
        move || {
            wait_for("registry sync", Duration::from_secs(10), || {
                let ws = client.workspace();
                ws.synced && ws.pins_ready && ws.session(THREAD).is_some()
            })
        }
    })
    .await
    .unwrap();
    let ws = client.workspace();
    let row = ws.session(THREAD).unwrap();
    assert_eq!(row.project.as_ref().unwrap().name, "Live");
    assert_eq!(row.room_gen, 2);
    assert_eq!(ws.front.recent[0].id, THREAD);
    assert!(ws.device(HOST).unwrap().is_execution_host);
    tokio::task::spawn_blocking({
        let client = client.clone();
        move || {
            wait_for("host online", Duration::from_secs(10), || {
                client.workspace().device(HOST).is_some_and(|d| d.online)
            })
        }
    })
    .await
    .unwrap();
    assert_eq!(client.connectivity().state, ConnectivityState::Connected);

    client.pin_session(THREAD).unwrap();
    client.rename_session(THREAD, "Renamed on phone").unwrap();
    let doc = host.doc.clone();
    tokio::task::spawn_blocking(move || {
        wait_for(
            "host sees the phone's writes",
            Duration::from_secs(10),
            || {
                let doc = doc.lock().unwrap();
                doc.thread(THREAD).unwrap().and_then(|c| c.title).as_deref() == Some("Renamed on phone")
                    && doc
                        .sidebar_preferences()
                        .is_some_and(|p| p.pinned_session_ids == vec![THREAD.to_owned()])
            },
        )
    })
    .await
    .unwrap();

    {
        let mut doc = host.doc.lock().unwrap();
        doc.set_thread_archived(THREAD, true).unwrap();
    }
    host.client.nudge();
    tokio::task::spawn_blocking({
        let client = client.clone();
        move || {
            wait_for(
                "phone sees the host's archive",
                Duration::from_secs(10),
                || client.workspace().archived.iter().any(|r| r.id == THREAD),
            )
        }
    })
    .await
    .unwrap();

    client.on_background();
    client.shutdown();
    drop(client);
    let mut config = ClientConfig::new("http://127.0.0.1:9", dir.path());
    config.device_id = "ios-live".into();
    let offline = Client::new(
        config,
        Credentials::Dev {
            user_id: "user-1".into(),
            org_id: "org-1".into(),
        },
        Arc::new(NullListener),
    )
    .unwrap();
    let ws = offline.workspace();
    let row = ws.session(THREAD).expect("restored from disk");
    assert!(row.archived && row.title == "Renamed on phone");
    assert!(ws.pins_ready, "sidebar prefs persisted");
    offline.shutdown();
}

fn host_answers(edge: &MockEdge, host_doc: &LoroDoc) -> Option<String> {
    for row in edge.rows(THREAD) {
        let _ = host_doc.import(&row.bytes);
    }
    let session = SessionDoc::from_doc(host_doc.clone());
    let commands = session.read_commands().ok()?;
    let (command_id, message_id, prompt) = commands.iter().find_map(|c| match &c.payload {
        SessionCommandPayload::Run {
            request,
            message_id,
        } if c.status == SessionCommandStatus::Pending => {
            Some((c.id.clone(), message_id.clone(), request.prompt.clone()))
        }
        _ => None,
    })?;
    let before = host_doc.oplog_vv();
    session
        .set_command_status(&command_id, SessionCommandStatus::Applied, None)
        .unwrap();
    let now = pacific_client_now();
    let entry = |id: &str, role, device: &str, text: &str| SessionMessageEntry {
        id: id.into(),
        role,
        parts: vec![MessagePart::Text {
            id: "t0".into(),
            text: text.into(),
        }],
        created_at: now,
        device_id: device.into(),
        status: Some(pacific_doc::MessageStatus::Complete),
        continuation_of: None,
        duration_ms: None,
        reactions: Vec::new(),
    };
    session
        .push_message(&entry(&message_id, MessageRole::User, "ios-live", &prompt))
        .unwrap();
    session
        .push_message(&entry(
            "reply-1",
            MessageRole::Assistant,
            HOST,
            "Hello from the host.",
        ))
        .unwrap();
    host_doc.commit();
    let update = host_doc.export(ExportMode::updates(&before)).unwrap();
    edge.inject(THREAD, HOST, update);
    Some(message_id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_send_round_trips_through_the_thread_room() {
    let edge = MockEdge::start().await;
    let _host = HostRegistry::start(&edge).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    tokio::task::spawn_blocking({
        let client = client.clone();
        move || {
            wait_for("thread row", Duration::from_secs(10), || {
                client.workspace().device(HOST).is_some_and(|d| d.online)
                    && client.workspace().session(THREAD).is_some()
            })
        }
    })
    .await
    .unwrap();

    let session = client.open_session(THREAD).unwrap();
    session.set_view_attached(true);
    tokio::task::spawn_blocking({
        let session = session.clone();
        move || {
            wait_for("hydrated from the room", Duration::from_secs(10), || {
                session.snapshot().hydrated
            })
        }
    })
    .await
    .unwrap();

    let SendOutcome::Started { message_id } = session.send(SendRequest::text("hi host")).unwrap()
    else {
        panic!("idle thread starts a turn");
    };
    assert_eq!(session.snapshot().pending.len(), 1);
    assert!(
        !session.snapshot().working,
        "sending is not confirmed host activity"
    );
    assert_eq!(
        session.composer().send_state,
        Some(pacific_client::SendState::Sending)
    );
    assert_ne!(
        client.workspace().session(THREAD).unwrap().indicator,
        ThreadIndicator::Working
    );

    let host_doc = LoroDoc::new();
    let start = Instant::now();
    let answered = loop {
        if let Some(id) = host_answers(&edge, &host_doc) {
            break id;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "command never reached the room"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(answered, message_id);

    tokio::task::spawn_blocking({
        let session = session.clone();
        let message_id = message_id.clone();
        move || {
            wait_for("echo adopted + reply", Duration::from_secs(10), || {
                let snap = session.snapshot();
                snap.pending.is_empty()
                    && snap.entry(&message_id).is_some_and(|e| e.echo.is_none())
                    && snap.entry("reply-1").is_some()
            })
        }
    })
    .await
    .unwrap();
    assert_eq!(session.composer().send_state, None);
    let composer = session.composer();
    assert!(composer.room.connected);
    assert_eq!(composer.live.indicator, ThreadIndicator::Idle);

    client.on_background();
    client.shutdown();
    drop(session);
    drop(client);
    let mut config = ClientConfig::new("http://127.0.0.1:9", dir.path());
    config.device_id = "ios-live".into();
    let offline = Client::new(
        config,
        Credentials::Dev {
            user_id: "user-1".into(),
            org_id: "org-1".into(),
        },
        Arc::new(NullListener),
    )
    .unwrap();
    let reopened = offline.open_session(THREAD).unwrap();
    let snap = reopened.snapshot();
    assert!(snap.hydrated);
    assert!(
        snap.entry("reply-1").is_some(),
        "transcript restored from disk"
    );
    assert!(snap.entry(&message_id).is_some_and(|e| e.echo.is_none()));
    offline.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sends_survive_a_room_outage_and_deliver_on_rejoin() {
    let edge = MockEdge::start().await;
    let _host = HostRegistry::start(&edge).await;
    edge.refuse_thread_joins(true);
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    tokio::task::spawn_blocking({
        let client = client.clone();
        move || {
            wait_for("thread row", Duration::from_secs(10), || {
                client.workspace().session(THREAD).is_some()
            })
        }
    })
    .await
    .unwrap();
    let session = client.open_session(THREAD).unwrap();
    session
        .send(SendRequest::text("while the room is down"))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(edge.rows(THREAD).is_empty(), "room refused");
    assert_eq!(session.snapshot().pending.len(), 1, "durable echo stays");
    let store = pacific_sync::DocsStore::open(dir.path()).unwrap();
    assert!(
        store
            .sync_job_version(THREAD, "viewer-delivery")
            .unwrap()
            .is_some(),
        "an early successful wake cannot retire unpushed rows"
    );
    assert_eq!(edge.last_nudge_row_count(THREAD), Some(0));

    edge.refuse_thread_joins(false);
    let start = Instant::now();
    while edge.rows(THREAD).is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "outbox never delivered"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let start = Instant::now();
    while store
        .sync_job_version(THREAD, "viewer-delivery")
        .unwrap()
        .is_some()
    {
        assert!(start.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        edge.last_nudge_row_count(THREAD).unwrap() > 0,
        "the final host wake follows command publication"
    );
    let host_doc = LoroDoc::new();
    let start = Instant::now();
    while host_answers(&edge, &host_doc).is_none() {
        assert!(start.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::task::spawn_blocking({
        let session = session.clone();
        move || {
            wait_for("adopted after rejoin", Duration::from_secs(10), || {
                session.snapshot().pending.is_empty()
            })
        }
    })
    .await
    .unwrap();
    client.shutdown();
}

fn b64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            A[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            A[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn unb64(input: &str) -> Vec<u8> {
    let value = |c: u8| -> u32 {
        match c {
            b'A'..=b'Z' => (c - b'A') as u32,
            b'a'..=b'z' => (c - b'a' + 26) as u32,
            b'0'..=b'9' => (c - b'0' + 52) as u32,
            b'+' => 62,
            _ => 63,
        }
    };
    let (mut out, mut buf, mut bits) = (Vec::new(), 0u32, 0u32);
    for &c in input.as_bytes() {
        if c == b'=' {
            break;
        }
        buf = (buf << 6) | value(c);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    out
}

#[derive(Default)]
struct HostService {
    chunks: Mutex<std::collections::BTreeMap<(String, u64), String>>,
    committed: Mutex<Vec<(String, String, Vec<u8>)>>,
    spaces: Mutex<Vec<String>>,
}

const HOST_IMAGE: &str = "/Users/dev/.pacific/uploads/host.png";

fn host_image() -> Vec<u8> {
    (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect()
}

#[async_trait::async_trait]
impl pacific_rpc::RpcService for HostService {
    async fn handle(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<pacific_rpc::RpcReply, pacific_rpc::RpcError> {
        use serde_json::json;
        use pacific_rpc::{RpcReply, methods as m};
        let value = match method {
            m::LIST_HARNESSES => json!([
                {"id": "claude-code", "name": "Claude Code", "supportsSteering": true,
                 "steeringMode": "step-boundary", "reasoningLevels": ["high"], "installed": true,
                 "canInstall": false, "enabled": true},
                {"id": "mock", "name": "Mock", "supportsSteering": false,
                 "steeringMode": "turn-boundary", "reasoningLevels": [], "installed": true, "canInstall": false},
            ]),
            m::LIST_MODELS => json!([
                {"id": "claude-opus-5", "label": "claude-opus-5", "reasoningLevels": ["high"], "options": []},
                {"id": "claude-opus-5[1m]", "label": "Opus 5 (1M)", "reasoningLevels": ["high"], "options": []},
            ]),
            m::LIST_REFS => {
                json!([{ "name": "main", "current": true }, { "name": "feature/live", "current": false, "worktreePath": "/wt/live" }])
            }
            m::LIST_FOLDERS => {
                json!({ "path": params["path"].as_str().unwrap_or("/Users/dev"), "entries": [{ "name": "live", "isDir": true, "isRepo": true }], "truncated": false })
            }
            m::UPLOAD_CHUNK => {
                let id = params["uploadId"].as_str().unwrap_or_default().to_owned();
                let seq = params["seq"].as_u64().unwrap_or(0);
                let data = params["data"].as_str().unwrap_or_default().to_owned();
                self.chunks.lock().unwrap().insert((id, seq), data);
                json!({ "ok": true })
            }
            m::UPLOAD_COMMIT => {
                let id = params["uploadId"].as_str().unwrap_or_default().to_owned();
                let name = params["fileName"].as_str().unwrap_or_default().to_owned();
                let data: String = self
                    .chunks
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|((u, _), _)| *u == id)
                    .map(|(_, d)| d.clone())
                    .collect();
                self.committed
                    .lock()
                    .unwrap()
                    .push((id.clone(), name.clone(), unb64(&data)));
                json!({ "path": format!("/Users/dev/.pacific/uploads/{}-{name}", &id[..8]) })
            }
            m::READ_ATTACHMENT_CHUNK => {
                let offset = params["offset"].as_u64().unwrap_or(0) as usize;
                let bytes = host_image();
                let end = (offset + 45_000).min(bytes.len());
                json!({ "name": "host.png", "mimeType": "image/png", "data": b64(&bytes[offset..end]),
                        "nextOffset": end, "done": end == bytes.len() })
            }
            m::MUTATE => {
                self.spaces
                    .lock()
                    .unwrap()
                    .push(params["spaceId"].as_str().unwrap_or_default().to_owned());
                json!({ "ok": true })
            }
            m::WATCH_CHECKOUT_CHANGE_REQUEST => {
                let item = json!({
                    "checkoutId": "co-live", "deviceId": HOST, "cwd": params["cwd"], "branch": "feature/live",
                    "changeRequest": { "provider": "github", "number": 7, "title": "Live PR",
                        "url": "https://github.com/x/y/pull/7", "state": "open",
                        "baseRef": "main", "headRef": "feature/live" },
                    "updatedAt": Utc::now(),
                });
                let stream = futures::StreamExt::chain(
                    futures::stream::once(async move { item }),
                    futures::stream::pending(),
                );
                return Ok(RpcReply::Stream(Box::pin(stream)));
            }
            other => return Err(pacific_rpc::RpcError::UnknownMethod(other.to_owned())),
        };
        Ok(RpcReply::Value(value))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_rpcs_ride_the_device_relay() {
    let edge = MockEdge::start().await;
    let _host = HostRegistry::start(&edge).await;
    let service = Arc::new(HostService::default());
    let _relay = pacific_rpc::HostRelay::spawn(
        pacific_rpc::HostRelayConfig::new(
            edge.edge_url(),
            HOST,
            Arc::new(pacific_rpc::StaticToken("t".into())),
        ),
        service.clone(),
        Arc::new(|_| true),
    );
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    let start = Instant::now();
    while !(edge.relay_host_connected(HOST)
        && client.workspace().device(HOST).is_some_and(|d| d.online))
    {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "host never reachable"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let harnesses = pacific_client::runtime::run({
        let client = client.clone();
        async move { Ok(client.list_harnesses(HOST).await) }
    })
    .await
    .unwrap();
    assert_eq!(
        harnesses.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        ["claude-code"]
    );
    assert_eq!(harnesses[0].mid_turn_steering(), Some(true));

    let c = client.clone();
    let models =
        pacific_client::runtime::run(async move { Ok(c.list_models(HOST, "claude-code").await) })
            .await
            .unwrap();
    assert_eq!(models.len(), 1, "[1m] variant folded: {models:?}");
    assert_eq!(models[0].label, "Opus 5");

    let c = client.clone();
    let refs =
        pacific_client::runtime::run(async move { c.list_refs(HOST, "/Users/dev/live").await })
            .await
            .unwrap();
    assert_eq!(refs[1].worktree_path.as_deref(), Some("/wt/live"));

    let c = client.clone();
    let folders = pacific_client::runtime::run(async move { c.list_folders(HOST, None).await })
        .await
        .unwrap();
    assert!(folders.entries[0].is_repo);

    let data: Vec<u8> = (0..1_200_000u32).map(|i| (i % 253) as u8).collect();
    let progress = Arc::new(Mutex::new(Vec::new()));
    let seen = progress.clone();
    let c = client.clone();
    let upload = data.clone();
    let path = pacific_client::runtime::run(async move {
        c.upload_attachment(
            HOST,
            "photo 1.png",
            upload,
            Some(Arc::new(move |f| seen.lock().unwrap().push(f))),
        )
        .await
    })
    .await
    .unwrap();
    assert!(path.ends_with("-photo_1.png"), "{path}");
    let committed = service.committed.lock().unwrap().last().cloned().unwrap();
    assert_eq!(committed.1, "photo_1.png");
    assert_eq!(committed.2, data);
    assert_eq!(progress.lock().unwrap().last().copied(), Some(1.0));

    let c = client.clone();
    let image =
        pacific_client::runtime::run(async move { c.read_attachment(HOST, HOST_IMAGE).await })
            .await
            .unwrap();
    assert_eq!(*image, host_image());

    let start = Instant::now();
    loop {
        let pr = client
            .workspace()
            .session(THREAD)
            .and_then(|r| r.pull_request.clone());
        if let Some(pr) = pr {
            assert_eq!(pr.number, 7);
            assert_eq!(client.workspace().pull_requests.open[0].id, THREAD);
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "PR status never arrived"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let session = client.open_session(THREAD).unwrap();
    let start = Instant::now();
    while !session.composer().host.capabilities.queued_attachments {
        assert!(start.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    session
        .send(SendRequest {
            text: "look at this".into(),
            attachments: vec![pacific_client::OutgoingAttachment {
                name: "shot.png".into(),
                mime_type: "image/png".into(),
                data: vec![1, 2, 3, 4, 5],
            }],
            worktree: None,
            busy: Default::default(),
        })
        .unwrap();
    let pending = session.snapshot().pending[0].clone();
    assert_eq!(pending.visible_text, "look at this");
    let reference = pending.images[0].clone();
    let (upload_id, name) = pacific_client::attachments::parse_pending_ref(&reference).unwrap();
    let (upload_id, name) = (upload_id.to_owned(), name.to_owned());
    let start = Instant::now();
    loop {
        let found = service
            .committed
            .lock()
            .unwrap()
            .iter()
            .any(|(id, n, bytes)| *id == upload_id && *n == name && bytes == &vec![1, 2, 3, 4, 5]);
        if found {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "escort never delivered"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let c = client.clone();
    let space_id =
        pacific_client::runtime::run(
            async move { c.create_project(HOST, "/Users/dev/new", true).await },
        )
        .await
        .unwrap();
    assert!(service.spaces.lock().unwrap().contains(&space_id));
    client.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pr_watch_waits_for_its_hosts_presence_instead_of_dialing() {
    async fn until(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(secs), "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let pr = |client: &Client| {
        client
            .workspace()
            .session(THREAD)
            .and_then(|r| r.pull_request.clone())
            .map(|pr| pr.number)
    };

    let edge = MockEdge::start().await;
    let doc = Arc::new(Mutex::new(RegistryDoc::new(HOST)));
    {
        let (device, space, thread) = host_rows(Utc::now());
        let mut doc = doc.lock().unwrap();
        doc.upsert_device(&device).unwrap();
        doc.upsert_space(&space).unwrap();
        doc.upsert_thread(&thread).unwrap();
    }
    let host = RegistryClient::connect(&edge.registry.url(), doc.clone(), HOST)
        .await
        .unwrap();
    host.nudge();
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    until("the thread to list", 10, || client.workspace().session(THREAD).is_some()).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(edge.relay_client_dials(HOST), 0, "dialed a host with no presence");

    let relay = pacific_rpc::HostRelay::spawn(
        pacific_rpc::HostRelayConfig::new(
            edge.edge_url(),
            HOST,
            Arc::new(pacific_rpc::StaticToken("t".into())),
        ),
        Arc::new(HostService::default()),
        Arc::new(|_| true),
    );
    until("the host's relay", 10, || edge.relay_host_connected(HOST)).await;
    let beat = Instant::now();
    host.set_presence(pacific_client_now());
    until("the PR status", 10, || pr(&client) == Some(7)).await;
    assert!(
        beat.elapsed() < Duration::from_secs(3),
        "the watch waited {:?} after the host's beat",
        beat.elapsed()
    );

    drop(relay);
    host.set_presence(pacific_client_now() - 60_000);
    until("the host to read offline", 10, || {
        client.workspace().device(HOST).is_some_and(|d| !d.online)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let settled = edge.relay_client_dials(HOST);
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(
        edge.relay_client_dials(HOST),
        settled,
        "kept dialing a host that went offline"
    );
    assert_eq!(pr(&client), Some(7), "the PR left the thread with its host");
    client.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_launch_with_no_network_dials_nothing_until_the_network_comes_back() {
    let edge = MockEdge::start().await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    tokio::time::sleep(Duration::from_millis(50)).await;
    client.set_network_online(false);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(edge.connections(), 0, "dialed with no network");

    let back = Instant::now();
    client.set_network_online(true);
    while edge.connections() == 0 {
        assert!(back.elapsed() < Duration::from_secs(2), "didn't dial once the network was back");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    client.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_online_launch_dials_as_soon_as_the_network_is_reported() {
    let edge = MockEdge::start().await;
    let dir = tempfile::tempdir().unwrap();
    let start = Instant::now();
    let client = phone(&edge, dir.path());
    client.set_network_online(true);
    while edge.connections() == 0 {
        assert!(start.elapsed() < Duration::from_secs(2), "never dialed");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let reported = start.elapsed();
    assert!(reported < Duration::from_millis(150), "an online launch waited {reported:?}");
    client.shutdown();

    let edge = MockEdge::start().await;
    let dir = tempfile::tempdir().unwrap();
    let start = Instant::now();
    let client = phone(&edge, dir.path());
    while edge.connections() == 0 {
        assert!(start.elapsed() < Duration::from_secs(2), "never dialed without a report");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let unreported = start.elapsed();
    assert!(
        unreported < Duration::from_millis(1400),
        "a platform that never reports waited {unreported:?}"
    );
    eprintln!("first dial: reported online {reported:?}, never reported {unreported:?}");
    client.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_born_sessions_reach_the_host_before_their_first_command() {
    let edge = MockEdge::start().await;
    let host = HostRegistry::start(&edge).await;
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    let start = Instant::now();
    while !client.workspace().synced || client.workspace().project(SPACE).is_none() {
        assert!(start.elapsed() < Duration::from_secs(10), "sync");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let thread_id = client
        .create_session(pacific_client::NewSession {
            target: pacific_client::SessionTarget::Project {
                space_id: SPACE.into(),
            },
            config: None,
            branch: None,
            cwd: None,
            title: None,
        })
        .unwrap();
    let session = client.open_session(&thread_id).unwrap();
    session.send(SendRequest::text("first words")).unwrap();
    let start = Instant::now();
    loop {
        let row = host.doc.lock().unwrap().thread(&thread_id).unwrap();
        if let Some(row) = row {
            assert_eq!(row.room_gen, Some(2));
            assert_eq!(row.device_id, HOST);
            assert_eq!(row.cwd.as_deref(), Some("/Users/dev/live"));
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "thread row never reached the host"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let start = Instant::now();
    while edge.rows(&thread_id).is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "command never reached the room"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(edge.host_hint(&thread_id).as_deref(), Some(HOST));
    client.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acked_command_recovers_failed_host_wake_without_opening_the_thread() {
    let edge = MockEdge::start().await;
    let _host = HostRegistry::start(&edge).await;
    edge.nudge_status(500);
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    await_thread(&client, THREAD).await;
    let session = client.open_session(THREAD).unwrap();
    session
        .send(SendRequest::text("wake the cold host"))
        .unwrap();
    let store = pacific_sync::DocsStore::open(dir.path()).unwrap();
    let start = Instant::now();
    while edge.rows(THREAD).is_empty() || store.has_pending_thread_updates(THREAD).unwrap() {
        assert!(start.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let start = Instant::now();
    while edge.nudges(THREAD) < 2 {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "host wake was not retried"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        store
            .sync_job_version(THREAD, "viewer-delivery")
            .unwrap()
            .is_some()
    );
    client.shutdown();
    drop(session);
    drop(client);
    let before = edge.nudges(THREAD);
    edge.nudge_status(200);
    let restarted = phone(&edge, dir.path());
    let start = Instant::now();
    while edge.nudges(THREAD) <= before
        || store
            .sync_job_version(THREAD, "viewer-delivery")
            .unwrap()
            .is_some()
    {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "ACKed command lost its host wake on restart"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    restarted.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_host_wake_settles_instead_of_retrying_forever() {
    let edge = MockEdge::start().await;
    let _host = HostRegistry::start(&edge).await;
    edge.nudge_status(403);
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    await_thread(&client, THREAD).await;
    let session = client.open_session(THREAD).unwrap();
    session
        .send(SendRequest::text("to a foreign host"))
        .unwrap();
    let store = pacific_sync::DocsStore::open(dir.path()).unwrap();
    let start = Instant::now();
    while edge.rows(THREAD).is_empty()
        || store.has_pending_thread_updates(THREAD).unwrap()
        || store
            .sync_job_version(THREAD, "viewer-delivery")
            .unwrap()
            .is_some()
    {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "a refused wake kept its receipt"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let settled = edge.nudges(THREAD);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(edge.nudges(THREAD), settled, "a refused wake was retried");
    client.shutdown();
}

async fn await_thread(client: &Client, thread: &str) {
    let start = Instant::now();
    while client.workspace().session(thread).is_none() {
        assert!(start.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn immediate_exit_after_first_send_recovers_new_thread_on_each_host_platform() {
    for (platform, harness) in [
        ("windows", HarnessId::Codex),
        ("macos", HarnessId::Cursor),
        ("linux", HarnessId::ClaudeCode),
    ] {
        let edge = MockEdge::start().await;
        let host = HostRegistry::start(&edge).await;
        let (mut device, _, _) = host_rows(Utc::now());
        device.platform = platform.into();
        host.doc.lock().unwrap().upsert_device(&device).unwrap();
        host.client.nudge();
        edge.refuse_thread_joins(true);
        edge.nudge_status(500);
        let dir = tempfile::tempdir().unwrap();
        let client = phone(&edge, dir.path());
        await_thread(&client, THREAD).await;
        let thread = client
            .create_session(pacific_client::NewSession {
                target: pacific_client::SessionTarget::Project {
                    space_id: SPACE.into(),
                },
                config: Some(ThreadConfig {
                    harness,
                    model: None,
                    reasoning: None,
                    unrecognized_reasoning: None,
                    unrecognized_sandbox: None,
                    model_options: Default::default(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    access: Default::default(),
                    plan: false,
                }),
                branch: None,
                cwd: None,
                title: None,
            })
            .unwrap();
        let session = client.open_session(&thread).unwrap();
        let SendOutcome::Started { message_id } = session
            .send(SendRequest::text("first message before closing"))
            .unwrap()
        else {
            panic!()
        };
        let store = pacific_sync::DocsStore::open(dir.path()).unwrap();
        let bytes = store
            .load_snapshot(pacific_doc::REGISTRY_DOC_ID)
            .unwrap()
            .unwrap();
        let saved = RegistryDoc::from_bytes(&bytes, "ios-live").unwrap();
        assert!(
            saved.thread(&thread).unwrap().is_some(),
            "{platform}: first send returned before its registry row was saved"
        );
        assert!(!session.snapshot().working);
        client.shutdown();
        drop(session);
        drop(client);
        edge.refuse_thread_joins(false);
        edge.nudge_status(200);
        let restarted = phone(&edge, dir.path());
        assert!(
            restarted.workspace().session(&thread).is_some(),
            "{platform}: new registry row was not durable"
        );
        let store = pacific_sync::DocsStore::open(dir.path()).unwrap();
        let start = Instant::now();
        while edge.rows(&thread).is_empty()
            || edge.nudges(&thread) == 0
            || store.has_pending_thread_updates(&thread).unwrap()
            || store
                .sync_job_version(&thread, "viewer-delivery")
                .unwrap()
                .is_some()
        {
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "{platform}: first send was stranded without a UI open"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let doc = SessionDoc::from_doc(LoroDoc::new());
        for row in edge.rows(&thread) {
            doc.doc().import(&row.bytes).unwrap();
        }
        let commands = doc.read_commands().unwrap();
        assert_eq!(
            commands.len(),
            1,
            "{platform}: recovery duplicated the command"
        );
        assert!(
            matches!(&commands[0].payload, SessionCommandPayload::Run { request, message_id: id } if id.as_str() == message_id.as_str() && request.harness == Some(harness))
        );
        restarted.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_wakes_yield_delivery_capacity_to_later_threads() {
    let edge = MockEdge::start().await;
    let host = HostRegistry::start(&edge).await;
    edge.nudge_status(500);
    edge.nudge_status_for("z-healthy", 200);
    for n in 0..9 {
        let (_, _, mut row) = host_rows(Utc::now());
        row.id = if n == 8 {
            "z-healthy".into()
        } else {
            format!("a-stalled-{n}")
        };
        host.doc.lock().unwrap().upsert_thread(&row).unwrap();
    }
    host.client.nudge();
    let dir = tempfile::tempdir().unwrap();
    let client = phone(&edge, dir.path());
    await_thread(&client, "z-healthy").await;
    for n in 0..8 {
        client
            .open_session(&format!("a-stalled-{n}"))
            .unwrap()
            .send(SendRequest::text("stalled wake"))
            .unwrap();
    }
    let start = Instant::now();
    while edge.nudges("a-stalled-7") == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "delivery slots did not fill"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    client
        .open_session("z-healthy")
        .unwrap()
        .send(SendRequest::text("healthy destination"))
        .unwrap();
    let store = pacific_sync::DocsStore::open(dir.path()).unwrap();
    let start = Instant::now();
    while edge.nudges("z-healthy") == 0
        || store
            .sync_job_version("z-healthy", "viewer-delivery")
            .unwrap()
            .is_some()
    {
        assert!(
            start.elapsed() < Duration::from_secs(16),
            "stalled wakes starved the next delivery"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        store
            .sync_job_version("a-stalled-0", "viewer-delivery")
            .unwrap()
            .is_some(),
        "yielding must preserve the stalled obligation"
    );
    client.shutdown();
}
