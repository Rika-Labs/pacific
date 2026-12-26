use super::*;
use crate::{EdgeConfig, EngineCore, HarnessId, HarnessRegistry, WorkspaceHostConfig};
use pacific_proto::{Coordination, ThreadRole};
use pacific_rpc::{RpcReply, RpcService, methods};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[derive(Default)]
struct Mock {
    reject: Option<u16>,
    calls: Vec<(String, Value)>,
}

async fn edge() -> (EdgeConfig, Arc<Mutex<Mock>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = EdgeConfig::with_static_token(
        format!("http://{}/", listener.local_addr().unwrap()),
        "test-token",
    );
    let state = Arc::new(Mutex::new(Mock::default()));
    let copy = state.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let copy = copy.clone();
            tokio::spawn(async move {
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let action = if line.starts_with("POST /runner/token ") {
                    "token".to_owned()
                } else if let Some(action) = line
                    .strip_prefix("POST /drive/org-a/")
                    .and_then(|s| s.split_whitespace().next())
                {
                    action.to_owned()
                } else {
                    return;
                };
                let mut auth = false;
                let mut len = 0;
                loop {
                    line.clear();
                    if stream.read_line(&mut line).await.unwrap() == 0 {
                        return;
                    }
                    let header = line.trim().to_lowercase();
                    if header.is_empty() {
                        break;
                    }
                    if let Some(size) = header.strip_prefix("content-length: ") {
                        len = size.parse().unwrap();
                    }
                    if header == "authorization: bearer test-token" {
                        auth = true;
                    }
                }
                assert_eq!(auth, action != "token");
                let mut bytes = vec![0; len];
                stream.read_exact(&mut bytes).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                let reject = {
                    let mut state = copy.lock().unwrap();
                    state.calls.push((action.clone(), body.clone()));
                    state.reject
                };
                let response = if reject.is_some() {
                    json!({"error":"test failure"})
                } else if action == "token" {
                    json!({"accessToken":"test-token"})
                } else if action == "read" {
                    json!({"id":"stable","path":"Moved/file.md","text":"from Drive","rev":"r2"})
                } else {
                    json!({"id":"stable","path":body["path"],"rev":"r1"})
                }
                .to_string();
                let message = format!(
                    "HTTP/1.1 {} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reject.unwrap_or(200),
                    response.len(),
                    response
                );
                let _ = stream.write_all(message.as_bytes()).await;
            });
        }
    });
    (config, state)
}

fn workspace(dir: &Path, edge: Option<EdgeConfig>) -> WorkspaceHost {
    WorkspaceHost::open(
        Arc::new(pacific_sync::DocsStore::open(dir).unwrap()),
        WorkspaceHostConfig {
            device_id: "device-a".into(),
            device_name: "Device A".into(),
            platform: "macos".into(),
            org_id: "org-a".into(),
            user_id: "user-a".into(),
            local_only: edge.is_none(),
            edge,
        },
    )
    .unwrap()
}

fn make(ws: &WorkspaceHost, id: &str, project: Option<&str>, coordination: Coordination) -> Thread {
    ws.create_coordinated_thread(
        id,
        project,
        project.is_none().then(|| ws.device_id()),
        None,
        None,
        None,
        None,
        None,
        coordination,
    )
    .unwrap();
    ws.thread(id).unwrap().unwrap()
}

#[tokio::test]
async fn drive_owner_mapping_uses_coordinator_project_across_devices() {
    let dir = tempfile::tempdir().unwrap();
    let ws = workspace(dir.path(), None);
    ws.create_space(
        "project",
        "device-a",
        "/some/repo",
        Some("Comet".into()),
        false,
    )
    .unwrap();
    ws.create_space(
        "other",
        "device-b",
        "/other/repo",
        Some("Other".into()),
        false,
    )
    .unwrap();
    make(
        &ws,
        "space",
        Some("project"),
        Coordination {
            role: Some(ThreadRole::Coordinator),
            ..Default::default()
        },
    );
    ws.rename_thread("space", "Release / launch").unwrap();
    let space = ws.thread("space").unwrap().unwrap();
    let delegated = make(
        &ws,
        "assigned",
        Some("other"),
        Coordination {
            coordinator_id: Some("space".into()),
            ..Default::default()
        },
    );
    let ordinary = make(&ws, "ordinary", Some("project"), Coordination::default());
    let loose = make(&ws, "loose", None, Coordination::default());
    assert_eq!(space.device_id, "device-a");
    assert_eq!(delegated.device_id, "device-b");
    assert_eq!(
        drive::folder(&ws, &space),
        "Projects/Comet/spaces/Release - launch"
    );
    assert_eq!(
        drive::folder(&ws, &delegated),
        "Projects/Comet/spaces/Release - launch/threads"
    );
    assert_eq!(drive::folder(&ws, &ordinary), "Projects/Comet/threads");
    assert_eq!(drive::folder(&ws, &loose), "Threads");
}

