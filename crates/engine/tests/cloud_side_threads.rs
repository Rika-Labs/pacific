use std::sync::Arc;

use pacific_engine::{EngineCore, HarnessId, default_registry};
use pacific_rpc::{memory_client, methods};

#[tokio::test]
async fn an_explicit_local_target_overrides_cloud_but_unavailable_cloud_never_shares() {
    let dir = tempfile::tempdir().unwrap();
    let core =
        EngineCore::assemble(dir.path(), Arc::new(default_registry()), HarnessId::Mock, None)
            .unwrap();
    core.workspace
        .create_thread_hosted(
            "main",
            None,
            Some("cloud-main"),
            Some("cloud-main"),
            None,
            Some("/home/user/app".into()),
            None,
            None,
        )
        .unwrap();
    let client = memory_client(core.rpc_service());
    let created: serde_json::Value = client
        .call_as(
            methods::MUTATE,
            serde_json::json!({
                "op": "createChat", "chatId": "side", "parentChatId": "main",
                "deviceId": core.workspace.device_id(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(created["deviceId"], core.workspace.device_id());
    let side = core.workspace.thread("side").unwrap().unwrap();
    assert_eq!(side.device_id, core.workspace.device_id());
    let result: Result<serde_json::Value, _> = client.call_as(
        methods::MUTATE,
        serde_json::json!({"op":"createChat","chatId":"unavailable","parentChatId":"main"}),
    ).await;
    assert!(result.is_err());
    assert!(core.workspace.thread("unavailable").unwrap().is_none());
    assert_eq!(side.parent_thread_id.as_deref(), Some("main"));
}

#[tokio::test]
async fn deleting_a_cloud_thread_deletes_its_cloud_children() {
    let dir = tempfile::tempdir().unwrap();
    let core =
        EngineCore::assemble(dir.path(), Arc::new(default_registry()), HarnessId::Mock, None)
            .unwrap();
    let thread = |id: &str, host: &str, parent: Option<&str>| {
        core.workspace
            .create_thread_hosted(
                id,
                None,
                Some(host),
                Some(host),
                None,
                Some("/home/user/app".into()),
                parent.map(str::to_owned),
                None,
            )
            .unwrap();
    };
    thread("main", "cloud-main", None);
    thread("delegate", "cloud-delegate", Some("main"));
    thread("side", "cloud-main", Some("main"));
    thread("other", "cloud-other", None);
    let client = memory_client(core.rpc_service());
    let _: serde_json::Value = client
        .call_as(
            methods::MUTATE,
            serde_json::json!({ "op": "deleteChat", "chatId": "main" }),
        )
        .await
        .unwrap();
    for gone in ["main", "delegate", "side"] {
        assert!(core.workspace.thread(gone).unwrap().is_none(), "{gone} survived");
    }
    assert!(core.workspace.thread("other").unwrap().is_some(), "another main thread is untouched");
}
