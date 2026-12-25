use std::sync::Arc;
use std::time::Duration;

use pacific_doc::{MessagePart, MessageRole, MessageStatus, SessionDoc, SessionMessageEntry};
use pacific_engine::{EngineCore, HarnessRegistry};
use pacific_proto::HarnessId;

const THREAD: &str = "thread-salvage";

fn assemble(dir: &std::path::Path) -> EngineCore {
    EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
        .expect("engine core assembles")
}

fn entry(
    id: &str,
    role: MessageRole,
    text: &str,
    status: Option<MessageStatus>,
) -> SessionMessageEntry {
    SessionMessageEntry {
        id: id.into(),
        role,
        parts: vec![MessagePart::Text {
            id: "t0".into(),
            text: text.into(),
        }],
        created_at: 1_700_000_000_000,
        device_id: "lost-device".into(),
        status,
        continuation_of: None,
        duration_ms: None,
        reactions: Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn blank_journaled_thread_recovers_entries_from_fat_rollback() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data");

    {
        let core = assemble(&dir);
        let client = pacific_rpc::memory_client(core.rpc_service());
        client
            .call(
                pacific_rpc::methods::MUTATE,
                serde_json::json!({
                    "op": "createChat",
                    "chatId": THREAD,
                    "deviceId": core.device_id,
                }),
            )
            .await
            .expect("createChat");
        core.shutdown().await;
    }

    let org_dir = dir.join("orgs").join("dev-org").join("dev-user");
    let journals = org_dir.join("journals");
    std::fs::create_dir_all(&journals).unwrap();
    std::fs::write(
        journals.join(format!("{THREAD}.jsonl")),
        "{\"seq\":1,\"event\":{\"type\":\"sessionStarted\"}}\n",
    )
    .unwrap();
    let fat = SessionDoc::init(THREAD).unwrap();
    fat.push_message(&entry(
        "u-1",
        MessageRole::User,
        "the codeword is PINEAPPLE",
        None,
    ))
    .unwrap();
    fat.push_message(&entry(
        "a-1",
        MessageRole::Assistant,
        "acknowledged: PINEAPPLE",
        Some(MessageStatus::Complete),
    ))
    .unwrap();
    let fat_bytes = fat.export_snapshot().unwrap();
    {
        let store = pacific_sync::DocsStore::open(&org_dir).unwrap();
        store
            .save_snapshot(&format!("{THREAD}.pre-chat2"), &fat_bytes)
            .unwrap();
    }

    let core = assemble(&dir);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let entries = loop {
        let entries = core
            .doc_host
            .open(THREAD)
            .ok()
            .and_then(|h| h.doc().read_entries().ok())
            .unwrap_or_default();
        if entries.len() == 2 {
            break entries;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "salvage never refilled the transcript: {entries:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(entries[0].id, "u-1");
    assert_eq!(entries[0].role, MessageRole::User);
    assert_eq!(entries[1].id, "a-1");
    assert_eq!(entries[1].status, Some(MessageStatus::Complete));

    core.shutdown().await;
    drop(core);
    let core = assemble(&dir);
    tokio::time::sleep(Duration::from_secs(7)).await;
    let after = core
        .doc_host
        .open(THREAD)
        .ok()
        .and_then(|h| h.doc().read_entries().ok())
        .unwrap_or_default();
    assert_eq!(
        after.len(),
        2,
        "salvage duplicated entries on reboot: {after:?}"
    );
    core.shutdown().await;
}
