use chrono::Utc;
use pacific_doc::RegistryDoc;
use pacific_proto::{
    ChangeRequestState, ChangeRequestSummary, Thread, ThreadConfig, CheckoutChangeRequestStatus,
    ChildKind, ConversationSourceContext, Device, HarnessId, ReasoningLevel, SandboxLevel, Session,
    SessionStatus, SessionWaiting, SidebarPinChange, SidebarSectionChange, Space, WaitingKind,
    WaitingOn,
};

use crate::client::ms;
use crate::config::DemoFixture;
use crate::rpc::capability;

pub(crate) const MAC: &str = "dev-mac";
pub(crate) const VPS: &str = "dev-vps";
pub(crate) const STUDIO: &str = "dev-studio";

pub(crate) struct DemoThread {
    pub id: &'static str,
    pub space: Option<&'static str>,
    pub device: &'static str,
    pub title: &'static str,
    pub preview: &'static str,
    pub harness: HarnessId,
    pub model: &'static str,
    pub reasoning: ReasoningLevel,
    pub branch: Option<&'static str>,
    pub pr: Option<(u64, ChangeRequestState, &'static str)>,
    pub status: Option<SessionStatus>,
    pub last_ago_ms: i64,
    pub created_ago_ms: i64,
    pub seen: bool,
    pub archived: bool,
    pub parent: Option<&'static str>,
    pub waiting_on: Option<&'static str>,
    pub sleep: Option<(i64, i64)>,
    pub delegated: bool,
    pub is_space: bool,
    pub goal: Option<&'static str>,
    pub coordinator: Option<&'static str>,
}

fn waiting_on_children(parent: &str, all: &[DemoThread], now: i64) -> Option<SessionWaiting> {
    let open: Vec<&DemoThread> = all
        .iter()
        .filter(|c| c.delegated && c.parent == Some(parent))
        .filter(|c| matches!(c.status, Some(SessionStatus::Working | SessionStatus::AwaitingInput)))
        .collect();
    let since = open.iter().map(|c| now - c.created_ago_ms).min()?;
    Some(SessionWaiting {
        since: ms(since),
        on: open
            .iter()
            .map(|c| WaitingOn {
                id: format!("task-{}", c.id),
                kind: WaitingKind::SubagentThread,
                label: c.title.into(),
                child_thread_id: Some(c.id.into()),
                device_id: Some(c.device.into()),
                harness: Some(c.harness),
                started_at: Some(ms(now - c.created_ago_ms)),
            })
            .collect(),
    })
}

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;

pub(crate) fn threads() -> Vec<DemoThread> {
    use ChangeRequestState::*;
    use HarnessId::*;
    use ReasoningLevel::*;
    let thread = |id, space, device, title, preview| DemoThread {
        id,
        space,
        device,
        title,
        preview,
        harness: ClaudeCode,
        model: "claude-fable-5",
        reasoning: XHigh,
        branch: None,
        pr: None,
        status: None,
        last_ago_ms: HOUR,
        created_ago_ms: DAY,
        seen: true,
        archived: false,
        parent: None,
        waiting_on: None,
        sleep: None,
        delegated: false,
        is_space: false,
        goal: None,
        coordinator: None,
    };
    vec![
        DemoThread {
            is_space: true,
            goal: Some("Coordinate mobile polish, transcript layout, and sync reliability."),
            last_ago_ms: 8 * MIN,
            created_ago_ms: 3 * DAY,
            ..thread(
                "space-lead-pacific",
                Some("space-pacific"),
                MAC,
                "Pacific Mobile",
                "Ready whenever you are — what should we focus on next?",
            )
        },
        DemoThread {
            is_space: true,
            goal: Some("Keep edge workers healthy and watch deploys."),
            harness: Codex,
            model: "gpt-5.6-terra",
            reasoning: High,
            last_ago_ms: 42 * MIN,
            created_ago_ms: 5 * DAY,
            ..thread(
                "space-lead-edge",
                Some("space-edge"),
                VPS,
                "Edge Ops",
                "All workers are healthy; no alerts since last deploy.",
            )
        },
        DemoThread {
            coordinator: Some("space-lead-pacific"),
            status: Some(SessionStatus::Working),
            last_ago_ms: 3 * MIN,
            created_ago_ms: 25 * MIN,
            ..thread(
                "thread-space-drawer",
                Some("space-pacific"),
                MAC,
                "Polish mobile drawer transitions",
                "Tuning spring damping and edge-swipe threshold.",
            )
        },
        DemoThread {
            branch: Some("veil-fade"),
            pr: Some((90, Open, "Stream pull request status on every client")),
            status: Some(SessionStatus::Working),
            last_ago_ms: 40_000,
            created_ago_ms: HOUR,
            ..thread(
                "thread-veil",
                Some("space-pacific"),
                MAC,
                "Streaming veil on transcript rows",
                "Opening the PR now. Running the checks first:",
            )
        },
        DemoThread {
            branch: Some("catalog-sync"),
            pr: Some((84, Merged, "Synchronize model catalogs")),
            status: Some(SessionStatus::AwaitingInput),
            last_ago_ms: 2 * MIN,
            created_ago_ms: 2 * HOUR,
            seen: false,
            model: "claude-opus-5",
            ..thread(
                "thread-picker",
                Some("space-pacific"),
                MAC,
                "Model picker catalog sync",
                "Before I wire the RPC, two decisions:",
            )
        },
        DemoThread {
            harness: Codex,
            model: "gpt-5.6-terra",
            reasoning: High,
            branch: Some("fix/tool-colors"),
            pr: Some((77, Closed, "Refine tool group colors")),
            last_ago_ms: 15 * MIN,
            seen: false,
            ..thread(
                "thread-tabs",
                Some("space-pacific"),
                MAC,
                "Tool group header colors",
                "Done — failed children stay quiet.",
            )
        },
        DemoThread {
            status: Some(SessionStatus::Errored),
            last_ago_ms: 33 * MIN,
            seen: false,
            ..thread(
                "thread-errored",
                Some("space-edge"),
                VPS,
                "Durable Object hibernation flush",
                "Harness exited with status 1: rate limited",
            )
        },
        DemoThread {
            last_ago_ms: DAY,
            created_ago_ms: 2 * DAY,
            ..thread(
                "thread-deploy",
                Some("space-edge"),
                VPS,
                "Wrangler deploy hygiene",
                "Hibernation-safe flush timer",
            )
        },
        DemoThread {
            branch: Some("scroll-pinning"),
            pr: Some((
                102,
                Open,
                "Clamp transcript offset on every geometry change",
            )),
            last_ago_ms: 80 * MIN,
            seen: false,
            sleep: Some((-30 * MIN, DAY)),
            harness: Codex,
            model: "gpt-6.3-astra",
            reasoning: Persistent,
            ..thread(
                "thread-ios-scroll",
                Some("space-mobile"),
                MAC,
                "Transcript scroll pinning",
                "Clamp the invariant on every geometry change",
            )
        },
        DemoThread {
            last_ago_ms: 5 * HOUR,
            status: Some(SessionStatus::Idle),
            waiting_on: Some("xcodebuild test -scheme Pacific"),
            ..thread(
                "thread-ios-keyboard",
                Some("space-mobile"),
                MAC,
                "Keyboard avoidance for composer",
                "Tracking keyboardLayoutGuide fixes it",
            )
        },
        DemoThread {
            last_ago_ms: 2 * HOUR,
            model: "claude-sonnet-5",
            reasoning: Medium,
            ..thread(
                "thread-home",
                None,
                MAC,
                "Clean up ~/Downloads",
                "Found 412 items older than 90 days.",
            )
        },
        DemoThread {
            last_ago_ms: 2 * MIN,
            ..thread(
                "thread-visuals",
                None,
                MAC,
                "Agent visuals",
                "A dashboard, a canvas, a scene and a shader.",
            )
        },
        DemoThread {
            last_ago_ms: 10 * MIN,
            ..thread(
                "thread-cjk",
                Some("space-pacific-vps"),
                VPS,
                "多言語テキストのレイアウト 🌏",
                "日本語の長い段落です。",
            )
        },
        DemoThread {
            last_ago_ms: 5 * DAY,
            created_ago_ms: 6 * DAY,
            sleep: Some((3 * HOUR, 2 * HOUR)),
            model: "",
            ..thread(
                "thread-blog",
                Some("space-blog"),
                STUDIO,
                "Draft the launch post",
                "## Outline",
            )
        },
        DemoThread {
            last_ago_ms: 3 * MIN,
            created_ago_ms: 20 * MIN,
            status: Some(SessionStatus::Idle),
            ..thread(
                "thread-release",
                Some("space-pacific"),
                MAC,
                "Release check",
                "Four subagents are on it; I'll summarise when they report back.",
            )
        },
        DemoThread {
            parent: Some("thread-release"),
            delegated: true,
            harness: Codex,
            model: "gpt-5.6-terra",
            reasoning: High,
            status: Some(SessionStatus::AwaitingInput),
            last_ago_ms: MIN,
            created_ago_ms: 4 * MIN,
            ..thread(
                "thread-release-audit",
                Some("space-pacific-vps"),
                VPS,
                "Audit the parser",
                "Codex wants to run a fuzz target.",
            )
        },
        DemoThread {
            parent: Some("thread-release"),
            delegated: true,
            model: "claude-haiku-5-5",
            reasoning: Medium,
            status: Some(SessionStatus::Working),
            last_ago_ms: 20_000,
            created_ago_ms: 4 * MIN - 1_000,
            ..thread(
                "thread-release-notes",
                Some("space-pacific"),
                MAC,
                "Draft the release notes",
                "Reading the commits since 0.3.19.",
            )
        },
        DemoThread {
            parent: Some("thread-release"),
            delegated: true,
            model: "claude-haiku-5-5",
            reasoning: Medium,
            status: Some(SessionStatus::AwaitingInput),
            last_ago_ms: 40_000,
            created_ago_ms: 4 * MIN - 1_500,
            ..thread(
                "thread-release-branch",
                Some("space-pacific"),
                MAC,
                "Cut the release branch",
                "Which branch should 0.3.21 be cut from?",
            )
        },
        DemoThread {
            parent: Some("thread-release"),
            delegated: true,
            model: "claude-haiku-5-5",
            reasoning: Medium,
            last_ago_ms: 2 * MIN,
            created_ago_ms: 4 * MIN - 2_000,
            ..thread(
                "thread-release-bench",
                Some("space-pacific"),
                MAC,
                "Time the benchmark",
                "bench.py: 0.90s for 60 runs.",
            )
        },
        DemoThread {
            parent: Some("thread-veil"),
            last_ago_ms: 30 * MIN,
            ..thread(
                "thread-side",
                Some("space-pacific"),
                MAC,
                "Side thread: veil timing",
                "α = 0.2 over inter-append gaps",
            )
        },
        DemoThread {
            parent: Some("thread-veil"),
            harness: Codex,
            model: "gpt-5.6-terra",
            reasoning: High,
            last_ago_ms: 6 * MIN,
            ..thread(
                "thread-side-easing",
                Some("space-pacific"),
                MAC,
                "Spring vs. power curve for the veil",
                "Keep the curve; use the spring only for the follow scroll.",
            )
        },
        DemoThread {
            archived: true,
            last_ago_ms: 3 * DAY,
            created_ago_ms: 4 * DAY,
            ..thread(
                "thread-oklch",
                Some("space-pacific"),
                MAC,
                "OKLCH conversion drift",
                "Gamma encode matches now.",
            )
        },
        DemoThread {
            archived: true,
            harness: Codex,
            model: "gpt-5.5",
            reasoning: High,
            last_ago_ms: 6 * DAY,
            created_ago_ms: 7 * DAY,
            ..thread(
                "thread-presence",
                Some("space-edge"),
                VPS,
                "Presence beat coalescing",
                "Batched to one beat per 25s.",
            )
        },
    ]
}

pub(crate) fn spaces(now: i64) -> Vec<Space> {
    let space =
        |id: &str, device: &str, path: &str, name: Option<&str>, git: bool, ago: i64| Space {
            id: id.into(),
            device_id: device.into(),
            path: path.into(),
            name: name.map(str::to_owned),
            git_detected: git,
            git_checked_at: git.then(|| ms(now)),
            checkout_id: git.then(|| format!("co-{id}")),
            repository_id: None,
            github_repo: None,
            icon: None,
            created_at: ms(now - ago),
        };
    let pacific = |mut space: Space| {
        space.repository_id = Some("github.com/rika-labs/pacific".into());
        space.github_repo = Some("acme/web".into());
        space
    };
    vec![
        space(
            "space-blog",
            STUDIO,
            "/Users/dev/Projects/blog",
            None,
            false,
            20 * DAY,
        ),
        pacific(space(
            "space-pacific",
            MAC,
            "/Users/dev/pacific",
            None,
            true,
            9 * DAY,
        )),
        pacific(space(
            "space-pacific-vps",
            VPS,
            "/srv/src/pacific",
            None,
            true,
            6 * DAY,
        )),
        space("space-edge", VPS, "/srv/deploys/edge", None, true, 4 * DAY),
        space(
            "space-mobile",
            MAC,
            "/Users/dev/pacific-ios",
            Some("Pacific iOS"),
            true,
            2 * DAY,
        ),
    ]
}

pub(crate) fn devices(self_id: &str, self_name: &str, now: i64) -> Vec<Device> {
    let device =
        |id: &str, name: &str, platform: &str, version: &str, caps: bool, seen: i64| Device {
            id: id.into(),
            name: name.into(),
            platform: platform.into(),
            last_seen_at: Some(ms(seen)),
            created_at: Some(ms(now - 30 * DAY)),
            version: Some(version.into()),
            cursor_sdk_version: None,
            capabilities: if caps {
                capability::ALL_QUEUE
                    .iter()
                    .chain([&capability::PROVIDER_SWITCH_V1])
                    .map(|c| (*c).to_owned())
                    .collect()
            } else {
                Vec::new()
            },
        };
    vec![
        device(
            MAC,
            "MacBook Pro",
            "macos",
            env!("CARGO_PKG_VERSION"),
            true,
            now,
        ),
        device(
            VPS,
            "hetzner-01",
            "linux",
            env!("CARGO_PKG_VERSION"),
            true,
            now,
        ),
        device(
            STUDIO,
            "Mac Studio",
            "macos",
            "0.2.80",
            false,
            now - 3 * DAY,
        ),
        device(
            self_id,
            self_name,
            "ios",
            env!("CARGO_PKG_VERSION"),
            false,
            now,
        ),
    ]
}

pub(crate) const ONLINE: &[&str] = &[MAC, VPS];

pub(crate) struct Seeded {
    pub change_requests: Vec<CheckoutChangeRequestStatus>,
}

pub(crate) fn seed(
    doc: &mut RegistryDoc,
    fixture: DemoFixture,
    self_id: &str,
    self_name: &str,
) -> Result<Seeded, pacific_doc::DocError> {
    let now = crate::now_ms();
    let all_devices = devices(self_id, self_name, now);
    let mut change_requests = Vec::new();
    match fixture {
        DemoFixture::IosOnly => {
            if let Some(phone) = all_devices.iter().find(|d| d.id == self_id) {
                doc.upsert_device(phone)?;
            }
            doc.reconcile_sidebar_pins(true)?;
            return Ok(Seeded { change_requests });
        }
        DemoFixture::NoProjects => {
            for device in &all_devices {
                doc.upsert_device(device)?;
            }
            doc.reconcile_sidebar_pins(true)?;
            return Ok(Seeded { change_requests });
        }
        DemoFixture::Standard => {}
    }
    for device in &all_devices {
        doc.upsert_device(device)?;
    }
    let spaces = spaces(now);
    for space in &spaces {
        doc.upsert_space(space)?;
    }
    let all = threads();
    for demo in threads() {
        let space = demo.space.and_then(|id| spaces.iter().find(|s| s.id == id));
        let last = now - demo.last_ago_ms;
        let source_context = match (demo.branch, space) {
            (Some(branch), Some(space)) => Some(ConversationSourceContext {
                checkout_id: format!("co-{}", demo.id),
                repo_root: space.path.clone(),
                cwd: space.path.clone(),
                branch: branch.into(),
                head_sha: None,
                observed_at: ms(last),
            }),
            _ => None,
        };
        let thread = Thread {
            id: demo.id.into(),
            device_id: demo.device.into(),
            title: Some(demo.title.into()),
            archived: demo.archived,
            cwd: Some(space.map_or_else(|| "~".to_owned(), |s| s.path.clone())),
            branch: demo
                .branch
                .map(str::to_owned)
                .or_else(|| space.filter(|s| s.git_detected).map(|_| "main".to_owned())),
            checkout_id: source_context.as_ref().map(|s| s.checkout_id.clone()),
            source_context: source_context.clone(),
            config: Some(ThreadConfig {
                harness: demo.harness,
                model: (!demo.model.is_empty()).then(|| demo.model.into()),
                reasoning: Some(demo.reasoning),
                unrecognized_reasoning: None,
                unrecognized_sandbox: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                access: Default::default(),
                plan: false,
            }),
            last_message_preview: Some(demo.preview.into()),
            last_message_at: Some(ms(last)),
            created_at: ms(now - demo.created_ago_ms.max(demo.last_ago_ms + MIN)),
            harness_session_id: None,
            harness_session_cwd: None,
            harness_session_harness: None,
            space_id: demo.space.map(str::to_owned),
            last_seen_at: Some(ms(if demo.seen { last } else { last - MIN })),
            room_gen: Some(2),
            parent_thread_id: demo.parent.map(str::to_owned),
            child_kind: demo.delegated.then_some(ChildKind::Subagent),
            sleep: None,
            host_epoch: 0,
            dormant_cloud_device_id: None,
            role: demo.is_space.then_some(pacific_proto::ThreadRole::Coordinator),
            goal: demo.goal.map(str::to_owned),
            coordinator_id: demo.coordinator.map(str::to_owned),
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
        doc.upsert_thread(&thread)?;
        if let Some(status) = demo.status {
            doc.upsert_session(&Session {
                last_completed_turn: None,
                last_turn_outcome: None,
                terminal_activity: None,
                running_subagents: 0,
                background_tasks: Vec::new(),
                thread_id: demo.id.into(),
                device_id: demo.device.into(),
                status,
                started_at: Some(ms(now - 95_000)),
                updated_at: Utc::now(),
                waiting: demo
                    .waiting_on
                    .map(|command| SessionWaiting {
                        since: ms(last),
                        on: vec![WaitingOn::runtime(format!("bg-{}", demo.id), WaitingKind::Process, command)],
                    })
                    .or_else(|| waiting_on_children(demo.id, &all, now)),
                blocked_on_wait: false,
            })?;
        }
        if let Some((until_in, slept_ago)) = demo.sleep {
            doc.set_thread_sleep(demo.id, Some(ms(now + until_in)), ms(now - slept_ago))?;
        }
        if let (Some((number, state, title)), Some(source)) = (demo.pr, &source_context) {
            change_requests.push(CheckoutChangeRequestStatus {
                checkout_id: source.checkout_id.clone(),
                device_id: demo.device.into(),
                cwd: source.repo_root.clone(),
                branch: source.branch.clone(),
                change_request: Some(ChangeRequestSummary {
                    provider: "github".into(),
                    number,
                    title: title.into(),
                    url: format!("https://github.com/pacific-sh/rikalabs/pacific/pull/{number}"),
                    state,
                    base_ref: "main".into(),
                    head_ref: source.branch.clone(),
                    signals: None,
                }),
                updated_at: Utc::now(),
            });
        }
    }
    doc.reconcile_sidebar_pins(true)?;
    let mut after: Option<String> = None;
    for id in ["thread-veil", "thread-picker"] {
        doc.change_sidebar_pin(&SidebarPinChange::Pin {
            session_id: id.into(),
            after: after.clone(),
            before: None,
        })?;
        after = Some(id.into());
    }
    for (section, name, members) in [
        ("section-p0", "P0", &["thread-tabs", "thread-errored"][..]),
        (
            "section-mobile",
            "Mobile",
            &["thread-ios-scroll", "thread-ios-keyboard"][..],
        ),
    ] {
        doc.change_sidebar_pin(&SidebarPinChange::Section {
            change: SidebarSectionChange::Create {
                id: section.into(),
                name: name.into(),
            },
        })?;
        for member in members {
            doc.change_sidebar_pin(&SidebarPinChange::Section {
                change: SidebarSectionChange::Assign {
                    session_id: (*member).into(),
                    section_id: Some(section.into()),
                    after: None,
                    before: None,
                },
            })?;
        }
    }
    Ok(Seeded { change_requests })
}
