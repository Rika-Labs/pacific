use std::sync::Arc;

use pacific_engine::{EdgeConfig, EngineCore, HarnessId, default_registry};
use pacific_rpc::{memory_client, methods};

#[path = "support/scripted_edge.rs"]
mod edge;

#[tokio::test]
async fn a_cloud_machine_starts_delegates_of_its_own_thread() {
    pacific_engine::runner::set_session(Some(pacific_engine::runner::CloudSession {
        account: "cloud-acct".into(),
        thread_id: "main".into(),
        repo: Some("acme/app".into()),
        path: Some("/home/user/app".into()),
        branch: None,
        snapshot_sha: None,
        handoff_epoch: None,
    }));
    let (edge_url, seen) = edge::scripted_edge(|request, raw| {
        if request.starts_with("POST ") && request.ends_with("/sessions") {
            let body: serde_json::Value = serde_json::from_str(raw).unwrap();
            let session = serde_json::json!({
                "chatId": body["chatId"], "deviceId": "cloud-child", "spaceId": "sp-app",
                "repo": "acme/app", "path": "/home/user/app",
                "state": "provisioning", "createdAt": 1
            });
            return (200, session.to_string());
        }
        (404, r#"{"error":"not_found","message":"no route"}"#.into())
    }).await;
    let dir = tempfile::tempdir().unwrap();
    // Bootstrap writes the enrolled device id before the engine loads the registry.
    std::fs::write(dir.path().join("device-id"), "cloud-main").unwrap();
    let core = EngineCore::assemble(
        dir.path(),
        Arc::new(default_registry()),
        HarnessId::Mock,
        Some(EdgeConfig::with_static_token(edge_url, "dev-user")),
    )
    .unwrap();
    let client = memory_client(core.rpc_service());
    for (id, device) in [("main", "cloud-main"), ("someone-else", "cloud-other")] {
        core.workspace
            .create_thread_hosted(id, None, Some(device), Some(device), None, None, None, None)
            .unwrap();
    }

    let workspace = core.workspace.clone();
    let landed = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        workspace
            .create_thread_hosted(
                "child",
                None,
                Some("cloud-child"),
                Some("cloud-child"),
                None,
                Some("/home/user/app".into()),
                Some("main".into()),
                Some(pacific_proto::ChildKind::Subagent),
            )
            .unwrap();
    });
    let created: serde_json::Value = client
        .call_as(
            methods::MUTATE,
            serde_json::json!({
                "op": "createChat", "chatId": "child", "parentChatId": "main",
                "childKind": "subagent", "cloud": true,
                "config": { "harness": "codex", "sandbox": "workspace-write" },
            }),
        )
        .await
        .unwrap();
    landed.await.unwrap();
    assert_eq!(created["deviceId"], "cloud-child");
    assert_eq!(created["cwd"], "/home/user/app");
    let child = core.workspace.thread("child").unwrap().unwrap();
    assert_eq!(child.device_id, "cloud-child");
    assert_eq!(child.parent_thread_id.as_deref(), Some("main"));
    assert_eq!(child.child_kind, Some(pacific_proto::ChildKind::Subagent));

    let (request, body) = seen
        .lock()
        .unwrap()
        .iter()
        .find(|(r, _)| r.starts_with("POST ") && r.ends_with("/sessions"))
        .cloned()
        .unwrap();
    assert!(request.contains("/cloud/"), "{request}");
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["chatId"], "child");
    assert_eq!(body["parentChatId"], "main");
    assert_eq!(body["childKind"], "subagent");
    assert_eq!(body["config"]["harness"], "codex");
    assert!(
        body.get("repo").is_none() && body.get("spaceId").is_none(),
        "{body}"
    );

    let refused = client
        .call_as::<serde_json::Value>(
            methods::MUTATE,
            serde_json::json!({
                "op": "createChat", "chatId": "stray", "parentChatId": "someone-else", "cloud": true,
            }),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("only delegate its own thread"), "{refused}");
    assert!(!seen.lock().unwrap().iter().any(|(_, body)| body.contains("stray")));
    core.shutdown().await;
}