#[tokio::test]
async fn drive_replays_offline_save_and_keeps_conflicts_local() {
    let dir = tempfile::tempdir().unwrap();
    let (edge, server) = edge().await;
    let ws = workspace(dir.path(), Some(edge));
    make(&ws, "owner", None, Coordination::default());
    let uploads = Uploads::new(dir.path());
    let files = Artifacts::new(uploads.dir());
    server.lock().unwrap().reject = Some(503);
    let a = files.save(&ws, "owner", None, "My plan", "v1").unwrap();
    let publish = files.publish(&ws, &uploads, "owner", &a.id).await;
    assert_eq!(publish["status"], "pending", "{publish}");
    let old = ws.thread("owner").unwrap().unwrap().artifacts;
    let files = Artifacts::new(uploads.dir());
    assert_eq!(
        files
            .read_synced(&ws, &uploads, "owner", &a.id)
            .await
            .unwrap()
            .text,
        "v1"
    );
    server.lock().unwrap().reject = None;
    Artifacts::start_sync(&ws, uploads.clone());
    timeout(Duration::from_secs(5), async {
        while ws.artifact_drive_id("owner", &a.id).is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(ws.thread("owner").unwrap().unwrap().artifacts, old);
    let synced = files.publish(&ws, &uploads, "owner", &a.id).await;
    assert_eq!(synced["url"], "pacific://open/drive/stable");
    {
        let mut mock = server.lock().unwrap();
        assert_eq!(mock.calls.len(), 2);
        assert_eq!(mock.calls[0], mock.calls[1]);
        let (action, write) = &mock.calls[1];
        assert_eq!(action, "write");
        assert_eq!(write["threadId"], "owner");
        assert_eq!(write["artifactId"], a.id);
        assert!(write["requestId"].is_string() && write.get("rev").is_none());
        mock.reject = Some(409);
    }
    files
        .save(&ws, "owner", Some(&a.id), "New title", "v2")
        .unwrap();
    let conflict = files.publish(&ws, &uploads, "owner", &a.id).await;
    assert_eq!(conflict["httpStatus"], 409);
    assert_eq!(
        files
            .read_synced(&ws, &uploads, "owner", &a.id)
            .await
            .unwrap()
            .text,
        "v2"
    );
    assert_eq!(files.publish(&ws, &uploads, "owner", &a.id).await, conflict);
    {
        let mut mock = server.lock().unwrap();
        assert_eq!(mock.calls.len(), 3);
        assert_eq!(mock.calls[2].1["rev"], "r1");
        assert_eq!(mock.calls[2].1["path"], mock.calls[0].1["path"]);
        mock.reject = None;
    }
    let read = files
        .read_synced(&ws, &uploads, "owner", &a.id)
        .await
        .unwrap();
    assert_eq!(read.drive.unwrap()["httpStatus"], 409);
    files
        .save_revision(&ws, "owner", Some(&a.id), "Merged", "v3", Some(json!("r2")))
        .unwrap();
    let saved = files.publish(&ws, &uploads, "owner", &a.id).await;
    assert_eq!(saved["status"], "synced");
    assert_eq!(server.lock().unwrap().calls.last().unwrap().1["rev"], "r2");
}

#[tokio::test]
async fn drive_legacy_import_is_idempotent_and_uses_only_granted_roots() {
    let dir = tempfile::tempdir().unwrap();
    let (edge, server) = edge().await;
    let ws = workspace(dir.path(), Some(edge));
    make(&ws, "owner", None, Coordination::default());
    let legacy = dir.path().join("legacy");
    let path = Artifacts::new(&legacy).file("owner", "doc").unwrap();
    atomic(&path, b"old Markdown").unwrap();
    let doc = ThreadArtifact {
        id: "doc".into(),
        title: "Legacy".into(),
        at: Utc::now(),
    };
    ws.put_thread_artifact("owner", &doc).unwrap();
    let uploads = Uploads::new(dir.path());
    let files = Artifacts::new(uploads.dir());
    files.sync_one(&ws, &uploads, "owner", "doc").await.unwrap();
    assert!(server.lock().unwrap().calls.is_empty());
    uploads.add_read_only_root(&legacy);
    for _ in 0..2 {
        let reopened = Artifacts::new(uploads.dir());
        reopened
            .sync_one(&ws, &uploads, "owner", "doc")
            .await
            .unwrap();
    }
    let mock = server.lock().unwrap();
    assert_eq!(mock.calls.len(), 1);
    assert_eq!(mock.calls[0].1["text"], "old Markdown");
    assert_eq!(std::fs::read_to_string(path).unwrap(), "old Markdown");
    assert_eq!(
        files.read(&ws, "owner", "doc").unwrap().text,
        "old Markdown"
    );
}

#[tokio::test]
async fn drive_rpc_reads_a_moved_file_without_the_original_machine() {
    let dir = tempfile::tempdir().unwrap();
    let (edge, server) = edge().await;
    let core = EngineCore::assemble_with_identity(
        dir.path(),
        Arc::new(HarnessRegistry::new()),
        HarnessId::Mock,
        Some(edge),
        "org-a",
        "user-a",
    )
    .unwrap();
    let ws = &core.workspace;
    let other_dir = tempfile::tempdir().unwrap();
    let other = workspace(other_dir.path(), None);
    let registry = pacific_sync::registry::mock_server::MockRegistryServer::start().await;
    other.connect_registry_url(&registry.url());
    ws.connect_registry_url(&registry.url());
    make(&other, "owner", None, Coordination::default());
    other
        .put_thread_artifact(
            "owner",
            &ThreadArtifact {
                id: "doc".into(),
                title: "Original".into(),
                at: Utc::now(),
            },
        )
        .unwrap();
    other.link_artifact("owner", "doc", "stable").unwrap();
    timeout(Duration::from_secs(10), async {
        while ws.artifact_drive_id("owner", "doc").as_deref() != Some("stable") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Drive link syncs across devices");
    other.disconnect_edge();
    drop(other);
    let rpc = core.rpc_service();
    let params = json!({"chatId":"owner","id":"doc","targetDeviceId":"device-a"});
    let RpcReply::Value(read) = rpc
        .handle(methods::READ_ARTIFACT, params.clone())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(read["text"], "from Drive");
    assert_eq!(read["title"], "Original");
    assert_eq!(
        server.lock().unwrap().calls[0],
        ("read".into(), json!({"id":"stable"}))
    );
    server.lock().unwrap().reject = Some(503);
    let RpcReply::Value(cached) = rpc.handle(methods::READ_ARTIFACT, params).await.unwrap() else {
        panic!()
    };
    assert_eq!(read["text"], cached["text"]);
    assert_eq!(cached["drive"]["status"], "cached");
    let agent = pacific_rpc::agent_service(rpc, "owner".into());
    for bad in [
        json!({"chatId":"other","action":"list","body":{}}),
        json!({"chatId":"owner","action":"../secret","body":{}}),
        json!({"chatId":"owner","action":"delete","body":{"path":"/private"}}),
        json!({"chatId":"owner","action":"read","body":{"path":"a/../b"}}),
        json!({"chatId":"owner","action":"write","body":{"threadId":"other","text":"x","path":"x"}}),
    ] {
        assert!(agent.handle(methods::DRIVE_CALL, bad).await.is_err());
    }
    let params = json!({"chatId":"owner","action":"write","body":{"name":"file.txt","text":"hello","rev":"old"}});
    server.lock().unwrap().reject = Some(409);
    let err = agent
        .handle(methods::DRIVE_CALL, params)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("409"), "{err}");
    let calls = server.lock().unwrap().calls.clone();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls[2].1,
        json!({"threadId":"owner","path":"Threads/file.txt","text":"hello","rev":"old"})
    );
    server.lock().unwrap().reject = None;
    let RpcReply::Value(saved) = agent
        .handle(
            methods::SAVE_ARTIFACT,
            json!({"chatId":"owner","title":"Report","text":"# Test"}),
        )
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(saved["drive"]["url"], "pacific://open/drive/stable");
    assert_eq!(saved["title"], "Report");
    let mut wrong = crate::AuthConfig::new("http://localhost", dir.path());
    wrong.dev_user_id = "user-b".into();
    ws.drive().attach_auth(crate::Auth::new(wrong));
    let denied = agent
        .handle(
            methods::DRIVE_CALL,
            json!({"chatId":"owner","action":"list","body":{"path":""}}),
        )
        .await
        .err()
        .unwrap();
    assert!(denied.to_string().contains("workspace session changed"));
    core.sessions.shutdown().await;
}

#[tokio::test]
async fn drive_uses_runner_bearer_and_bounds_the_serialized_request() {
    let dir = tempfile::tempdir().unwrap();
    let (edge, server) = edge().await;
    let runner =
        crate::runner::RunnerIdentity::generate_for_test("org-a", "user-a", "device-a", &edge.url);
    let auth = crate::Auth::new_runner(
        crate::AuthConfig::new(&edge.url, dir.path()),
        Arc::new(runner),
    );
    let ws = workspace(
        dir.path(),
        Some(EdgeConfig::new(&edge.url, Arc::new(auth.clone()))),
    );
    ws.drive().attach_auth(auth);
    let mut body = json!({"path":"bytes.bin","base64":""});
    let max = 8 * 1024 * 1024;
    let room = max - serde_json::to_vec(&body).unwrap().len();
    body["base64"] = json!("A".repeat(room));
    ws.drive().post(&ws, "write", &body).await.unwrap();
    body["mime"] = json!("application/octet-stream");
    assert!(matches!(
        ws.drive().post(&ws, "write", &body).await,
        Err(Error::Http(413, _))
    ));
    let mock = server.lock().unwrap();
    assert_eq!(
        mock.calls
            .iter()
            .map(|(action, _)| action.as_str())
            .collect::<Vec<_>>(),
        ["token", "write"]
    );
    assert_eq!(serde_json::to_vec(&mock.calls[1].1).unwrap().len(), max);
}
