use std::sync::Arc;
use std::time::{Duration, Instant};

use pacific_client::events::NullListener;
use pacific_client::{
    ThreadIndicator, Client, ClientConfig, Credentials, DemoFixture, DemoOptions, MessageRole,
    MessageStatus, SendOutcome, SendRequest, StreamSpeed, TranscriptScale,
};

fn demo(options: DemoOptions) -> (Client, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ClientConfig::new("https://edge.invalid", dir.path());
    config.device_id = "ios-test".into();
    config.device_name = "Test iPhone".into();
    let client = Client::new(config, Credentials::Demo(options), Arc::new(NullListener)).unwrap();
    (client, dir)
}

fn fast() -> DemoOptions {
    DemoOptions {
        stream_speed: StreamSpeed::Fast,
        ..Default::default()
    }
}

fn wait_for(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn ids(rows: &[Arc<pacific_client::SessionRow>]) -> Vec<&str> {
    rows.iter().map(|r| r.id.as_str()).collect()
}

#[test]
fn front_page_mirrors_the_desktop_sidebar() {
    let (client, _dir) = demo(fast());
    let ws = client.workspace();
    assert!(ws.synced && ws.pins_ready);
    assert_eq!(ids(&ws.front.spaces), ["space-lead-pacific", "space-lead-edge"]);
    assert_eq!(ids(&ws.front.pinned), ["thread-veil", "thread-picker"]);
    let sections: Vec<(&str, Vec<&str>)> = ws
        .front
        .sections
        .iter()
        .map(|s| (s.name.as_str(), ids(&s.sessions)))
        .collect();
    assert_eq!(
        sections,
        [
            ("P0", vec!["thread-tabs", "thread-errored"]),
            ("Mobile", vec!["thread-ios-scroll", "thread-ios-keyboard"]),
        ]
    );
    assert_eq!(
        ids(&ws.front.recent),
        [
            "thread-visuals",
            "thread-release",
            "thread-cjk",
            "thread-home",
            "thread-deploy",
            "thread-blog"
        ]
    );
    assert_eq!(ids(&ws.archived), ["thread-oklch", "thread-presence"]);
    assert_eq!(
        ids(ws.children("thread-veil")),
        ["thread-side-easing", "thread-side"]
    );

    let veil = ws.session("thread-veil").unwrap();
    assert_eq!(veil.indicator, ThreadIndicator::Working);
    assert!(veil.working_since_ms.is_some());
    assert!(veil.pinned);
    assert_eq!(veil.project.as_ref().unwrap().name, "pacific");
    assert_eq!(veil.device_name.as_deref(), Some("MacBook Pro"));
    assert!(veil.device_online);
    assert_eq!(veil.model_label.as_deref(), Some("Fable 5"));
    assert_eq!(veil.branch.as_deref(), Some("veil-fade"));
    assert_eq!(veil.time_label, "now");
    assert_eq!(
        ws.session("thread-picker").unwrap().indicator,
        ThreadIndicator::AwaitingInput
    );
    assert_eq!(
        ws.session("thread-errored").unwrap().indicator,
        ThreadIndicator::Errored
    );
    assert_eq!(
        ws.session("thread-tabs").unwrap().section_id.as_deref(),
        Some("section-p0")
    );

    let prs = &ws.pull_requests;
    assert_eq!(ids(&prs.open), ["thread-veil", "thread-ios-scroll"]);
    assert_eq!(ids(&prs.merged), ["thread-picker"]);
    assert_eq!(ids(&prs.closed), ["thread-tabs"]);

    let pacific = ws.project("space-pacific").unwrap();
    assert_eq!(pacific.indicator, ThreadIndicator::AwaitingInput);
    assert!(pacific.unseen_count >= 2);
    let clone = ws.project("space-pacific-vps").unwrap();
    assert_eq!(clone.group_key, pacific.group_key);
    assert_eq!(clone.group_name, "pacific");
    assert_eq!(clone.color_index, pacific.color_index);
    let cjk = ws.session("thread-cjk").unwrap();
    assert_eq!(cjk.project.as_ref().unwrap().color_index, pacific.color_index);
    assert_ne!(ws.project("space-edge").unwrap().group_key, pacific.group_key);
    assert_eq!(ids(&ws.projectless), ["thread-visuals", "thread-home"]);
    assert!(ws.devices.iter().any(|d| d.is_self && d.id == "ios-test"));
    assert!(!ws.device("dev-studio").unwrap().online);

    let hits = client.search("scroll", 5);
    assert_eq!(hits[0].session.id, "thread-ios-scroll");
}

#[test]
fn sidebar_writes_reorder_the_front_page() {
    let (client, _dir) = demo(fast());
    client.pin_session("thread-home").unwrap();
    assert_eq!(
        ids(&client.workspace().front.pinned),
        ["thread-veil", "thread-picker", "thread-home"]
    );
    client
        .move_pin("thread-home", None, Some("thread-veil".into()))
        .unwrap();
    assert_eq!(
        ids(&client.workspace().front.pinned),
        ["thread-home", "thread-veil", "thread-picker"]
    );
    client.unpin_session("thread-veil").unwrap();
    let section = client.create_section("Later").unwrap();
    client
        .assign_section("thread-deploy", Some(section.clone()))
        .unwrap();
    let ws = client.workspace();
    let later = ws.front.sections.iter().find(|s| s.id == section).unwrap();
    assert_eq!(ids(&later.sessions), ["thread-deploy"]);
    assert!(!ids(&ws.front.recent).contains(&"thread-deploy"));
    let members = |client: &Client| {
        let ws = client.workspace();
        ids(&ws
            .front
            .sections
            .iter()
            .find(|s| s.id == section)
            .unwrap()
            .sessions)
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>()
    };
    client
        .place_session(
            "thread-home",
            Some(section.clone()),
            None,
            Some("thread-deploy".into()),
        )
        .unwrap();
    assert_eq!(members(&client), ["thread-home", "thread-deploy"]);
    assert!(!ids(&client.workspace().front.pinned).contains(&"thread-home"));
    client
        .place_session(
            "thread-home",
            Some(section.clone()),
            Some("thread-deploy".into()),
            None,
        )
        .unwrap();
    assert_eq!(members(&client), ["thread-deploy", "thread-home"]);
    client
        .pin_session_at("thread-home", None, Some("thread-picker".into()))
        .unwrap();
    assert_eq!(
        ids(&client.workspace().front.pinned),
        ["thread-home", "thread-picker"]
    );
    assert_eq!(members(&client), ["thread-deploy"]);
    client.set_section_collapsed(&section, true).unwrap();
    client.rename_section(&section, "Someday").unwrap();
    let ws = client.workspace();
    let later = ws.front.sections.iter().find(|s| s.id == section).unwrap();
    assert!(later.collapsed);
    assert_eq!(later.name, "Someday");
    client.delete_section(&section).unwrap();
    assert!(ids(&client.workspace().front.recent).contains(&"thread-deploy"));

    client.archive_session("thread-cjk").unwrap();
    assert!(ids(&client.workspace().archived).contains(&"thread-cjk"));
    client.unarchive_session("thread-cjk").unwrap();
    client.rename_session("thread-cjk", "Renamed").unwrap();
    assert_eq!(
        client.workspace().session("thread-cjk").unwrap().title,
        "Renamed"
    );
    assert!(client.workspace().session("thread-tabs").unwrap().unseen);
    client.mark_seen("thread-tabs");
    assert!(!client.workspace().session("thread-tabs").unwrap().unseen);
    client.delete_session("thread-blog").unwrap();
    assert!(client.workspace().session("thread-blog").is_none());
}

#[test]
fn send_streams_a_reply_and_adopts_the_echo() {
    let (client, _dir) = demo(fast());
    let session = client.open_session("thread-home").unwrap();
    session.set_view_attached(true);
    let before = session.snapshot();
    assert!(before.hydrated);
    assert_eq!(before.transcript_len, 2);
    let first_message = before.entries[0].message.clone();

    let outcome = session
        .send(SendRequest::text("Explain the pipeline"))
        .unwrap();
    let SendOutcome::Started { message_id } = outcome else {
        panic!("idle thread starts a turn: {outcome:?}");
    };
    let echo = session.snapshot();
    assert_eq!(echo.pending.len(), 1);
    assert_eq!(echo.pending[0].message_id, message_id);
    assert!(echo.entry(&message_id).unwrap().echo.is_some());
    assert!(
        !echo.working,
        "a pending send is not confirmed host activity"
    );

    let (tx, rx) = std::sync::mpsc::channel();
    let _watch = session.watch(move |snap| {
        let _ = tx.send(snap.revision);
    });
    assert!(
        rx.recv_timeout(Duration::from_secs(1)).is_ok(),
        "watch delivers the current snapshot"
    );
    wait_for("adoption", Duration::from_secs(5), || {
        session
            .snapshot()
            .entry(&message_id)
            .is_some_and(|e| e.echo.is_none())
    });
    wait_for("reply completes", Duration::from_secs(20), || {
        let snap = session.snapshot();
        let last = snap.transcript().last().unwrap();
        last.message.role == MessageRole::Assistant
            && last.message.status == Some(MessageStatus::Complete)
            && !snap.working
    });
    let after = session.snapshot();
    assert!(rx.try_iter().count() > 0, "watch follows the stream");
    assert!(after.pending.is_empty());
    assert_eq!(after.transcript_len, 4);
    assert!(Arc::ptr_eq(&after.entries[0].message, &first_message));
    let reply = after.transcript().last().unwrap();
    assert!(reply.message.parts.len() >= 4, "reasoning + text + tools");
    wait_for("row idle", Duration::from_secs(5), || {
        client.workspace().session("thread-home").unwrap().indicator == ThreadIndicator::Idle
    });
    let row = client.workspace().session("thread-home").unwrap().clone();
    assert_eq!(row.preview.as_deref(), Some("| Stage | Per token |"));
}

#[test]
fn a_space_keeps_queue_moves_relative_to_visible_prompts() {
    let (client, _dir) = demo(fast());
    client.set_network_online(false);
    let report = pacific_proto::agent_messages::agent_message("Lead", "a", "Internal");
    let session = client.open_session("space-lead-pacific").unwrap();
    let first = session.enqueue("First", vec![], true).unwrap();
    session.enqueue(&report, vec![], true).unwrap();
    session.enqueue("Second", vec![], true).unwrap();
    let visible = || session.composer().queue.iter().map(|q| q.text.clone()).collect::<Vec<_>>();
    assert_eq!(visible(), ["First", "Second"]);
    assert!(session.move_queued_by(&first, 1).unwrap());
    assert_eq!(visible(), ["Second", "First"]);
    let lead = client.open_session("space-lead-edge").unwrap();
    lead.send(SendRequest::text(report.clone())).unwrap();
    assert!(lead.snapshot().pending.is_empty());
    assert!(lead.composer().pending_sends.is_empty());
    assert!(lead.composer().send_state.is_none());
    let normal = client.open_session("thread-home").unwrap();
    normal.enqueue(&report, vec![], true).unwrap();
    assert_eq!(normal.composer().queue[0].text, report);
}

#[test]
fn sends_while_working_park_on_the_queue_and_drain() {
    let (client, _dir) = demo(fast());
    let session = client.open_session("thread-deploy").unwrap();
    session.send(SendRequest::text("first")).unwrap();
    wait_for("working", Duration::from_secs(5), || {
        session.composer().live.indicator == ThreadIndicator::Working && session.snapshot().streaming
    });
    let outcome = session.send(SendRequest::text("second")).unwrap();
    let SendOutcome::Queued { queue_id } = outcome else {
        panic!("busy thread queues: {outcome:?}");
    };
    assert_eq!(session.composer().queue.len(), 1);
    assert_eq!(session.composer().queue[0].id, queue_id);
    assert!(session.composer().queue[0].from_this_device);
    wait_for("queue drains into a turn", Duration::from_secs(30), || {
        session.composer().queue.is_empty() && session.snapshot().entry(&queue_id).is_some()
    });
    wait_for("idle", Duration::from_secs(30), || {
        !session.snapshot().working
    });
}

#[test]
fn questions_answer_through_respond_input() {
    let (client, _dir) = demo(fast());
    let session = client.open_session("thread-deploy").unwrap();
    session
        .send(SendRequest::text("please ?ask first"))
        .unwrap();
    wait_for("question", Duration::from_secs(10), || {
        session.composer().open_input.is_some()
    });
    wait_for("awaiting input", Duration::from_secs(5), || {
        client.workspace().session("thread-deploy").unwrap().indicator == ThreadIndicator::AwaitingInput
    });
    let input = session.composer().open_input.clone().unwrap();
    session
        .respond_input(
            &input.request_id,
            vec![pacific_proto_answer(&input.questions[0].id, "iOS only")],
        )
        .unwrap();
    wait_for("answered", Duration::from_secs(10), || {
        session.composer().open_input.is_none() && !session.snapshot().working
    });
    let last = session.snapshot().transcript().last().unwrap().clone();
    assert!(format!("{:?}", last.message.parts).contains("iOS only"));
}

fn pacific_proto_answer(question_id: &str, label: &str) -> pacific_client::UserInputAnswer {
    pacific_client::UserInputAnswer {
        question_id: question_id.into(),
        labels: vec![label.into()],
    }
}

#[test]
fn interrupt_aborts_the_live_turn() {
    let (client, _dir) = demo(DemoOptions {
        stream_speed: StreamSpeed::Realistic,
        ..Default::default()
    });
    let session = client.open_session("thread-deploy").unwrap();
    session.send(SendRequest::text("long one")).unwrap();
    wait_for("streaming", Duration::from_secs(5), || {
        session.snapshot().streaming
    });
    session.interrupt().unwrap();
    wait_for("aborted", Duration::from_secs(5), || {
        let snap = session.snapshot();
        snap.transcript().last().unwrap().message.status == Some(MessageStatus::Aborted)
            && !snap.working
    });
}

#[test]
fn opening_the_live_thread_finishes_its_stream() {
    let (client, _dir) = demo(fast());
    let session = client.open_session("thread-veil").unwrap();
    assert!(session.snapshot().streaming);
    wait_for("veil completes", Duration::from_secs(20), || {
        !session.snapshot().streaming && !session.snapshot().working
    });
}

#[test]
fn synthetic_transcripts_scale() {
    let (client, _dir) = demo(DemoOptions {
        transcript_scale: TranscriptScale::Huge,
        ..fast()
    });
    let session = client.open_session("thread-veil").unwrap();
    assert_eq!(session.snapshot().transcript_len, 1200);
}

#[test]
fn empty_fixtures() {
    let (client, _dir) = demo(DemoOptions {
        fixture: DemoFixture::NoProjects,
        ..fast()
    });
    let ws = client.workspace();
    assert!(ws.projects.is_empty() && ws.front.recent.is_empty());
    assert!(ws.devices.iter().any(|d| d.is_execution_host));
    let (client, _dir) = demo(DemoOptions {
        fixture: DemoFixture::IosOnly,
        ..fast()
    });
    assert!(client.workspace().execution_devices().is_empty());
}

#[test]
fn new_sessions_are_born_on_thread2() {
    let (client, _dir) = demo(fast());
    let id = client
        .create_session(pacific_client::NewSession {
            target: pacific_client::SessionTarget::Project {
                space_id: "space-edge".into(),
            },
            config: None,
            branch: None,
            cwd: None,
            title: None,
        })
        .unwrap();
    let row = client.workspace().session(&id).unwrap().clone();
    assert_eq!(row.room_gen, 2);
    assert_eq!(row.title, "New thread");
    assert_eq!(client.workspace().front.recent[0].id, id);
    let session = client.open_session(&id).unwrap();
    assert_eq!(session.snapshot().transcript_len, 0);
    session
        .send(SendRequest::text("Deploy the landing page"))
        .unwrap();
    wait_for(
        "titled from the first prompt",
        Duration::from_secs(5),
        || client.workspace().session(&id).unwrap().title == "Deploy the landing page",
    );
}

#[test]
fn warm_sessions_are_capped_and_preload_follows_the_front_page() {
    let (client, _dir) = demo(fast());
    client.preload_sessions();
    let open = client.open_session_ids();
    assert_eq!(open.len(), pacific_client::PRELOAD_CAP);
    for id in ["thread-veil", "thread-picker", "thread-tabs", "thread-errored"] {
        assert!(open.iter().any(|o| o == id), "{id} preloaded");
    }
    let attached = client.open_session("thread-home").unwrap();
    attached.set_view_attached(true);
    for id in [
        "thread-cjk",
        "thread-deploy",
        "thread-blog",
        "thread-ios-scroll",
        "thread-ios-keyboard",
    ] {
        client.open_session(id).unwrap();
        client.close_session(id);
    }
    let open = client.open_session_ids();
    assert!(open.len() <= pacific_client::WARM_SESSION_CAP + 2, "{open:?}");
    assert!(
        open.iter().any(|o| o == "thread-home"),
        "attached sessions stay"
    );
    assert!(
        open.iter().any(|o| o == "thread-veil"),
        "streaming sessions stay"
    );
}

#[test]
fn offline_sends_queue_durably_and_deliver_on_recovery() {
    let (client, _dir) = demo(fast());
    let session = client.open_session("thread-deploy").unwrap();
    client.set_network_online(false);
    wait_for("graced offline", Duration::from_secs(8), || {
        client.connectivity().state == pacific_client::ConnectivityState::Offline
    });
    let SendOutcome::Started { message_id } =
        session.send(SendRequest::text("while offline")).unwrap()
    else {
        panic!("idle thread starts a turn");
    };
    std::thread::sleep(Duration::from_millis(400));
    let composer = session.composer();
    assert_eq!(composer.send_state, Some(pacific_client::SendState::Queued));
    assert!(composer.delivery_degraded);
    assert_eq!(
        client
            .workspace()
            .session("thread-deploy")
            .unwrap()
            .send_state,
        Some(pacific_client::SendState::Queued)
    );
    assert!(
        session
            .snapshot()
            .entry(&message_id)
            .unwrap()
            .echo
            .is_some()
    );
    client.set_network_online(true);
    wait_for("delivered after recovery", Duration::from_secs(5), || {
        session
            .snapshot()
            .entry(&message_id)
            .is_some_and(|e| e.echo.is_none())
    });
    wait_for("send state clears", Duration::from_secs(5), || {
        session.composer().send_state.is_none()
    });
}

#[test]
fn idle_thread_send_completes_and_stops_working() {
    let (client, _dir) = demo(fast());
    let session = client.open_session("thread-deploy").unwrap();
    session.set_view_attached(true);
    assert!(!session.snapshot().working);
    session
        .send(SendRequest::text(
            "Summarize the launch post in three bullets.",
        ))
        .unwrap();
    wait_for("reply streams", Duration::from_secs(5), || {
        session.snapshot().streaming
    });
    wait_for(
        "turn completes, working clears",
        Duration::from_secs(15),
        || {
            let snap = session.snapshot();
            let composer = session.composer();
            !snap.working
                && !snap.streaming
                && !composer.live.turn_running
                && !composer.live.can_interrupt
                && snap.transcript().last().unwrap().message.status == Some(MessageStatus::Complete)
        },
    );
    wait_for("row idle", Duration::from_secs(5), || {
        client.workspace().session("thread-deploy").unwrap().indicator == ThreadIndicator::Idle
    });
}

#[test]
fn steering_while_busy_sends_a_steer_not_a_queue_row() {
    let (client, _dir) = demo(DemoOptions::default());
    let session = client.open_session("thread-home").unwrap();
    let host = session.composer().host.device_id.clone();
    pacific_client::runtime::shared().block_on(client.list_harnesses(&host));
    session.send(SendRequest::text("first")).unwrap();
    wait_for("turn running and steerable", Duration::from_secs(5), || {
        let composer = session.composer();
        composer.live.turn_running && composer.host.capabilities.mid_turn_steering == Some(true)
    });
    let outcome = session
        .send(SendRequest {
            busy: pacific_client::BusyPolicy::Steer,
            ..SendRequest::text("also this")
        })
        .unwrap();
    assert!(
        matches!(outcome, SendOutcome::Steered { .. }),
        "steer, not queue: {outcome:?}"
    );
    assert!(session.composer().queue.is_empty());
}

#[test]
fn queueing_while_busy_at_realistic_speed() {
    let (client, _dir) = demo(DemoOptions::default());
    let session = client.open_session("thread-home").unwrap();
    session.send(SendRequest::text("first")).unwrap();
    wait_for("turn running", Duration::from_secs(5), || {
        session.composer().live.turn_running
    });
    let SendOutcome::Queued { queue_id } = session.send(SendRequest::text("second")).unwrap()
    else {
        panic!("a running turn parks the send on the queue");
    };
    assert_eq!(session.composer().queue.len(), 1);
    wait_for("queued row delivered", Duration::from_secs(60), || {
        session.composer().queue.is_empty() && session.snapshot().entry(&queue_id).is_some()
    });
    wait_for("idle again", Duration::from_secs(60), || {
        !session.snapshot().working && !session.composer().live.turn_running
    });
}

#[test]
fn sends_to_an_offline_host_park_as_queued_not_working() {
    let (client, _dir) = demo(fast());
    let session = client.open_session("thread-blog").unwrap();
    assert!(!session.composer().host.online);
    let SendOutcome::Started { message_id } =
        session.send(SendRequest::text("Pick a tone ?ask")).unwrap()
    else {
        panic!("idle thread starts a turn");
    };
    std::thread::sleep(Duration::from_millis(400));
    let snap = session.snapshot();
    let composer = session.composer();
    assert_eq!(snap.pending[0].message_id, message_id);
    assert_eq!(snap.pending[0].state, pacific_client::SendState::Queued);
    assert!(!snap.working, "a parked send is not a running turn");
    assert!(!composer.live.turn_running && !composer.live.can_interrupt);
    assert!(composer.delivery_degraded);
    let row = client.workspace().session("thread-blog").unwrap().clone();
    assert_eq!(row.send_state, Some(pacific_client::SendState::Queued));
    assert_eq!(row.host_indicator, ThreadIndicator::Idle);
}

#[test]
fn provider_switch_needs_a_host_that_switches() {
    let (client, _dir) = demo(fast());
    let switched = |thread: &str| {
        let mut config = client
            .session_config(thread)
            .expect("demo threads have a config");
        use pacific_proto::HarnessId;
        config.harness = if config.harness == HarnessId::Codex {
            HarnessId::ClaudeCode
        } else {
            HarnessId::Codex
        };
        config.model = None;
        (client.set_session_config(thread, &config), config.harness)
    };
    let (result, harness) = switched("thread-veil");
    result.expect("a host that switches takes the change");
    assert_eq!(client.session_config("thread-veil").unwrap().harness, harness);
    let before = client.session_config("thread-blog").unwrap();
    let (result, _) = switched("thread-blog");
    let error = result.expect_err("an older host refuses").to_string();
    assert!(error.contains("newer Pacific"), "{error}");
    assert_eq!(client.session_config("thread-blog").unwrap(), before);
    let mut model = before.clone();
    model.model = Some("another-model".into());
    client.set_session_config("thread-blog", &model).unwrap();
}

#[test]
fn activity_sleep_wake_and_stop_waiting() {
    let (client, _dir) = demo(fast());
    let ws = client.workspace();
    let keyboard = ws.session("thread-ios-keyboard").unwrap();
    assert_eq!(keyboard.indicator, ThreadIndicator::Waiting);
    assert!(keyboard.waits_on_process);
    let blog = ws.session("thread-blog").unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let until = blog.sleep_until_ms.expect("the demo's sleeper");
    assert!(until > now && blog.woke_at_ms.is_none());
    let scroll = ws.session("thread-ios-scroll").unwrap();
    assert!(scroll.sleep_until_ms.is_none());
    assert!(scroll.woke_at_ms.is_some_and(|at| at < now), "its time came");
    assert!(ws.session("thread-deploy").unwrap().sleep_until_ms.is_none());
    assert!(!ws.session("thread-veil").unwrap().waits_on_process);

    let later = now + 3_600_000;
    client.sleep_session("thread-deploy", Some(later)).unwrap();
    let row = client.workspace().session("thread-deploy").unwrap().clone();
    assert_eq!(row.sleep_until_ms, Some(later));
    assert!(row.revision != ws.session("thread-deploy").unwrap().revision);
    client.sleep_session("thread-deploy", None).unwrap();
    let row = client.workspace().session("thread-deploy").unwrap().clone();
    assert!(row.sleep_until_ms.is_none() && row.woke_at_ms.is_none());
    assert!(client.sleep_session("no-such-thread", Some(later)).is_err());

    client.mark_seen("thread-ios-scroll");
    wait_for("woke settles once seen", Duration::from_secs(5), || {
        client.workspace().session("thread-ios-scroll").unwrap().woke_at_ms.is_none()
    });

    let stopped = pacific_client::runtime::shared().block_on(client.stop_waiting("thread-ios-keyboard")).unwrap();
    assert!(stopped);
    wait_for("the wait ends", Duration::from_secs(5), || {
        let row = client.workspace().session("thread-ios-keyboard").unwrap().clone();
        row.indicator != ThreadIndicator::Waiting && !row.waits_on_process
    });
    let again = pacific_client::runtime::shared().block_on(client.stop_waiting("thread-ios-keyboard")).unwrap();
    assert!(!again, "nothing left to stop");
}

#[test]
fn delegation_lists_its_children_as_subagents_and_answers_them_in_their_own_threads() {
    let (client, _dir) = demo(fast());
    let ws = client.workspace();
    let parent = ws.session("thread-release").unwrap().clone();
    assert!(parent.child_asks);
    assert_eq!(parent.indicator, ThreadIndicator::AwaitingInput);
    assert_eq!(parent.waiting_on.len(), 3, "{:?}", parent.waiting_on);
    assert!(parent.waiting_on[0].starts_with("Codex · "), "another device, named: {:?}", parent.waiting_on);
    assert!(parent.waiting_on.iter().any(|w| w.ends_with("Draft the release notes")));
    let children = ws.children("thread-release");
    assert_eq!(children.len(), 4);
    assert!(children.iter().all(|c| c.delegated));
    assert!(ws.children("thread-veil").iter().all(|c| !c.delegated));
    assert!(!ws.front.recent.iter().any(|r| r.id.starts_with("thread-release-")));

    let session = client.open_session("thread-release").unwrap();
    let subagents = session.subagents();
    let listed: Vec<(&str, bool)> = subagents
        .iter()
        .filter_map(|s| match &s.origin {
            pacific_client::SubagentOrigin::Delegated { thread_id, asks, .. } => Some((thread_id.as_str(), *asks)),
            pacific_client::SubagentOrigin::Native => None,
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("thread-release-audit", true),
            ("thread-release-notes", false),
            ("thread-release-branch", true),
            ("thread-release-bench", false),
        ]
    );
    assert!(matches!(&subagents[0].origin, pacific_client::SubagentOrigin::Delegated { device_name: Some(_), .. }));
    assert_eq!(subagents[3].state, pacific_client::SubagentState::Done);

    let child = client.open_session("thread-release-audit").unwrap();
    wait_for("the child's ask", Duration::from_secs(10), || child.composer().open_input.is_some());
    let input = child.composer().open_input.clone().unwrap();
    assert!(pacific_proto::is_approval(&input.questions));
    child
        .respond_input(&input.request_id, vec![pacific_proto_answer(&input.questions[0].id, "Yes")])
        .unwrap();
    wait_for("answered", Duration::from_secs(10), || child.composer().open_input.is_none());
    let child = client.open_session("thread-release-branch").unwrap();
    wait_for("the question", Duration::from_secs(10), || child.composer().open_input.is_some());
    let input = child.composer().open_input.clone().unwrap();
    assert!(!pacific_proto::is_approval(&input.questions));
    assert_eq!(input.questions[0].options, ["main", "release/0.3", "next"]);

    assert!(session.composer().live.can_interrupt);
}
