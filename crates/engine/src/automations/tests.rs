use super::*;
use crate::{DocHostConfig, HarnessRegistry, RunJournal, WorkspaceHostConfig};
use pacific_harness::mock::MockHarness;
use pacific_proto::{AgentEvent, ThreadRole};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

fn fixture(root: &Path, device: &str, edge: EdgeConfig) -> Dispatcher {
    let store = Arc::new(pacific_sync::DocsStore::open(root).unwrap());
    let ws = WorkspaceHost::open(
        store.clone(),
        WorkspaceHostConfig {
            device_id: device.into(),
            device_name: "Test".into(),
            platform: "test".into(),
            org_id: "org".into(),
            user_id: "owner".into(),
            edge: None,
            local_only: false,
        },
    )
    .unwrap();
    let docs = DocHost::new(
        store,
        DocHostConfig {
            device_id: device.into(),
            default_harness: HarnessId::Mock,
            edge: None,
        },
    );
    let registry = Arc::new(HarnessRegistry::new());
    registry.register(Arc::new(MockHarness {
        script: vec![
            AgentEvent::TextDelta {
                text: "Done".into(),
            },
            AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: None,
            },
        ],
    }));
    let sessions = SessionsEngine::new(
        device.into(),
        Arc::new(RunJournal::open(root.join("journals")).unwrap()),
        registry,
    );
    sessions.set_no_ipc_port();
    sessions.set_scratch_root(root.join("scratch"));
    sessions.set_doc_host(docs.clone());
    docs.set_workspace(ws.clone());
    docs.set_sessions(sessions.clone());
    docs.boot_recovery_finished();
    Dispatcher {
        ws,
        docs,
        sessions,
        api: Api::new(edge, "org"),
        ledger: Ledger::open(&root.join("ledger")).unwrap(),
    }
}

fn job() -> Job {
    serde_json::from_value(json!({
        "automation":{"name":"Daily","prompt":"Check","deviceId":"local","threadMode":"standing",
            "harness":"mock","model":"mock-1","projectId":"project","spaceId":"coordinator"},
        "run":{"id":"run-1","automationId":"a","trigger":"webhook"},
        "context":"untrusted","leaseId":"lease"
    }))
    .unwrap()
}

#[test]
fn receipts_survive_restart_before_submission_during_a_turn_and_after_completion() {
    let dir = tempfile::tempdir().unwrap();
    let open = || Ledger::open(&dir.path().join("ledger")).unwrap();
    let mut j = job();
    let initial = open().reserve(&j).unwrap();
    assert!(initial.create && !initial.started);
    j.lease_id = "replacement".into();
    let rebound = open().reserve(&j).unwrap();
    assert_eq!(initial.thread, rebound.thread);
    assert!(!open().owns(&job()).unwrap());
    assert!(open().mark_started(&job()).is_err());
    assert!(open().finish(&job(), &Outcome::new("failed")).is_err());
    open().mark_started(&j).unwrap();
    assert!(open().reserve(&j).unwrap().started);
    assert!(open().mark_started(&j).is_err());
    open().finish(&j, &Outcome::failed("test")).unwrap();
    let result = open().reserve(&j).unwrap().result.unwrap();
    assert_eq!(result.status, "failed");
    assert_eq!(result.error.unwrap(), "test");
    j.run.id = "run-2".into();
    assert_ne!(initial.thread, open().reserve(&j).unwrap().thread);
}

#[tokio::test]
async fn inheritance_for_coordinators_delegates_and_explicit_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let d = fixture(
        dir.path(),
        "local",
        EdgeConfig::with_static_token("http://unused", "token"),
    );
    d.ws.create_space("p", "local", "/project", None, false)
        .unwrap();
    d.ws.create_coordinated_thread(
        "c",
        Some("p"),
        None,
        None,
        None,
        None,
        None,
        None,
        Coordination {
            role: Some(ThreadRole::Coordinator),
            ..Default::default()
        },
    )
    .unwrap();
    d.ws.create_coordinated_thread(
        "t",
        Some("p"),
        None,
        Some("cloud-machine"),
        None,
        None,
        None,
        None,
        Coordination {
            coordinator_id: Some("c".into()),
            ..Default::default()
        },
    )
    .unwrap();
    d.ws.create_thread_with_parent("nested", Some("p"), None, None, None, Some("t".into()))
        .unwrap();
    for (thread, device) in [("c", "local"), ("t", "cloud"), ("nested", "local")] {
        let mut body = json!({});
        super::super::inherit(&mut body, d.ws.thread(thread).unwrap().as_ref(), &d.ws);
        assert_eq!(
            body,
            json!({"threadMode":"new","enabled":true,"projectId":"p","spaceId":"c","deviceId":device})
        );
    }
    let mut body =
        json!({"projectId":null,"deviceId":"other","enabled":false,"threadMode":"standing"});
    let expected = body.clone();
    super::super::inherit(&mut body, d.ws.thread("t").unwrap().as_ref(), &d.ws);
    assert_eq!(body, expected);
    for action in ["claim", "report", "../other"] {
        let result = super::super::call(&d.ws, json!({"action":action,"body":{}})).await;
        assert!(matches!(result, Err(pacific_rpc::RpcError::BadParams(_))));
    }
}

