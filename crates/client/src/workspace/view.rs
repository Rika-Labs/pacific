use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use pacific_doc::WorkspaceState;
use pacific_proto::view::{attention_rank, display_status, project_key, representative_space};
use pacific_proto::{
    ChangeRequestState, ChangeRequestSummary, Thread, ThreadIndicator, CheckoutChangeRequestStatus,
    Device, Session, SidebarPreferences, SleepState, Space, WaitingKind,
};

use crate::catalog;
use crate::connectivity::{PRESENCE_FRESH_MS, SendState};

pub const PROJECT_COLOR_COUNT: u32 = 8;

pub fn project_color_index(space_path: &str) -> u32 {
    let hash = space_path.bytes().fold(2_166_136_261u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(16_777_619)
    });
    hash % PROJECT_COLOR_COUNT
}

pub fn relative_time_label(at_ms: i64, now_ms: i64) -> String {
    let secs = (now_ms - at_ms).max(0) / 1000;
    match secs {
        0..60 => "now".to_owned(),
        60..3_600 => format!("{}m", secs / 60),
        3_600..86_400 => format!("{}h", secs / 3_600),
        _ => format!("{}d", secs / 86_400),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProjectRef {
    pub id: String,
    pub name: String,
    pub color_index: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    pub id: String,
    pub revision: u64,
    pub title: String,
    pub has_title: bool,
    pub preview: Option<String>,
    pub project: Option<ProjectRef>,
    pub device_id: String,
    pub device_name: Option<String>,
    pub device_online: bool,
    pub is_cloud: bool,
    pub harness: Option<String>,
    pub harness_label: Option<String>,
    pub model: Option<String>,
    pub model_label: Option<String>,
    pub reasoning: Option<String>,
    pub branch: Option<String>,
    pub cwd: Option<String>,
    pub indicator: ThreadIndicator,
    pub host_indicator: ThreadIndicator,
    pub working_since_ms: Option<i64>,
    pub last_activity_ms: i64,
    pub time_label: String,
    pub created_at_ms: i64,
    pub unseen: bool,
    pub archived: bool,
    pub pinned: bool,
    pub section_id: Option<String>,
    pub pull_request: Option<ChangeRequestSummary>,
    pub send_state: Option<SendState>,
    pub parent_thread_id: Option<String>,
    pub delegated: bool,
    pub waiting_on: Vec<String>,
    pub waiting_since_ms: Option<i64>,
    pub child_asks: bool,
    pub room_gen: u32,
    pub sleep_until_ms: Option<i64>,
    pub woke_at_ms: Option<i64>,
    pub waits_on_process: bool,
    pub is_space: bool,
    pub goal: Option<String>,
    pub coordinator_id: Option<String>,
    pub space_thread_count: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SectionView {
    pub id: String,
    pub name: String,
    pub collapsed: bool,
    pub sessions: Vec<Arc<SessionRow>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrontPage {
    pub spaces: Vec<Arc<SessionRow>>,
    pub pinned: Vec<Arc<SessionRow>>,
    pub sections: Vec<SectionView>,
    pub recent: Vec<Arc<SessionRow>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectView {
    pub id: String,
    pub name: String,
    pub path: String,
    pub color_index: u32,
    pub device_id: String,
    pub device_name: Option<String>,
    pub device_online: bool,
    pub is_cloud: bool,
    pub github_repo: Option<String>,
    pub git_detected: bool,
    pub created_at_ms: i64,
    pub group_key: String,
    pub group_name: String,
    pub indicator: ThreadIndicator,
    pub unseen_count: u32,
    pub sessions: Vec<Arc<SessionRow>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PullRequestGroups {
    pub open: Vec<Arc<SessionRow>>,
    pub merged: Vec<Arc<SessionRow>>,
    pub closed: Vec<Arc<SessionRow>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub online: bool,
    pub last_seen_ms: Option<i64>,
    pub version: Option<String>,
    pub capabilities: Vec<String>,
    pub is_execution_host: bool,
    pub is_self: bool,
    pub session_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchField {
    Title,
    Project,
    Branch,
    Preview,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub session: Arc<SessionRow>,
    pub score: u32,
    pub field: SearchField,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorkspaceSnapshot {
    pub revision: u64,
    pub computed_at_ms: i64,
    pub pins_ready: bool,
    pub synced: bool,
    pub front: FrontPage,
    pub projects: Vec<ProjectView>,
    pub projectless: Vec<Arc<SessionRow>>,
    pub pull_requests: PullRequestGroups,
    pub archived: Vec<Arc<SessionRow>>,
    pub devices: Vec<DeviceView>,
    cloud_machines: Vec<DeviceView>,
    pub sessions: HashMap<String, Arc<SessionRow>>,
    children: HashMap<String, Vec<Arc<SessionRow>>>,
    space_threads: HashMap<String, Vec<Arc<SessionRow>>>,
    content_hash: u64,
}

impl WorkspaceSnapshot {
    pub fn session(&self, thread_id: &str) -> Option<&Arc<SessionRow>> {
        self.sessions.get(thread_id)
    }

    pub fn project(&self, space_id: &str) -> Option<&ProjectView> {
        self.projects.iter().find(|p| p.id == space_id)
    }

    pub fn device(&self, device_id: &str) -> Option<&DeviceView> {
        self.devices
            .iter()
            .chain(&self.cloud_machines)
            .find(|d| d.id == device_id)
    }

    pub fn execution_devices(&self) -> Vec<DeviceView> {
        self.devices
            .iter()
            .filter(|d| d.is_execution_host)
            .cloned()
            .collect()
    }

    pub fn children(&self, parent_id: &str) -> &[Arc<SessionRow>] {
        self.children.get(parent_id).map_or(&[], Vec::as_slice)
    }

    pub fn space_threads(&self, space_id: &str) -> &[Arc<SessionRow>] {
        self.space_threads.get(space_id).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn content_hash(&self) -> u64 {
        self.content_hash
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let terms: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();
        if terms.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<SearchHit> = self
            .sessions
            .values()
            .filter(|row| row.parent_thread_id.is_none())
            .filter_map(|row| score_row(row, &terms).map(|(score, field)| (row, score, field)))
            .map(|(row, score, field)| SearchHit {
                session: row.clone(),
                score: if row.archived { score / 2 } else { score },
                field,
            })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then(b.session.last_activity_ms.cmp(&a.session.last_activity_ms))
                .then(a.session.id.cmp(&b.session.id))
        });
        hits.truncate(limit);
        hits
    }
}

fn score_row(row: &SessionRow, terms: &[String]) -> Option<(u32, SearchField)> {
    let title = row.title.to_lowercase();
    let project = row
        .project
        .as_ref()
        .map(|p| p.name.to_lowercase())
        .unwrap_or_default();
    let branch = row.branch.as_deref().unwrap_or("").to_lowercase();
    let preview = row.preview.as_deref().unwrap_or("").to_lowercase();
    let mut total = 0u32;
    let mut best: Option<(u32, SearchField)> = None;
    for term in terms {
        let candidates = [
            (&title, SearchField::Title, 100u32),
            (&project, SearchField::Project, 40),
            (&branch, SearchField::Branch, 30),
            (&preview, SearchField::Preview, 20),
        ];
        let mut term_best: Option<(u32, SearchField)> = None;
        for (haystack, field, weight) in candidates {
            if let Some(at) = haystack.find(term.as_str()) {
                let prefix_bonus =
                    if at == 0 || !haystack.as_bytes()[at - 1].is_ascii_alphanumeric() {
                        weight / 2
                    } else {
                        0
                    };
                let score = weight + prefix_bonus;
                if term_best.is_none_or(|(s, _)| score > s) {
                    term_best = Some((score, field));
                }
            }
        }
        let (score, field) = term_best?;
        total += score;
        if best.is_none_or(|(s, _)| score > s) {
            best = Some((score, field));
        }
    }
    best.map(|(_, field)| (total, field))
}

pub(crate) struct DeriveContext<'a> {
    pub self_device_id: &'a str,
    pub now: DateTime<Utc>,
    pub presence: &'a HashMap<String, i64>,
    pub change_requests: &'a [CheckoutChangeRequestStatus],
    pub send_states: &'a HashMap<String, SendState>,
    pub synced: bool,
    pub previous: Option<&'a WorkspaceSnapshot>,
}

pub(crate) fn device_display_name(device: &Device) -> Option<String> {
    let name = device.name.trim();
    (!name.is_empty() && name != "unknown-device").then(|| name.to_owned())
}

const CLOUD_NAME: &str = "Cloud";

pub(crate) fn is_cloud_device(device_id: &str) -> bool {
    device_id.starts_with(pacific_proto::CLOUD_DEVICE_PREFIX)
}

fn is_execution_host(device: &Device) -> bool {
    !matches!(device.platform.as_str(), "ios" | "android" | "ipados")
}

pub(crate) fn device_online(
    device_id: &str,
    presence: &HashMap<String, i64>,
    self_device_id: &str,
    now_ms: i64,
) -> bool {
    device_id == self_device_id
        || presence
            .get(device_id)
            .is_some_and(|at| now_ms - at < PRESENCE_FRESH_MS)
}

fn sort_key(thread: &Thread) -> DateTime<Utc> {
    thread.last_message_at.unwrap_or(thread.created_at)
}

fn sort_recency(rows: &mut [&Thread]) {
    rows.sort_by(|a, b| sort_key(b).cmp(&sort_key(a)).then_with(|| a.id.cmp(&b.id)));
}

pub(crate) fn change_request_for_thread<'a>(
    thread: &Thread,
    statuses: &'a [CheckoutChangeRequestStatus],
) -> Option<&'a ChangeRequestSummary> {
    let source = thread.source_context.as_ref()?;
    let branch = source.branch.trim();
    if branch.is_empty() {
        return None;
    }
    statuses
        .iter()
        .find(|status| {
            status.device_id == thread.device_id
                && status.cwd == source.repo_root
                && status.branch == branch
                && !status.checkout_id.is_empty()
                && status.checkout_id == source.checkout_id
        })
        .and_then(|status| status.change_request.as_ref())
}

fn hash_row(row: &SessionRow) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    row.id.hash(&mut h);
    row.title.hash(&mut h);
    row.has_title.hash(&mut h);
    row.preview.hash(&mut h);
    row.project.hash(&mut h);
    row.device_id.hash(&mut h);
    row.device_name.hash(&mut h);
    row.device_online.hash(&mut h);
    row.is_cloud.hash(&mut h);
    row.harness.hash(&mut h);
    row.model.hash(&mut h);
    row.reasoning.hash(&mut h);
    row.branch.hash(&mut h);
    row.cwd.hash(&mut h);
    attention_rank(row.indicator).hash(&mut h);
    attention_rank(row.host_indicator).hash(&mut h);
    row.working_since_ms.hash(&mut h);
    row.last_activity_ms.hash(&mut h);
    row.time_label.hash(&mut h);
    row.created_at_ms.hash(&mut h);
    row.unseen.hash(&mut h);
    row.archived.hash(&mut h);
    row.pinned.hash(&mut h);
    row.section_id.hash(&mut h);
    if let Some(pr) = &row.pull_request {
        pr.number.hash(&mut h);
        pr.url.hash(&mut h);
        pr.title.hash(&mut h);
        (pr.state as u8).hash(&mut h);
    }
    row.send_state.hash(&mut h);
    row.parent_thread_id.hash(&mut h);
    row.room_gen.hash(&mut h);
    row.sleep_until_ms.hash(&mut h);
    row.woke_at_ms.hash(&mut h);
    row.waits_on_process.hash(&mut h);
    row.is_space.hash(&mut h);
    row.goal.hash(&mut h);
    row.coordinator_id.hash(&mut h);
    row.space_thread_count.hash(&mut h);
    row.delegated.hash(&mut h);
    row.waiting_on.hash(&mut h);
    row.waiting_since_ms.hash(&mut h);
    row.child_asks.hash(&mut h);
    h.finish()
}

struct RowContext<'a> {
    all_spaces: &'a [Space],
    spaces: HashMap<&'a str, &'a Space>,
    devices: HashMap<&'a str, &'a Device>,
    sessions: HashMap<&'a str, &'a Session>,
    pinned: HashSet<&'a str>,
    section_of: HashMap<&'a str, &'a str>,
    asking_under: HashSet<&'a str>,
    working_under_space: HashSet<&'a str>,
    space_thread_counts: HashMap<&'a str, u32>,
}

fn waiting_line(on: &pacific_proto::WaitingOn, thread: &Thread, rc: &RowContext<'_>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if on.kind == WaitingKind::SubagentThread {
        parts.extend(on.harness.map(|h| catalog::harness_label(h.as_str())));
        parts.extend(
            on.device_id
                .as_deref()
                .filter(|device| *device != thread.device_id)
                .and_then(|device| rc.devices.get(device))
                .and_then(|device| device_display_name(device)),
        );
    }
    parts.push(pacific_proto::view::single_line(&on.label));
    parts.join(" · ")
}

fn build_row(thread: &Thread, rc: &RowContext<'_>, cx: &DeriveContext<'_>) -> Arc<SessionRow> {
    let now_ms = cx.now.timestamp_millis();
    let session = rc.sessions.get(thread.id.as_str()).copied();
    let send_state = cx.send_states.get(&thread.id).copied();
    let is_space = thread.is_coordinator();
    let host_indicator = pacific_proto::view::native_display_status(thread, session, cx.now);
    let child_asks = rc.asking_under.contains(thread.id.as_str());
    let own = display_status(thread, session, cx.now);
    let indicator = match own {
        ThreadIndicator::Waiting | ThreadIndicator::Completed | ThreadIndicator::Idle if child_asks => {
            ThreadIndicator::AwaitingInput
        }
        ThreadIndicator::Completed | ThreadIndicator::Idle
            if is_space && rc.working_under_space.contains(thread.id.as_str()) =>
        {
            ThreadIndicator::Working
        }
        own => own,
    };
    let (sleep_until_ms, woke_at_ms) = match thread.sleep_state(cx.now) {
        SleepState::Awake => (None, None),
        SleepState::Asleep { until } => (Some(until.timestamp_millis()), None),
        SleepState::Woke { at } => (None, Some(at.timestamp_millis())),
    };
    let waits_on_process = indicator == ThreadIndicator::Waiting
        && pacific_proto::view::waiting(session, cx.now)
            .is_some_and(|w| w.on.iter().any(|on| on.kind == WaitingKind::Process));
    let waiting = session.filter(|_| own == ThreadIndicator::Waiting);
    let waiting_on = waiting
        .and_then(|s| pacific_proto::view::waiting(Some(s), cx.now))
        .map(|w| w.on.iter().map(|on| waiting_line(on, thread, rc)).collect())
        .unwrap_or_default();
    let waiting_since_ms = waiting
        .and_then(|s| s.waiting.as_ref().map(|w| w.since).or(s.started_at))
        .map(|since| since.timestamp_millis());
    let working_since_ms = match host_indicator {
        ThreadIndicator::Working | ThreadIndicator::AwaitingInput => session
            .and_then(|s| s.started_at)
            .map(|t| t.timestamp_millis()),
        _ => None,
    };
    let project = thread
        .space_id
        .as_deref()
        .and_then(|id| rc.spaces.get(id))
        .map(|space| ProjectRef {
            id: space.id.clone(),
            name: space.display_name().to_owned(),
            color_index: project_color_index(&representative_space(rc.all_spaces, space).path),
        });
    let device = rc.devices.get(thread.device_id.as_str());
    let config = thread.config.as_ref();
    let harness = config.and_then(|c| {
        serde_json::to_value(c.harness)
            .ok()?
            .as_str()
            .map(str::to_owned)
    });
    let model = config.and_then(|c| c.model.clone());
    let reasoning = config.and_then(|c| c.reasoning_wire());
    let title = thread
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let mut row = SessionRow {
        id: thread.id.clone(),
        revision: 0,
        title: title.unwrap_or(if is_space { "Space" } else { "New thread" }).to_owned(),
        has_title: title.is_some(),
        preview: thread
            .last_message_preview
            .as_deref()
            .filter(|text| !is_space || !pacific_proto::agent_messages::is_internal_preview(text))
            .map(pacific_proto::view::single_line)
            .filter(|p| !p.is_empty()),
        project,
        device_id: thread.device_id.clone(),
        device_name: if is_cloud_device(&thread.device_id) {
            Some(CLOUD_NAME.to_owned())
        } else {
            device.and_then(|d| device_display_name(d))
        },
        device_online: is_cloud_device(&thread.device_id)
            || device_online(&thread.device_id, cx.presence, cx.self_device_id, now_ms),
        is_cloud: is_cloud_device(&thread.device_id),
        harness_label: harness.as_deref().map(catalog::harness_label),
        model_label: match (harness.as_deref(), model.as_deref()) {
            (Some(h), Some(m)) => Some(catalog::model_label(h, m)),
            (None, Some(m)) => Some(m.to_owned()),
            _ => None,
        },
        harness,
        model,
        reasoning,
        branch: thread
            .source_context
            .as_ref()
            .map(|s| s.branch.clone())
            .or_else(|| thread.branch.clone())
            .filter(|b| !b.trim().is_empty()),
        cwd: thread.cwd.clone(),
        indicator,
        host_indicator,
        working_since_ms,
        last_activity_ms: sort_key(thread).timestamp_millis(),
        time_label: relative_time_label(sort_key(thread).timestamp_millis(), now_ms),
        created_at_ms: thread.created_at.timestamp_millis(),
        unseen: pacific_proto::view::has_unseen_activity(thread, session),
        archived: thread.archived,
        pinned: rc.pinned.contains(thread.id.as_str()),
        section_id: rc.section_of.get(thread.id.as_str()).map(|s| (*s).to_owned()),
        pull_request: change_request_for_thread(thread, cx.change_requests).cloned(),
        send_state,
        parent_thread_id: thread.parent_thread_id.clone(),
        delegated: thread.child_kind == Some(pacific_proto::ChildKind::Subagent),
        waiting_on,
        waiting_since_ms,
        child_asks,
        room_gen: thread.room_gen.unwrap_or(1),
        sleep_until_ms,
        woke_at_ms,
        waits_on_process,
        is_space,
        goal: thread.goal.clone(),
        coordinator_id: thread.coordinator_id.clone(),
        space_thread_count: rc.space_thread_counts.get(thread.id.as_str()).copied().unwrap_or(0),
    };
    row.revision = hash_row(&row);
    if let Some(previous) = cx.previous.and_then(|p| p.sessions.get(&thread.id))
        && previous.revision == row.revision
        && **previous == row
    {
        return previous.clone();
    }
    Arc::new(row)
}

pub(crate) fn derive(
    state: &WorkspaceState,
    prefs: Option<&SidebarPreferences>,
    cx: &DeriveContext<'_>,
) -> WorkspaceSnapshot {
    let now_ms = cx.now.timestamp_millis();
    let pinned_order: &[String] = prefs.map_or(&[], |p| p.pinned_session_ids.as_slice());
    let sections: &[pacific_proto::SidebarSection] = prefs.map_or(&[], |p| p.sections.as_slice());
    let mut section_of: HashMap<&str, &str> = HashMap::new();
    for section in sections {
        for id in &section.session_ids {
            section_of.entry(id.as_str()).or_insert(section.id.as_str());
        }
    }
    let rc = RowContext {
        all_spaces: &state.spaces,
        spaces: state.spaces.iter().map(|s| (s.id.as_str(), s)).collect(),
        devices: state.devices.iter().map(|d| (d.id.as_str(), d)).collect(),
        sessions: state
            .sessions
            .iter()
            .map(|s| (s.thread_id.as_str(), s))
            .collect(),
        pinned: pinned_order.iter().map(String::as_str).collect(),
        section_of,
        asking_under: HashSet::new(),
        working_under_space: HashSet::new(),
        space_thread_counts: HashMap::new(),
    };
    let mut asking_under: HashSet<&str> = state
        .threads
        .iter()
        .filter(|c| c.child_kind == Some(pacific_proto::ChildKind::Subagent) && !c.archived)
        .filter(|c| {
            let session = rc.sessions.get(c.id.as_str()).copied();
            pacific_proto::view::native_display_status(c, session, cx.now) == ThreadIndicator::AwaitingInput
        })
        .filter_map(|c| c.parent_thread_id.as_deref())
        .collect();
    let mut working_under_space: HashSet<&str> = HashSet::new();
    let mut space_thread_counts: HashMap<&str, u32> = HashMap::new();
    for c in state.threads.iter().filter(|c| !c.archived) {
        if let Some(coord) = c.coordinator_id.as_deref() {
            *space_thread_counts.entry(coord).or_default() += 1;
            let session = rc.sessions.get(c.id.as_str()).copied();
            match pacific_proto::view::native_display_status(c, session, cx.now) {
                ThreadIndicator::AwaitingInput => {
                    asking_under.insert(coord);
                }
                ThreadIndicator::Working | ThreadIndicator::Waiting => {
                    working_under_space.insert(coord);
                }
                _ => {}
            }
        }
    }
    let rc = RowContext {
        asking_under,
        working_under_space,
        space_thread_counts,
        ..rc
    };

    let rows: HashMap<String, Arc<SessionRow>> = state
        .threads
        .iter()
        .map(|thread| (thread.id.clone(), build_row(thread, &rc, cx)))
        .collect();

    let mut active: Vec<&Thread> = state
        .threads
        .iter()
        .filter(|c| !c.archived && c.is_top_level())
        .filter(|c| {
            c.space_id
                .as_deref()
                .is_none_or(|id| rc.spaces.contains_key(id))
        })
        .collect();
    sort_recency(&mut active);
    let row = |thread: &Thread| rows[&thread.id].clone();

    let all_space_ids: HashSet<&str> = state
        .threads
        .iter()
        .filter(|c| c.is_coordinator())
        .map(|c| c.id.as_str())
        .collect();
    let front_spaces: Vec<Arc<SessionRow>> = active
        .iter()
        .filter(|c| c.is_coordinator())
        .map(|c| row(c))
        .collect();
    let live_space_ids: HashSet<&str> = front_spaces.iter().map(|r| r.id.as_str()).collect();
    let active_threads: Vec<&Thread> = active
        .iter()
        .copied()
        .filter(|c| !c.is_coordinator())
        .collect();

    let active_thread_ids: HashSet<&str> = active_threads.iter().map(|c| c.id.as_str()).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    let pinned: Vec<Arc<SessionRow>> = pinned_order
        .iter()
        .filter(|id| active_thread_ids.contains(id.as_str()) && seen.insert(id.as_str()))
        .map(|id| rows[id].clone())
        .collect();
    let section_views: Vec<SectionView> = sections
        .iter()
        .map(|section| SectionView {
            id: section.id.clone(),
            name: section.name.clone(),
            collapsed: section.collapsed,
            sessions: section
                .session_ids
                .iter()
                .filter(|id| {
                    active_thread_ids.contains(id.as_str()) && !rc.pinned.contains(id.as_str())
                })
                .filter(|id| rc.section_of.get(id.as_str()) == Some(&section.id.as_str()))
                .filter(|id| seen.insert(id.as_str()))
                .map(|id| rows[id].clone())
                .collect(),
        })
        .collect();
    let standalone_threads: Vec<&Thread> = active_threads
        .iter()
        .copied()
        .filter(|c| {
            c.coordinator_id
                .as_deref()
                .is_none_or(|coord| !live_space_ids.contains(coord))
        })
        .collect();
    let recent: Vec<Arc<SessionRow>> = standalone_threads
        .iter()
        .filter(|c| {
            !rc.pinned.contains(c.id.as_str()) && !rc.section_of.contains_key(c.id.as_str())
        })
        .map(|c| row(c))
        .collect();

    let mut spaces: Vec<&Space> = state.spaces.iter().collect();
    spaces.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    let projects: Vec<ProjectView> = spaces
        .iter()
        .map(|space| {
            let sessions: Vec<Arc<SessionRow>> = standalone_threads
                .iter()
                .filter(|c| c.space_id.as_deref() == Some(space.id.as_str()))
                .map(|c| row(c))
                .collect();
            let indicator = sessions
                .iter()
                .map(|r| r.indicator)
                .min_by_key(|i| attention_rank(*i))
                .unwrap_or(ThreadIndicator::Idle);
            let representative = representative_space(&state.spaces, space);
            ProjectView {
                id: space.id.clone(),
                name: space.display_name().to_owned(),
                path: space.path.clone(),
                color_index: project_color_index(&representative.path),
                device_id: space.device_id.clone(),
                device_name: if is_cloud_device(&space.device_id) {
                    Some(CLOUD_NAME.to_owned())
                } else {
                    rc.devices
                        .get(space.device_id.as_str())
                        .and_then(|d| device_display_name(d))
                },
                device_online: is_cloud_device(&space.device_id)
                    || device_online(&space.device_id, cx.presence, cx.self_device_id, now_ms),
                is_cloud: is_cloud_device(&space.device_id),
                github_repo: space.github_repo.clone(),
                git_detected: space.git_detected,
                created_at_ms: space.created_at.timestamp_millis(),
                group_key: project_key(space),
                group_name: representative.display_name().to_owned(),
                indicator,
                unseen_count: sessions.iter().filter(|r| r.unseen).count() as u32,
                sessions,
            }
        })
        .collect();
    let projectless: Vec<Arc<SessionRow>> = standalone_threads
        .iter()
        .filter(|c| c.space_id.is_none())
        .map(|c| row(c))
        .collect();

    let mut pull_requests = PullRequestGroups::default();
    for thread in &standalone_threads {
        let row = row(thread);
        match row.pull_request.as_ref().map(|pr| pr.state) {
            Some(ChangeRequestState::Open) => pull_requests.open.push(row),
            Some(ChangeRequestState::Merged) => pull_requests.merged.push(row),
            Some(ChangeRequestState::Closed) => pull_requests.closed.push(row),
            None => {}
        }
    }

    let mut archived_threads: Vec<&Thread> = state
        .threads
        .iter()
        .filter(|c| c.archived && c.is_top_level())
        .filter(|c| {
            c.coordinator_id
                .as_deref()
                .is_none_or(|coord| !all_space_ids.contains(coord))
        })
        .collect();
    sort_recency(&mut archived_threads);
    let archived: Vec<Arc<SessionRow>> = archived_threads.iter().map(|c| row(c)).collect();

    let mut children: HashMap<String, Vec<Arc<SessionRow>>> = HashMap::new();
    let mut child_threads: Vec<&Thread> = state
        .threads
        .iter()
        .filter(|c| c.parent_thread_id.is_some())
        .collect();
    sort_recency(&mut child_threads);
    for thread in child_threads {
        if let Some(parent) = &thread.parent_thread_id {
            children.entry(parent.clone()).or_default().push(row(thread));
        }
    }

    let mut space_threads: HashMap<String, Vec<Arc<SessionRow>>> = HashMap::new();
    let mut owned_threads: Vec<&Thread> = state
        .threads
        .iter()
        .filter(|c| c.coordinator_id.is_some())
        .collect();
    sort_recency(&mut owned_threads);
    for thread in owned_threads {
        if let Some(coord) = &thread.coordinator_id {
            space_threads
                .entry(coord.clone())
                .or_default()
                .push(row(thread));
        }
    }

    let (cloud_machines, mut devices): (Vec<DeviceView>, Vec<DeviceView>) = state
        .devices
        .iter()
        .map(|device| DeviceView {
            id: device.id.clone(),
            name: device_display_name(device).unwrap_or_else(|| "Unknown device".to_owned()),
            platform: device.platform.clone(),
            online: device_online(&device.id, cx.presence, cx.self_device_id, now_ms),
            last_seen_ms: cx
                .presence
                .get(&device.id)
                .copied()
                .or_else(|| device.last_seen_at.map(|t| t.timestamp_millis())),
            version: device.version.clone(),
            capabilities: device.capabilities.clone(),
            is_execution_host: is_execution_host(device),
            is_self: device.id == cx.self_device_id,
            session_count: active.iter().filter(|c| c.device_id == device.id).count() as u32,
        })
        .partition(|device| {
            device
                .capabilities
                .iter()
                .any(|c| c == pacific_proto::CLOUD_SESSION_CAPABILITY)
        });
    devices.sort_by(|a, b| {
        b.is_execution_host
            .cmp(&a.is_execution_host)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut snapshot = WorkspaceSnapshot {
        revision: 0,
        computed_at_ms: now_ms,
        pins_ready: prefs.is_some(),
        synced: cx.synced,
        front: FrontPage {
            spaces: front_spaces,
            pinned,
            sections: section_views,
            recent,
        },
        projects,
        projectless,
        pull_requests,
        archived,
        devices,
        cloud_machines,
        sessions: rows,
        children,
        space_threads,
        content_hash: 0,
    };
    snapshot.content_hash = snapshot_hash(&snapshot);
    snapshot
}

fn snapshot_hash(s: &WorkspaceSnapshot) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let ids = |h: &mut std::collections::hash_map::DefaultHasher, rows: &[Arc<SessionRow>]| {
        rows.len().hash(h);
        for row in rows {
            row.revision.hash(h);
        }
    };
    s.pins_ready.hash(&mut h);
    s.synced.hash(&mut h);
    ids(&mut h, &s.front.spaces);
    ids(&mut h, &s.front.pinned);
    for section in &s.front.sections {
        section.id.hash(&mut h);
        section.name.hash(&mut h);
        section.collapsed.hash(&mut h);
        ids(&mut h, &section.sessions);
    }
    ids(&mut h, &s.front.recent);
    for project in &s.projects {
        project.id.hash(&mut h);
        project.name.hash(&mut h);
        project.path.hash(&mut h);
        project.color_index.hash(&mut h);
        project.group_key.hash(&mut h);
        project.group_name.hash(&mut h);
        project.device_name.hash(&mut h);
        project.device_online.hash(&mut h);
        project.is_cloud.hash(&mut h);
        project.github_repo.hash(&mut h);
        project.git_detected.hash(&mut h);
        ids(&mut h, &project.sessions);
    }
    ids(&mut h, &s.projectless);
    ids(&mut h, &s.archived);
    for device in s.devices.iter().chain(&s.cloud_machines) {
        device.hash(&mut h);
    }
    let mut all: Vec<(&String, u64)> = s.sessions.iter().map(|(k, v)| (k, v.revision)).collect();
    all.sort();
    all.hash(&mut h);
    h.finish()
}

impl Hash for DeviceView {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.id.hash(h);
        self.name.hash(h);
        self.platform.hash(h);
        self.online.hash(h);
        self.version.hash(h);
        self.capabilities.hash(h);
        self.is_execution_host.hash(h);
        self.session_count.hash(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_labels() {
        let now = 10 * 86_400_000;
        assert_eq!(relative_time_label(now - 59_000, now), "now");
        assert_eq!(relative_time_label(now + 5_000, now), "now");
        assert_eq!(relative_time_label(now - 34 * 60_000, now), "34m");
        assert_eq!(relative_time_label(now - 4 * 3_600_000 - 1, now), "4h");
        assert_eq!(relative_time_label(now - 2 * 86_400_000, now), "2d");
    }

    #[test]
    fn cloud_projects_and_sessions_read_as_cloud_and_its_machines_arent_devices() {
        let state: WorkspaceState = serde_json::from_value(serde_json::json!({
            "devices": [
                {"id": "mac", "name": "Studio", "platform": "macos", "lastSeenAt": null},
                {"id": "cloud-s1", "name": "Cloud session", "platform": "linux",
                 "lastSeenAt": null, "capabilities": ["cloud-session"]}
            ],
            "spaces": [
                {"id": "web", "deviceId": "cloud-acct", "path": "/home/user/web",
                 "githubRepo": "acme/web", "gitDetected": true,
                 "createdAt": "2026-10-19T12:00:00Z"}
            ],
            "chats": [
                {"id": "c", "deviceId": "cloud-s1", "spaceId": "web", "archived": false,
                 "createdAt": "2026-10-19T12:00:00Z"}
            ],
            "sessions": []
        }))
        .unwrap();
        let presence = HashMap::new();
        let snapshot = derive(
            &state,
            None,
            &DeriveContext {
                self_device_id: "phone",
                now: Utc::now(),
                presence: &presence,
                change_requests: &[],
                send_states: &HashMap::new(),
                synced: true,
                previous: None,
            },
        );
        let project = &snapshot.projects[0];
        assert!(project.is_cloud && project.device_online);
        assert_eq!(project.device_name.as_deref(), Some("Cloud"));
        let row = &project.sessions[0];
        assert!(
            row.is_cloud && row.device_online,
            "a send wakes the machine"
        );
        assert_eq!(row.device_name.as_deref(), Some("Cloud"));
        let devices: Vec<&str> = snapshot.devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(devices, ["mac"]);
        let machine = snapshot.device("cloud-s1").expect("a Cloud machine is still found by id");
        assert_eq!(machine.capabilities, ["cloud-session"]);
    }

    #[test]
    fn rows_show_the_threads_own_model_and_level_even_ones_this_build_does_not_know() {
        let now = chrono::Utc::now();
        let thread = |id: &str, reasoning: &str| -> pacific_proto::Thread {
            serde_json::from_value(serde_json::json!({
                "id": id, "deviceId": "mac", "title": id, "archived": false, "createdAt": now,
                "config": { "harness": "codex", "model": "gpt-6.3-astra", "reasoning": reasoning, "sandbox": "workspace-write" },
            }))
            .unwrap()
        };
        let state = WorkspaceState {
            threads: vec![
                thread("persistent", "persistent"),
                thread("future", "hyperfocus"),
            ],
            devices: Vec::new(),
            sessions: Vec::new(),
            spaces: Vec::new(),
        };
        let snapshot = super::derive(
            &state,
            None,
            &DeriveContext {
                self_device_id: "phone",
                now,
                presence: &HashMap::new(),
                change_requests: &[],
                send_states: &HashMap::new(),
                synced: true,
                previous: None,
            },
        );
        for (id, level) in [("persistent", "persistent"), ("future", "hyperfocus")] {
            let row = snapshot.session(id).unwrap();
            assert_eq!(row.harness.as_deref(), Some("codex"), "{id}");
            assert_eq!(row.model.as_deref(), Some("gpt-6.3-astra"), "{id}");
            assert_eq!(row.reasoning.as_deref(), Some(level), "{id}");
        }
        assert_eq!(crate::catalog::reasoning_label("hyperfocus"), "Hyperfocus");

        let nova: pacific_proto::Thread = serde_json::from_value(serde_json::json!({
            "id": "nova", "deviceId": "mac", "title": "nova", "archived": false, "createdAt": now,
            "config": { "harness": "nova-code", "model": "nova-2", "reasoning": "high", "sandbox": "network-jail" },
        }))
        .unwrap();
        let state = WorkspaceState {
            threads: vec![nova],
            devices: Vec::new(),
            sessions: Vec::new(),
            spaces: Vec::new(),
        };
        let snapshot = super::derive(
            &state,
            None,
            &DeriveContext {
                self_device_id: "phone",
                now,
                presence: &HashMap::new(),
                change_requests: &[],
                send_states: &HashMap::new(),
                synced: true,
                previous: None,
            },
        );
        let row = snapshot.session("nova").unwrap();
        assert_eq!(row.harness.as_deref(), Some("nova-code"));
        assert_eq!(row.harness_label.as_deref(), Some("nova-code"));
        assert_eq!(row.model.as_deref(), Some("nova-2"));
        assert_eq!(row.reasoning.as_deref(), Some("high"));
    }

    #[test]
    fn delegated_threads_join_the_spawns_with_where_and_what_they_run_on() {
        use crate::subagents::{SubagentOrigin, SubagentState, all_subagents};
        use pacific_proto::{ChildKind, Session, SessionStatus, SessionWaiting, WaitingKind, WaitingOn};
        let now = chrono::Utc::now();
        let thread = |id: &str, device: &str, parent: Option<&str>, kind: Option<ChildKind>| -> pacific_proto::Thread {
            serde_json::from_value(serde_json::json!({
                "id": id, "deviceId": device, "title": id, "archived": false,
                "parentChatId": parent, "childKind": kind, "createdAt": now,
                "config": { "harness": "codex", "model": "gpt-5", "reasoning": null, "sandbox": "workspace-write" },
            }))
            .unwrap()
        };
        let session = |id: &str, device: &str, status: SessionStatus, waiting| Session {
            last_turn_outcome: None,
            terminal_activity: None,
            last_completed_turn: None,
            thread_id: id.into(),
            device_id: device.into(),
            status,
            started_at: Some(now),
            updated_at: now,
            running_subagents: 0,
            background_tasks: Vec::new(),
            waiting,
            blocked_on_wait: false,
        };
        let device = |id: &str, name: &str| -> pacific_proto::Device {
            serde_json::from_value(serde_json::json!({ "id": id, "name": name, "platform": "macos" })).unwrap()
        };
        let mut waits_on = WaitingOn::runtime("t1", WaitingKind::SubagentThread, "Fix the parser");
        waits_on.device_id = Some("mini".into());
        waits_on.harness = Some(pacific_proto::HarnessId::Codex);
        let state = WorkspaceState {
            threads: vec![
                thread("parent", "mac", None, None),
                thread("work", "mini", Some("parent"), Some(ChildKind::Subagent)),
                thread("side", "mac", Some("parent"), Some(ChildKind::Side)),
            ],
            devices: vec![device("mac", "MacBook"), device("mini", "Mac mini")],
            sessions: vec![
                session(
                    "parent",
                    "mac",
                    SessionStatus::Idle,
                    Some(SessionWaiting { since: now, on: vec![waits_on] }),
                ),
                session("work", "mini", SessionStatus::Working, None),
            ],
            spaces: Vec::new(),
        };
        let derive = |state: &WorkspaceState| {
            super::derive(
                state,
                None,
                &DeriveContext {
                    self_device_id: "phone",
                    now,
                    presence: &HashMap::new(),
                    change_requests: &[],
                    send_states: &HashMap::new(),
                    synced: true,
                    previous: None,
                },
            )
        };
        let snapshot = derive(&state);
        let row = snapshot.session("parent").unwrap();
        assert_eq!(row.indicator, ThreadIndicator::Waiting);
        assert_eq!(row.waiting_on, ["Codex · Mac mini · Fix the parser"]);
        let listed = all_subagents(&[], "parent", &snapshot);
        assert_eq!(listed.len(), 1, "the person's side thread isn't one");
        assert_eq!(listed[0].state, SubagentState::Running);
        assert_eq!(
            listed[0].origin,
            SubagentOrigin::Delegated {
                thread_id: "work".into(),
                device_id: "mini".into(),
                device_name: Some("Mac mini".into()),
                harness: Some("codex".into()),
                asks: false,
            }
        );
        let mut state = state;
        state.sessions[1].status = SessionStatus::AwaitingInput;
        let snapshot = derive(&state);
        assert_eq!(snapshot.session("parent").unwrap().indicator, ThreadIndicator::AwaitingInput);
        state.sessions[0].status = SessionStatus::Working;
        state.sessions[0].waiting = None;
        let snapshot = derive(&state);
        assert_eq!(snapshot.session("parent").unwrap().indicator, ThreadIndicator::Working);
        state.sessions[0].blocked_on_wait = true;
        state.sessions[1].status = SessionStatus::Working;
        let snapshot = derive(&state);
        let row = snapshot.session("parent").unwrap();
        assert_eq!(row.indicator, ThreadIndicator::Waiting);
        assert!(row.waiting_on.is_empty() && row.waiting_since_ms.is_some());
    }

    #[test]
    fn spaces_and_their_threads_are_separated_from_regular_threads() {
        use pacific_proto::{Session, SessionStatus, ThreadRole};
        let now = chrono::Utc::now();
        let make = |id: &str, role: Option<ThreadRole>, coord: Option<&str>, space_id: Option<&str>| -> pacific_proto::Thread {
            serde_json::from_value(serde_json::json!({
                "id": id,
                "deviceId": "mac",
                "title": id,
                "spaceId": space_id,
                "archived": false,
                "role": role,
                "goal": role.map(|_| "Ship mobile cleanly"),
                "coordinatorId": coord,
                "createdAt": now,
            }))
            .unwrap()
        };
        let mut lead = make("sp-1", Some(ThreadRole::Coordinator), None, Some("proj"));
        let report = pacific_proto::agent_messages::delegated_message("privatelead", "outside", "Internal");
        lead.last_message_preview = Some(report.chars().take(120).collect());
        lead.last_message_at = Some(now);
        let state = WorkspaceState {
            threads: vec![
                lead,
                make("sp-1-child", None, Some("sp-1"), Some("proj")),
                make("ordinary", None, None, Some("proj")),
            ],
            devices: vec![serde_json::from_value(serde_json::json!({ "id": "mac", "name": "Mac", "platform": "macos" })).unwrap()],
            sessions: vec![Session {
                last_turn_outcome: None,
                terminal_activity: None,
                last_completed_turn: None,
                thread_id: "sp-1-child".into(),
                device_id: "mac".into(),
                status: SessionStatus::Working,
                started_at: Some(now),
                updated_at: now,
                running_subagents: 0,
                background_tasks: Vec::new(),
                waiting: None,
                blocked_on_wait: false,
            }],
            spaces: vec![serde_json::from_value(serde_json::json!({
                "id": "proj", "deviceId": "mac", "path": "/repo", "gitDetected": true, "createdAt": now
            })).unwrap()],
        };
        let snapshot = super::derive(
            &state,
            None,
            &DeriveContext {
                self_device_id: "phone",
                now,
                presence: &HashMap::new(),
                change_requests: &[],
                send_states: &HashMap::new(),
                synced: true,
                previous: None,
            },
        );
        let space_ids: Vec<&str> = snapshot.front.spaces.iter().map(|r| r.id.as_str()).collect();
        let recent_ids: Vec<&str> = snapshot.front.recent.iter().map(|r| r.id.as_str()).collect();
        let proj_ids: Vec<&str> = snapshot.projects[0].sessions.iter().map(|r| r.id.as_str()).collect();
        let lead = snapshot.session("sp-1").unwrap();
        assert!(!lead.unseen && lead.preview.is_none());
        assert!(snapshot.search("privatelead", 10).is_empty());
        assert_eq!(space_ids, ["sp-1"]);
        assert_eq!(recent_ids, ["ordinary"], "spaces and space-owned threads stay out of recent threads");
        assert_eq!(proj_ids, ["ordinary"], "spaces and space-owned threads stay out of project thread groups");
        assert_eq!(snapshot.space_threads("sp-1").len(), 1);
        assert_eq!(snapshot.front.spaces[0].space_thread_count, 1);
        assert_eq!(snapshot.front.spaces[0].indicator, ThreadIndicator::Working);
        assert_eq!(snapshot.front.spaces[0].goal.as_deref(), Some("Ship mobile cleanly"));
    }
}
