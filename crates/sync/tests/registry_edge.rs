use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use pacific_doc::RegistryDoc;
use pacific_proto::{Thread, Session, SessionStatus};
use pacific_sync::RegistryClient;

fn ts(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or(DateTime::UNIX_EPOCH)
}

fn thread(id: &str, device_id: &str) -> Thread {
    Thread {
        id: id.into(),
        device_id: device_id.into(),
        title: Some("live thread".into()),
        archived: false,
        cwd: Some("/tmp".into()),
        branch: None,
        checkout_id: None,
        source_context: None,
        config: None,
        last_message_preview: None,
        last_message_at: None,
        created_at: ts(2_000),
        harness_session_id: None,
        harness_session_cwd: None,
        harness_session_harness: None,
        parent_thread_id: None,
        child_kind: None,
        space_id: None,
        last_seen_at: None,
        room_gen: None,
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
    }
}

async fn wait_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("condition not reached in time");
}

fn edge_url(org: &str, user: &str) -> String {
    let base = std::env::var("PACIFIC_EDGE_WS")
        .expect("set PACIFIC_EDGE_WS to the edge origin, e.g. ws://127.0.0.1:27640");
    format!("{base}/registry/{org}/ws?token={user}@{org}&device=it")
}

#[tokio::test]
#[ignore = "requires a live edge: set PACIFIC_EDGE_WS (e.g. ws://127.0.0.1:27640)"]
async fn two_rust_clients_converge_through_a_real_registry_do() {
    let org = format!("org{}", uuid::Uuid::new_v4().simple());
    let url = edge_url(&org, "alice");

    let doc_a = Arc::new(Mutex::new(RegistryDoc::new("dev-live-a")));
    let doc_b = Arc::new(Mutex::new(RegistryDoc::new("dev-live-b")));

    {
        let mut doc = doc_a.lock().unwrap();
        doc.upsert_thread(&thread("thread-live", "dev-live-a")).unwrap();
        doc.upsert_session(&Session {
            last_completed_turn: None,
            last_turn_outcome: None,
            terminal_activity: None,
            running_subagents: 0,
            background_tasks: Vec::new(),
            thread_id: "thread-live".into(),
            device_id: "dev-live-a".into(),
            status: SessionStatus::Working,
            started_at: Some(ts(3_000)),
            updated_at: ts(3_500),
            waiting: None,
            blocked_on_wait: false,
        })
        .unwrap();
    }
    let client_a = RegistryClient::connect(&url, doc_a.clone(), "dev-live-a")
        .await
        .expect("a connects to the real DO");
    client_a.nudge();
    wait_until(|| doc_a.lock().unwrap().pending_len() == 0).await;

    let client_b = RegistryClient::connect(&url, doc_b.clone(), "dev-live-b")
        .await
        .expect("b connects to the real DO");
    wait_until(|| {
        let doc = doc_b.lock().unwrap();
        doc.read_threads().unwrap().len() == 1 && doc.read_sessions().unwrap().len() == 1
    })
    .await;

    {
        let mut doc = doc_b.lock().unwrap();
        assert!(doc.rename_thread("thread-live", "renamed via DO").unwrap());
    }
    client_b.nudge();
    wait_until(|| {
        doc_a
            .lock()
            .unwrap()
            .thread("thread-live")
            .unwrap()
            .is_some_and(|c| c.title.as_deref() == Some("renamed via DO"))
    })
    .await;

    {
        doc_a
            .lock()
            .unwrap()
            .rename_thread("thread-live", "A wins?")
            .unwrap();
        doc_b
            .lock()
            .unwrap()
            .rename_thread("thread-live", "B wins?")
            .unwrap();
    }
    client_a.nudge();
    client_b.nudge();
    wait_until(|| {
        doc_a.lock().unwrap().pending_len() == 0 && doc_b.lock().unwrap().pending_len() == 0
    })
    .await;
    wait_until(|| {
        let a = doc_a
            .lock()
            .unwrap()
            .thread("thread-live")
            .unwrap()
            .unwrap()
            .title;
        let b = doc_b
            .lock()
            .unwrap()
            .thread("thread-live")
            .unwrap()
            .unwrap()
            .title;
        a == b
    })
    .await;

    client_a.set_presence(987_654);
    wait_until(|| client_b.presence().get("dev-live-a") == Some(&987_654)).await;

    client_a.probe();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stats = client_a.stats();
    assert!(stats.connected);
    assert_eq!(stats.disconnects, 0);

    client_a.shutdown().await;
    client_b.shutdown().await;
}

#[tokio::test]
#[ignore = "requires a live edge: set PACIFIC_EDGE_WS (e.g. ws://127.0.0.1:27640)"]
async fn cursor_delta_and_churn_stay_bounded_on_a_real_do() {
    let org = format!("org{}", uuid::Uuid::new_v4().simple());
    let url = edge_url(&org, "alice");

    let doc = Arc::new(Mutex::new(RegistryDoc::new("dev-churn")));
    {
        let mut d = doc.lock().unwrap();
        d.upsert_thread(&thread("thread-churn", "dev-churn")).unwrap();
    }
    let client = RegistryClient::connect(&url, doc.clone(), "dev-churn")
        .await
        .expect("connects");
    client.nudge();
    wait_until(|| doc.lock().unwrap().pending_len() == 0).await;

    for i in 0..500i64 {
        {
            let mut d = doc.lock().unwrap();
            d.upsert_session(&Session {
                last_completed_turn: None,
                last_turn_outcome: None,
                terminal_activity: None,
                running_subagents: 0,
                background_tasks: Vec::new(),
                thread_id: "thread-churn".into(),
                device_id: "dev-churn".into(),
                status: if i % 2 == 0 {
                    SessionStatus::Working
                } else {
                    SessionStatus::Idle
                },
                started_at: Some(ts(i)),
                updated_at: ts(i + 1),
                waiting: None,
                blocked_on_wait: false,
            })
            .unwrap();
        }
        if i % 50 == 0 {
            client.nudge();
            wait_until(|| doc.lock().unwrap().pending_len() == 0).await;
        }
    }
    client.nudge();
    wait_until(|| doc.lock().unwrap().pending_len() == 0).await;
    let cursor = doc.lock().unwrap().cursor();
    client.shutdown().await;

    let doc_b = Arc::new(Mutex::new(RegistryDoc::new("dev-churn-b")));
    let client_b = RegistryClient::connect(&url, doc_b.clone(), "dev-churn-b")
        .await
        .expect("b connects");
    wait_until(|| {
        let d = doc_b.lock().unwrap();
        d.read_threads().unwrap().len() == 1 && d.read_sessions().unwrap().len() == 1
    })
    .await;
    assert!(doc_b.lock().unwrap().cursor() >= cursor);
    client_b.shutdown().await;
}