// A small HTTP peer verifies the wire contract without external credentials.
async fn server(responses: Vec<(u16, Value)>) -> (EdgeConfig, JoinHandle<Vec<(String, Value)>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let edge = EdgeConfig::with_static_token(
        format!("http://{}", listener.local_addr().unwrap()),
        "owner-token",
    );
    let task = tokio::spawn(async move {
        let mut requests = vec![];
        let mut bearer = "Bearer owner-token";
        for (status, response) in responses {
            let mut stream = BufReader::new(listener.accept().await.unwrap().0);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let action = if line.starts_with("POST /runner/token ") {
                "token".to_owned()
            } else {
                line.strip_prefix("POST /automations/org/")
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .to_owned()
            };
            let mut length = 0;
            let mut authorized = false;
            loop {
                line.clear();
                assert!(stream.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                let (key, value) = line.trim().split_once(": ").unwrap();
                if key.eq_ignore_ascii_case("content-length") {
                    length = value.parse().unwrap();
                }
                if key.eq_ignore_ascii_case("authorization") {
                    authorized = value == bearer;
                }
            }
            if action == "token" {
                bearer = "Bearer runner-token";
            } else {
                assert!(authorized);
            }
            let mut buf = vec![0; length];
            stream.read_exact(&mut buf).await.unwrap();
            // A follow-up claim can race the first report.
            let body = if action == "claim" && response.get("job").is_none() {
                json!({"job":null})
            } else if action == "report" && response.get("job").is_some() {
                json!({"ok":true})
            } else {
                response
            }
            .to_string();
            requests.push((action, serde_json::from_slice(&buf).unwrap()));
            stream.write_all(format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        }
        requests
    });
    (edge, task)
}

#[tokio::test]
async fn standing_run_uses_project_and_space_then_replays_only_the_terminal_report() {
    let dir = tempfile::tempdir().unwrap();
    let (edge, wire) = server(vec![(200, json!({"ok":true})); 3]).await;
    let mut d = fixture(dir.path(), "local", edge);
    d.ws.create_space(
        "project",
        "local",
        dir.path().to_str().unwrap(),
        None,
        false,
    )
    .unwrap();
    let mut j = job();
    tokio::time::timeout(Duration::from_secs(10), d.handle(&j))
        .await
        .unwrap()
        .unwrap();
    let r = d.ledger.reserve(&j).unwrap();
    assert_eq!(r.result.unwrap().status, "completed");
    let t = d.ws.thread(&r.thread).unwrap().unwrap();
    assert_eq!(t.space_id.as_deref(), Some("project"));
    assert_eq!(t.coordinator_id.as_deref(), Some("coordinator"));
    assert_eq!(t.config.unwrap().model.as_deref(), Some("mock-1"));
    assert!(
        d.sessions
            .last_request(&r.thread)
            .unwrap()
            .prompt
            .contains("Untrusted webhook data")
    );
    d.ledger = Ledger::open(&dir.path().join("ledger")).unwrap();
    j.lease_id = "replacement".into();
    d.handle(&j).await.unwrap();
    assert_eq!(d.ws.read_threads().unwrap().len(), 1);
    let requests = wire.await.unwrap();
    for ((action, body), (status, lease)) in requests.iter().zip([
        ("running", "lease"),
        ("completed", "lease"),
        ("completed", "replacement"),
    ]) {
        assert_eq!(action, "report");
        assert_eq!(
            body,
            &json!({"id":"run-1","threadId":r.thread,"status":status,"leaseId":lease})
        );
    }
}

#[tokio::test]
async fn cloud_claim_uses_runner_id_and_resumes_registry_thread() {
    let dir = tempfile::tempdir().unwrap();
    let (edge,wire)=server(vec![
        (200,json!({"accessToken":"runner-token"})),
        (200,json!({"job":{
            "automation":{"name":"cloud","prompt":"check","threadMode":"existing","threadId":"other","deviceId":"cloud"},
            "run":{"id":"run-1","threadId":"resume"},"leaseId":"l"
        }})),
        (200,json!({"job":null})),
        (200,json!({"ok":true})),
        (200,json!({"ok":true})),
    ]).await;
    let identity = Arc::new(crate::runner::RunnerIdentity::generate_for_test(
        "org",
        "owner",
        "cloud-machine",
        &edge.url,
    ));
    let auth = crate::Auth::new_runner(
        crate::AuthConfig::new(&edge.url, dir.path()),
        identity.clone(),
    );
    let edge = EdgeConfig::new(edge.url, Arc::new(auth)).with_device(identity.device_id());
    let d = Arc::new(fixture(dir.path(), identity.device_id(), edge));
    d.ws.create_thread(
        "resume",
        None,
        Some("cloud-machine"),
        None,
        Some(dir.path().to_str().unwrap().into()),
    )
    .unwrap();
    let task = tokio::spawn(d.clone().poll());
    let requests = tokio::time::timeout(Duration::from_secs(10), wire)
        .await
        .unwrap()
        .unwrap();
    task.abort();
    assert_eq!(requests[0].0, "token");
    assert_eq!(requests[0].1["deviceId"], "cloud-machine");
    assert_eq!(
        requests[1],
        ("claim".into(), json!({"deviceId":"cloud-machine"}))
    );
    assert!(
        requests
            .iter()
            .any(|(a, b)| a == "report" && b["threadId"] == "resume" && b["status"] == "completed")
    );
    assert_eq!(d.ws.read_threads().unwrap().len(), 1);
}

#[tokio::test]
async fn cancellation_and_stale_leases_prevent_submission() {
    for stale in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let replies = if stale {
            vec![(409, json!({"error":"expired"}))]
        } else {
            vec![
                (200, json!({"ok":true,"cancelRequested":true})),
                (200, json!({"ok":true})),
            ]
        };
        let (edge, wire) = server(replies).await;
        let d = fixture(dir.path(), "local", edge);
        d.handle(&job()).await.unwrap();
        let requests = wire.await.unwrap();
        assert_eq!(
            requests.last().unwrap().1["status"],
            if stale { "running" } else { "cancelled" }
        );
        assert!(d.ws.read_threads().unwrap().is_empty());
        assert!(!d.ledger.reserve(&job()).unwrap().started);
    }
}

#[tokio::test]
async fn automation_heartbeat_observes_cancel_and_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let (edge, wire) = server(vec![(200, json!({"ok":true,"cancelRequested":true}))]).await;
    let d = fixture(dir.path(), "local", edge);
    let j = job();
    let mut expires = Instant::now() + LEASE - HEARTBEAT;
    assert!(matches!(
        d.heartbeat(&j, "thread", &mut expires).await,
        Signal::Cancel
    ));
    assert_eq!(
        wire.await.unwrap()[0].1,
        json!({"status":"running","threadId":"thread","id":"run-1","leaseId":"lease"})
    );
    expires = Instant::now();
    assert!(matches!(
        d.heartbeat(&j, "thread", &mut expires).await,
        Signal::Lost
    ));
}

#[tokio::test]
async fn existing_thread_waits_until_idle_and_wrong_machine_cannot_take_over() {
    let dir = tempfile::tempdir().unwrap();
    let d = fixture(
        dir.path(),
        "local",
        EdgeConfig::with_static_token("http://unused", "token"),
    );
    d.ws.create_thread(
        "old",
        None,
        Some("local"),
        None,
        Some(dir.path().to_str().unwrap().into()),
    )
    .unwrap();
    let mut j = job();
    j.automation.thread_id = Some("old".into());
    j.automation.thread_mode = "existing".into();
    let r = d.ledger.reserve(&j).unwrap();
    assert_eq!(r.thread, "old");
    d.sessions.seed_status("old", SessionStatus::Working);
    assert!(
        tokio::time::timeout(
            Duration::from_millis(100),
            d.execute(&j, "old", false, false)
        )
        .await
        .is_err()
    );
    assert!(!d.ledger.reserve(&j).unwrap().started);
    d.sessions.seed_status("old", SessionStatus::Idle);
    j.automation.device_id = Some("remote".into());
    assert!(d.execute(&j, "old", false, false).await.is_err());
    j.automation.device_id = Some("local".into());
    let outcome = tokio::time::timeout(Duration::from_secs(10), d.execute(&j, "old", false, false))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome.status, "completed", "{:?}", outcome.error);
    let outcome = d.execute(&j, "old", false, true).await.unwrap();
    assert_eq!(outcome.status, "completed");
    let entries = d
        .docs
        .open("old")
        .unwrap()
        .doc()
        .read_entries_shared()
        .unwrap();
    assert_eq!(
        entries
            .iter()
            .filter(|e| e.role == MessageRole::User)
            .count(),
        1
    );
}

#[tokio::test]
async fn new_runs_get_distinct_threads_and_missing_project_reports_failure() {
    let dir = tempfile::tempdir().unwrap();
    let (edge, wire) = server(vec![(200, json!({"ok":true})); 6]).await;
    let d = fixture(dir.path(), "local", edge);
    let mut j = job();
    j.automation.thread_mode = "new".into();
    j.automation.thread_id = Some("ignore-for-fresh".into());
    j.automation.space_id = None;
    d.handle(&j).await.unwrap();
    assert!(d.ws.read_threads().unwrap().is_empty());
    j.automation.project_id = None;
    for id in ["fresh-1", "fresh-2"] {
        j.run.id = id.into();
        tokio::time::timeout(Duration::from_secs(10), d.handle(&j))
            .await
            .unwrap()
            .unwrap();
    }
    let requests = wire.await.unwrap();
    assert_eq!(requests[1].1["status"], "failed");
    assert!(requests[1].1["error"].as_str().unwrap().contains("project"));
    assert_eq!(requests[3].1["status"], "completed");
    assert_eq!(requests[5].1["status"], "completed");
    assert_ne!(requests[3].1["threadId"], requests[5].1["threadId"]);
    assert_eq!(d.ws.read_threads().unwrap().len(), 2);
}
