use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use pacific_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandEntry, SessionCommandPayload, SessionCommandStatus,
};
use pacific_proto::{
    CohortDisposition, CompletionWake, DelegatedInput, DelegatedStatus, DelegatedTask,
    DelegatedTaskView, DelegationBaseline, DelegationMode, DeliveryState, DoneStatus, HarnessId,
    Session, SessionStatus, Thread, ThreadIsolation, WaitingKind, WaitingOn, WakeItem, WakeKind,
    WakeNotice, delegation,
};

use crate::doc_host::DocHost;
use crate::sessions::SessionsEngine;
use crate::workspace_host::WorkspaceHost;

const RESULT_LIMIT: usize = 12_000;
const KEEP_SETTLED: chrono::Duration = chrono::Duration::days(3);
const KEEP_PER_PARENT: usize = 100;
const HOLDS_MACHINE: chrono::Duration = chrono::Duration::minutes(30);
const STOPPED_CHAT_WINDOW: chrono::Duration = chrono::Duration::minutes(5);
const QUESTION_RETRY: Duration = Duration::from_millis(500);
const MAX_WAKE_TRIES: u32 = 8;

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub coalesce: Duration,
    pub question_grace: Duration,
    pub tick: Duration,
    pub reply_local: Duration,
    pub reply_remote: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            coalesce: Duration::from_millis(1500),
            question_grace: Duration::from_secs(5),
            tick: Duration::from_secs(5),
            reply_local: Duration::from_secs(5),
            reply_remote: Duration::from_secs(120),
        }
    }
}

/// Additive nested-tree metadata passed to [`Delegations::register_nested`].
#[derive(Debug, Clone, Default)]
pub struct NestedTaskMeta {
    pub root_chat_id: Option<String>,
    pub depth: u8,
    pub tree_path: Option<String>,
    pub urgent: bool,
    pub isolation: Option<ThreadIsolation>,
}

#[derive(Debug, Clone)]
pub struct NewTask {
    pub parent_thread_id: String,
    pub parent_turn_id: String,
    pub child_thread_id: String,
    pub target_device_id: String,
    pub message_id: String,
    pub harness: HarnessId,
    pub model: Option<String>,
    pub title: String,
    pub mode: DelegationMode,
    pub completion_wake: CompletionWake,
    pub baseline: DelegationBaseline,
    pub of_space: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopping {
    Turn,
    Everything,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct State {
    tasks: Vec<DelegatedTask>,
    stopped: Vec<(String, String)>,
    stopped_chats: HashMap<String, DateTime<Utc>>,
}

#[derive(Clone)]
pub struct Delegations {
    inner: Arc<Store>,
}

struct Store {
    path: PathBuf,
    state: Mutex<State>,
    changed: tokio::sync::watch::Sender<u64>,
    timing: Mutex<Timing>,
    finalizing: Mutex<HashSet<String>>,
    waking: Mutex<HashSet<String>>,
    backoff: Mutex<HashMap<String, (u32, tokio::time::Instant)>>,
    asked: Mutex<HashMap<String, tokio::time::Instant>>,
    last_live: Mutex<HashMap<String, DateTime<Utc>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Delegations {
    pub fn open(store_root: &Path) -> Self {
        let path = store_root.join("delegated-tasks.json");
        let mut state: State = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(state) => state,
                Err(error) => {
                    let backup = path.with_extension(format!(
                        "json.corrupt.{}",
                        Utc::now().timestamp_millis()
                    ));
                    if let Err(backup_err) = std::fs::copy(&path, &backup) {
                        tracing::error!(%backup_err, "failed to back up corrupt delegated tasks");
                    } else {
                        tracing::error!(
                            %error,
                            backup = %backup.display(),
                            "delegated tasks couldn't be read; backed up and starting over"
                        );
                    }
                    State::default()
                }
            },
            Err(_) => State::default(),
        };
        for task in &mut state.tasks {
            if task.is_open() {
                task.mode = DelegationMode::Async;
            }
        }
        Self {
            inner: Arc::new(Store {
                path,
                state: Mutex::new(state),
                changed: tokio::sync::watch::channel(0).0,
                timing: Mutex::new(Timing::default()),
                finalizing: Mutex::default(),
                waking: Mutex::default(),
                backoff: Mutex::default(),
                asked: Mutex::default(),
                last_live: Mutex::default(),
            }),
        }
    }

    #[doc(hidden)]
    pub fn set_timing(&self, timing: Timing) {
        *lock(&self.inner.timing) = timing;
        self.inner.changed.send_modify(|n| *n += 1);
    }

    #[doc(hidden)]
    pub fn settle_pending_for_eval(
        &self,
        task_id: &str,
        status: DelegatedStatus,
        settled_at: DateTime<Utc>,
    ) -> bool {
        if !status.is_settled() {
            return false;
        }
        self.update(|state| {
            let Some(task) = state.tasks.iter_mut().find(|t| t.task_id == task_id) else {
                return false;
            };
            if task.status.is_settled() || task.delivery_state != DeliveryState::Pending {
                return false;
            }
            task.status = status;
            task.settled_at = Some(settled_at);
            task.updated_at = settled_at;
            task.input = None;
            true
        })
    }

    /// Clears a stopped-descendant spawn guard for `chat_id` (for example on a new user turn).
    pub fn clear_chat_stopped(&self, chat_id: &str) {
        let removed = {
            let mut state = lock(&self.inner.state);
            let removed = state.stopped_chats.remove(chat_id).is_some();
            if removed {
                self.persist_locked(&state);
            }
            removed
        };
        if removed {
            self.inner.changed.send_modify(|n| *n += 1);
        }
    }

    /// Returns `true` if `chat_id` is currently within `STOPPED_CHAT_WINDOW` or if
    /// `(chat_id, current_turn)` has been marked stopped.
    pub fn is_chat_stopped(&self, chat_id: &str, current_turn: Option<&str>) -> bool {
        let now = Utc::now();
        let state = lock(&self.inner.state);
        if state
            .stopped_chats
            .get(chat_id)
            .is_some_and(|at| now - *at < STOPPED_CHAT_WINDOW)
        {
            return true;
        }
        if let Some(turn) = current_turn
            && state
                .stopped
                .iter()
                .any(|(c, t)| c == chat_id && t == turn)
        {
            return true;
        }
        false
    }

    fn timing(&self) -> Timing {
        *lock(&self.inner.timing)
    }

    fn persist_locked(&self, state: &State) {
        let written = serde_json::to_vec(state)
            .map_err(std::io::Error::other)
            .and_then(|bytes| {
                use std::io::Write as _;
                let tmp = self.inner.path.with_extension(format!(
                    "json.{}.tmp",
                    uuid::Uuid::new_v4().simple()
                ));
                let result = (|| {
                    let mut file = std::fs::File::create(&tmp)?;
                    file.write_all(&bytes)?;
                    file.sync_all()?;
                    drop(file);
                    std::fs::rename(&tmp, &self.inner.path)
                })();
                if result.is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
                result
            });
        if let Err(error) = written {
            tracing::error!(%error, "delegated tasks weren't saved");
        }
    }

    fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let out = {
            let mut state = lock(&self.inner.state);
            let out = change(&mut state);
            prune(&mut state);
            self.persist_locked(&state);
            out
        };
        self.inner.changed.send_modify(|n| *n += 1);
        out
    }

    /// Public read-only wake query delegating directly to `select_ready_results`.
    pub fn evaluate_wake_decision(
        &self,
        parent: &str,
        coalesce: Duration,
        now: DateTime<Utc>,
    ) -> WakeDecision {
        let all_tasks = self.all_tasks();
        match select_ready_results(&all_tasks, parent, coalesce, now) {
            InternalWakeDecision::Idle => WakeDecision::Idle,
            InternalWakeDecision::WaitFor(d) => WakeDecision::WaitFor(d),
            InternalWakeDecision::Deliver(tasks) => {
                WakeDecision::Deliver(tasks.into_iter().map(|t| t.task_id).collect())
            }
        }
    }

    fn update_task<T>(&self, task_id: &str, change: impl FnOnce(&mut DelegatedTask) -> T) -> Option<T> {
        self.update(|state| {
            let task = state.tasks.iter_mut().find(|t| t.task_id == task_id)?;
            task.updated_at = Utc::now();
            Some(change(task))
        })
    }

    pub fn register(&self, new: NewTask) -> Result<DelegatedTask, String> {
        self.register_nested(new, NestedTaskMeta::default())
    }

    pub fn register_nested(&self, new: NewTask, meta: NestedTaskMeta) -> Result<DelegatedTask, String> {
        self.update(|state| {
            let now = Utc::now();
            if state
                .stopped_chats
                .get(&new.parent_thread_id)
                .is_some_and(|at| now - *at < STOPPED_CHAT_WINDOW)
            {
                return Err("This chat was stopped: it starts no more work".to_owned());
            }
            let turn = (new.parent_thread_id.clone(), new.parent_turn_id.clone());
            if state.stopped.contains(&turn) {
                return Err("This turn was stopped: it starts no more work".to_owned());
            }
            for old in state.tasks.iter_mut().filter(|t| {
                t.parent_thread_id == new.parent_thread_id && t.child_thread_id == new.child_thread_id && t.holds_parent()
            }) {
                old.delivery_state = DeliveryState::Disposed;
                old.updated_at = now;
                if !old.status.is_settled() {
                    old.status = DelegatedStatus::Cancelled;
                    old.settled_at = Some(now);
                }
            }
            let task = DelegatedTask {
                task_id: uuid::Uuid::new_v4().to_string(),
                parent_thread_id: new.parent_thread_id,
                parent_turn_id: new.parent_turn_id,
                child_thread_id: new.child_thread_id,
                target_device_id: new.target_device_id,
                message_id: new.message_id,
                harness: new.harness,
                model: new.model,
                title: new.title,
                mode: new.mode,
                status: DelegatedStatus::Queued,
                completion_wake: new.completion_wake,
                delivery_state: DeliveryState::Pending,
                delivery_message_id: None,
                baseline: new.baseline,
                saw_active: false,
                created_at: now,
                updated_at: now,
                settled_at: None,
                result: None,
                input: None,
                of_space: new.of_space,
                root_chat_id: meta.root_chat_id,
                depth: meta.depth,
                tree_path: meta.tree_path,
                urgent: meta.urgent,
                progress_note: None,
                isolation: meta.isolation,
            };
            state.tasks.push(task.clone());
            Ok(task)
        })
    }

    pub fn of_parent(&self, parent: &str) -> Vec<DelegatedTask> {
        lock(&self.inner.state)
            .tasks
            .iter()
            .filter(|t| t.parent_thread_id == parent)
            .cloned()
            .collect()
    }

    pub fn views(&self, parent: &str, sessions: &[Session]) -> Vec<DelegatedTaskView> {
        let now = Utc::now();
        let stopped = lock(&self.inner.state).stopped.clone();
        self.of_parent(parent)
            .into_iter()
            .map(|task| DelegatedTaskView {
                cohort: if !task.of_space
                    && stopped.contains(&(task.parent_thread_id.clone(), task.parent_turn_id.clone()))
                {
                    CohortDisposition::Stopped
                } else {
                    CohortDisposition::Open
                },
                unreachable: task.is_open()
                    && task.status != DelegatedStatus::Queued
                    && row_of(sessions, &task)
                        .is_none_or(|row| pacific_proto::view::session_stale(row, now)),
                task,
            })
            .collect()
    }

    fn owned(&self, parent: &str, task_id: &str) -> Option<DelegatedTask> {
        self.of_parent(parent).into_iter().find(|t| t.task_id == task_id)
    }

    pub fn cancel(&self, parent: &str, task_id: &str) -> Option<DelegatedTask> {
        self.owned(parent, task_id)?;
        self.update_task(task_id, |task| {
            let before = task.clone();
            if !task.status.is_settled() {
                task.status = DelegatedStatus::Cancelled;
                task.settled_at = Some(Utc::now());
            }
            task.delivery_state = DeliveryState::Acknowledged;
            before
        })
    }

    pub fn discard(&self, parent: &str, task_id: &str) -> bool {
        self.owned(parent, task_id).is_some()
            && self.update(|state| {
                let before = state.tasks.len();
                state.tasks.retain(|t| t.task_id != task_id);
                state.tasks.len() != before
            })
    }

    pub fn make_async(&self, parent: &str, task_id: &str) -> bool {
        self.owned(parent, task_id).is_some()
            && self
                .update_task(task_id, |task| task.mode = DelegationMode::Async)
                .is_some()
    }

    pub fn acknowledge(&self, parent: &str, task_id: &str, status: Option<DelegatedStatus>) -> bool {
        self.owned(parent, task_id).is_some()
            && self
                .update_task(task_id, |task| {
                    if !task.status.is_settled() {
                        task.status = status.filter(|s| s.is_settled()).unwrap_or(DelegatedStatus::Completed);
                        task.settled_at = Some(Utc::now());
                    }
                    if task.delivery_state == DeliveryState::Pending {
                        task.delivery_state = DeliveryState::Acknowledged;
                    }
                })
                .is_some()
    }

    pub fn stop_parent(
        &self,
        parent: &str,
        current_turn: Option<&str>,
        stopping: Stopping,
    ) -> Vec<DelegatedTask> {
        let stops = |t: &DelegatedTask| {
            t.parent_thread_id == parent && t.holds_parent() && (stopping == Stopping::Everything || !t.of_space)
        };
        let held = current_turn.is_some() || lock(&self.inner.state).tasks.iter().any(stops);
        if !held {
            return Vec::new();
        }
        self.update(|state| {
            let now = Utc::now();
            let mut turns: HashSet<String> = current_turn.map(str::to_owned).into_iter().collect();
            let mut open = Vec::new();
            for task in state.tasks.iter_mut().filter(|t| stops(t)) {
                turns.insert(task.parent_turn_id.clone());
                if task.is_open() {
                    open.push(task.clone());
                    task.status = DelegatedStatus::Cancelled;
                    task.settled_at = Some(now);
                }
                task.delivery_state = DeliveryState::Disposed;
                task.updated_at = now;
            }
            for turn in turns {
                let key = (parent.to_owned(), turn);
                if !state.stopped.contains(&key) {
                    state.stopped.push(key);
                }
            }
            open
        })
    }

    /// Performs a cycle-safe breadth-first walk starting at `root_or_parent` across both
    /// `all_threads` (`parent_thread_id`) and tracked delegation tasks, cancels every open
    /// cohort/task in the subtree, and returns every descendant `thread_id` to interrupt.
    pub fn stop_tree_cascade(
        &self,
        root_or_parent: &str,
        all_threads: &[Thread],
        current_turn: Option<&str>,
    ) -> Vec<String> {
        let (descendants, dirty) = {
            let mut state = lock(&self.inner.state);
            let now = Utc::now();
            let mut visited: HashSet<String> = HashSet::new();
            let mut queue: VecDeque<String> = VecDeque::new();
            let mut descendants: Vec<String> = Vec::new();
            let mut dirty = false;

            visited.insert(root_or_parent.to_owned());
            queue.push_back(root_or_parent.to_owned());

            while let Some(node) = queue.pop_front() {
                for thread in all_threads {
                    if thread.parent_thread_id.as_deref() == Some(node.as_str())
                        && visited.insert(thread.id.clone())
                    {
                        descendants.push(thread.id.clone());
                        queue.push_back(thread.id.clone());
                    }
                }
                for task in &state.tasks {
                    if task.delivery_state != DeliveryState::Disposed
                        && task.parent_thread_id == node
                        && visited.insert(task.child_thread_id.clone())
                    {
                        descendants.push(task.child_thread_id.clone());
                        queue.push_back(task.child_thread_id.clone());
                    }
                }
            }

            let mut stop_nodes: Vec<(&str, Option<&str>)> =
                Vec::with_capacity(1 + descendants.len());
            stop_nodes.push((root_or_parent, current_turn));
            for id in &descendants {
                stop_nodes.push((id.as_str(), None));
            }

            let mut extra_stopped: Vec<(String, String)> = Vec::new();
            for (node, node_turn) in stop_nodes {
                let mut turns: HashSet<String> = node_turn.map(str::to_owned).into_iter().collect();
                for task in state
                    .tasks
                    .iter_mut()
                    .filter(|t| t.parent_thread_id == node && t.holds_parent())
                {
                    turns.insert(task.parent_turn_id.clone());
                    // Prevent a cancelled descendant from spawning grandchildren mid-turn.
                    extra_stopped.push((task.child_thread_id.clone(), task.message_id.clone()));
                    if task.is_open() {
                        task.status = DelegatedStatus::Cancelled;
                        task.settled_at = Some(now);
                    }
                    task.delivery_state = DeliveryState::Disposed;
                    task.updated_at = now;
                    dirty = true;
                }
                for turn in turns {
                    let key = (node.to_owned(), turn);
                    if !state.stopped.contains(&key) {
                        state.stopped.push(key);
                        dirty = true;
                    }
                }
            }
            for key in extra_stopped {
                if !state.stopped.contains(&key) {
                    state.stopped.push(key);
                    dirty = true;
                }
            }
            // Mark every stopped descendant (including leaves with no held children) so an
            // in-flight turn cannot race and spawn grandchildren after cancellation.
            for id in &descendants {
                let already_stopped = state
                    .stopped_chats
                    .get(id)
                    .is_some_and(|at| now - *at < STOPPED_CHAT_WINDOW);
                if !already_stopped {
                    state.stopped_chats.insert(id.clone(), now);
                    dirty = true;
                }
            }

            if dirty {
                prune(&mut state);
                self.persist_locked(&state);
            }
            (descendants, dirty)
        };
        if dirty {
            self.inner.changed.send_modify(|n| *n += 1);
        }
        descendants
    }

    /// Updates the non-waking `progress_note` on the latest held/matching task for `child_chat_id`.
    pub fn set_task_progress_note(&self, child_chat_id: &str, note: Option<String>) -> bool {
        self.update(|state| {
            let Some(task) = state
                .tasks
                .iter_mut()
                .rev()
                .find(|t| t.child_thread_id == child_chat_id && t.holds_parent())
            else {
                return false;
            };
            task.progress_note = note;
            task.updated_at = Utc::now();
            true
        })
    }

    /// Returns all tasks belonging to `root_chat_id`'s delegation subtree (via `root_chat_id`
    /// or cycle-safe BFS over `parent_thread_id -> child_thread_id`).
    pub fn subtree_tasks(&self, root_chat_id: &str) -> Vec<DelegatedTask> {
        let state = lock(&self.inner.state);
        let mut reachable: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        reachable.insert(root_chat_id.to_owned());
        queue.push_back(root_chat_id.to_owned());
        while let Some(node) = queue.pop_front() {
            for task in &state.tasks {
                if task.parent_thread_id == node && reachable.insert(task.child_thread_id.clone()) {
                    queue.push_back(task.child_thread_id.clone());
                }
            }
        }
        state
            .tasks
            .iter()
            .filter(|t| {
                t.root_chat_id.as_deref() == Some(root_chat_id)
                    || reachable.contains(&t.parent_thread_id)
            })
            .cloned()
            .collect()
    }

    fn all_tasks(&self) -> Vec<DelegatedTask> {
        lock(&self.inner.state).tasks.clone()
    }

    pub fn waiting_on(&self, parent: &str) -> Option<Vec<WaitingOn>> {
        let state = lock(&self.inner.state);
        let mut held = state
            .tasks
            .iter()
            .filter(|t| t.parent_thread_id == parent && t.holds_parent() && !t.of_space)
            .peekable();
        held.peek()?;
        Some(
            held.filter(|t| t.is_open())
                .map(|t| WaitingOn {
                    id: t.task_id.clone(),
                    kind: WaitingKind::SubagentThread,
                    label: t.title.clone(),
                    child_thread_id: Some(t.child_thread_id.clone()),
                    device_id: Some(t.target_device_id.clone()),
                    harness: Some(t.harness),
                    started_at: Some(t.created_at),
                })
                .collect(),
        )
    }

    fn parents(&self) -> HashSet<String> {
        lock(&self.inner.state)
            .tasks
            .iter()
            .filter(|t| t.holds_parent())
            .map(|t| t.parent_thread_id.clone())
            .collect()
    }

    fn held(&self) -> Vec<DelegatedTask> {
        lock(&self.inner.state)
            .tasks
            .iter()
            .filter(|t| t.holds_parent())
            .cloned()
            .collect()
    }

    pub fn parents_expecting(&self, now: DateTime<Utc>) -> usize {
        let last_live = lock(&self.inner.last_live);
        lock(&self.inner.state)
            .tasks
            .iter()
            .filter(|t| {
                let fresh_at = last_live
                    .get(&t.task_id)
                    .copied()
                    .map_or(t.updated_at, |seen| t.updated_at.max(seen));
                t.holds_parent() && now - fresh_at < HOLDS_MACHINE
            })
            .map(|t| t.parent_thread_id.as_str())
            .collect::<HashSet<_>>()
            .len()
    }
}

fn prune(state: &mut State) {
    let cutoff = Utc::now() - KEEP_SETTLED;
    state.tasks.retain(|t| t.holds_parent() || t.updated_at > cutoff);
    let mut kept: HashMap<String, usize> = HashMap::new();
    let mut keep: Vec<bool> = state
        .tasks
        .iter()
        .rev()
        .map(|t| {
            let n = kept.entry(t.parent_thread_id.clone()).or_default();
            *n += 1;
            t.holds_parent() || *n <= KEEP_PER_PARENT
        })
        .collect();
    keep.reverse();
    let mut keep = keep.into_iter();
    state.tasks.retain(|_| keep.next().unwrap_or(true));
    let len = state.stopped.len();
    if len > 500 {
        state.stopped.drain(..len - 500);
    }
    let stop_cutoff = Utc::now() - STOPPED_CHAT_WINDOW;
    state.stopped_chats.retain(|_, at| *at >= stop_cutoff);
}

fn row_of<'a>(sessions: &'a [Session], task: &DelegatedTask) -> Option<&'a Session> {
    sessions
        .iter()
        .find(|s| s.thread_id == task.child_thread_id && s.device_id == task.target_device_id)
}

pub fn baseline_of(sessions: &[Session], thread: &Thread) -> DelegationBaseline {
    sessions
        .iter()
        .find(|s| s.thread_id == thread.id && s.device_id == thread.device_id)
        .map(|s| DelegationBaseline {
            last_completed_turn: s.last_completed_turn.clone(),
            last_outcome_at: s.last_turn_outcome.map(|o| o.finished_at),
        })
        .unwrap_or_default()
}

fn evidence(task: &DelegatedTask, row: Option<&Session>, now: DateTime<Utc>) -> Option<DelegatedStatus> {
    let row = row?;
    if pacific_proto::view::session_stale(row, now) {
        return None;
    }
    let outcome = row
        .last_turn_outcome
        .filter(|o| task.baseline.last_outcome_at != Some(o.finished_at));
    match row.status {
        SessionStatus::Working => Some(DelegatedStatus::Running),
        SessionStatus::AwaitingInput => Some(DelegatedStatus::AwaitingInput),
        SessionStatus::Errored => (outcome.is_some() || task.saw_active).then_some(DelegatedStatus::Failed),
        SessionStatus::Idle if row.waiting.is_some() => pacific_proto::view::waiting(Some(row), now)
            .is_some()
            .then_some(DelegatedStatus::Running),
        SessionStatus::Idle => {
            if row.last_completed_turn.is_some() && row.last_completed_turn != task.baseline.last_completed_turn {
                return Some(DelegatedStatus::Completed);
            }
            let outcome = outcome?;
            match outcome.status {
                DoneStatus::Interrupted if outcome.resumes => None,
                DoneStatus::Interrupted => Some(DelegatedStatus::Cancelled),
                DoneStatus::Errored => Some(DelegatedStatus::Failed),
                DoneStatus::Completed => None,
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Supervisor {
    pub(crate) tasks: Delegations,
    pub(crate) sessions: SessionsEngine,
    pub(crate) doc_host: DocHost,
    pub(crate) workspace: WorkspaceHost,
}

impl Supervisor {
    pub(crate) fn spawn(self) {
        let host = self.doc_host.clone();
        host.spawn_worker(self.run());
    }

    async fn run(self) {
        let mut rows = self.workspace.merged_sessions_watch(self.sessions.watch_sessions());
        let mut threads = self.workspace.watch_threads();
        let mut changed = self.tasks.inner.changed.subscribe();
        let mut wake = pacific_sync::wake::subscribe();
        let mut known: HashSet<String> = HashSet::new();
        self.redeliver().await;
        loop {
            let sessions = rows.borrow_and_update().clone();
            let thread_rows = threads.borrow_and_update().clone();
            changed.borrow_and_update();
            let next = self.look(&sessions, &thread_rows).await;
            let parents = self.tasks.parents();
            for parent in known.union(&parents) {
                self.sessions.refresh_delegated(parent);
            }
            known = parents;
            let beat_in = self
                .sessions
                .heartbeat_and_next_in(known.iter().map(String::as_str));
            let wake_in = match (next, beat_in) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let tick = async {
                match wake_in {
                    None => std::future::pending().await,
                    Some(delay) => tokio::time::sleep(delay).await,
                }
            };
            tokio::select! {
                changed = rows.changed() => if changed.is_err() { return },
                changed = threads.changed() => if changed.is_err() { return },
                changed = changed.changed() => if changed.is_err() { return },
                _ = wake.recv(), if !known.is_empty() => {}
                () = tick => {}
            }
        }
    }

    async fn redeliver(&self) {
        for task in self.tasks.held() {
            let Some(message) = task
                .delivery_message_id
                .clone()
                .filter(|_| task.delivery_state == DeliveryState::Delivered)
            else {
                continue;
            };
            let there = self
                .doc_host
                .open(&task.parent_thread_id)
                .ok()
                .and_then(|handle| handle.doc().read_entries_shared().ok())
                .is_some_and(|entries| entries.iter().any(|e| e.id == message));
            self.tasks.update_task(&task.task_id, |task| {
                task.delivery_state = if there {
                    DeliveryState::Acknowledged
                } else {
                    DeliveryState::Pending
                };
            });
        }
    }

    async fn look(&self, sessions: &[Session], threads: &[Thread]) -> Option<Duration> {
        let now = Utc::now();
        let mut next: Option<Duration> = None;
        for parent in self.tasks.parents() {
            let archived = threads.iter().find(|c| c.id == parent).is_some_and(|c| c.archived);
            if archived || self.workspace.thread_deleted(&parent) {
                for task in self.tasks.stop_parent(&parent, None, Stopping::Everything) {
                    if archived || !task.of_space {
                        interrupt(&self.doc_host, &task.child_thread_id);
                    }
                }
            }
        }
        for task in self.tasks.held().into_iter().filter(DelegatedTask::is_open) {
            let child = threads.iter().find(|c| c.id == task.child_thread_id);
            let gone = match child {
                Some(child) if child.archived => Some("The person archived this thread."),
                None if self.workspace.thread_deleted(&task.child_thread_id) => Some("This thread was deleted."),
                _ => None,
            };
            if let Some(why) = gone {
                self.settle(&task.task_id, DelegatedStatus::Cancelled, Some(why.to_owned()));
                continue;
            }
            let device = child
                .map(|c| c.device_id.clone())
                .filter(|device| *device != task.target_device_id);
            if let Some(device) = device {
                self.tasks.update_task(&task.task_id, |task| task.target_device_id = device);
                continue;
            }
            let Some(status) = evidence(&task, row_of(sessions, &task), now) else {
                continue;
            };
            if status.is_settled() {
                self.finalize(task, status);
                continue;
            }
            lock(&self.tasks.inner.last_live).insert(task.task_id.clone(), now);
            if status != task.status || (!task.saw_active && status == DelegatedStatus::Running) {
                self.tasks.update_task(&task.task_id, |task| {
                    task.status = status;
                    task.saw_active = true;
                    if status != DelegatedStatus::AwaitingInput {
                        task.input = None;
                    }
                });
                if status != DelegatedStatus::AwaitingInput {
                    lock(&self.tasks.inner.asked).remove(&task.task_id);
                }
            }
            if status == DelegatedStatus::AwaitingInput && !self.note_question(&task) {
                next = Some(QUESTION_RETRY);
            }
        }
        let open_ids: HashSet<String> = self
            .tasks
            .held()
            .into_iter()
            .filter(DelegatedTask::is_open)
            .map(|t| t.task_id)
            .collect();
        lock(&self.tasks.inner.last_live).retain(|id, _| open_ids.contains(id));
        for parent in self.tasks.parents() {
            if let Some(due) = self.wake(&parent) {
                next = Some(next.map_or(due, |n| n.min(due)));
            }
        }
        next
    }

    fn settle(&self, task_id: &str, status: DelegatedStatus, result: Option<String>) {
        lock(&self.tasks.inner.asked).remove(task_id);
        self.tasks.update_task(task_id, |task| {
            if task.status.is_settled() {
                return;
            }
            task.status = status;
            task.settled_at = Some(Utc::now());
            task.result = result;
            task.input = None;
        });
    }

    fn finalize(&self, task: DelegatedTask, status: DelegatedStatus) {
        if !lock(&self.tasks.inner.finalizing).insert(task.task_id.clone()) {
            return;
        }
        let this = self.clone();
        self.doc_host.spawn_worker(async move {
            let local = task.target_device_id == this.doc_host.device_id();
            let timing = this.tasks.timing();
            let limit = if local { timing.reply_local } else { timing.reply_remote };
            let deadline = tokio::time::Instant::now() + limit;
            let mut pause = Duration::from_millis(50);
            let reply = loop {
                let read = read_reply(&this.doc_host, &task);
                match read {
                    Reply::Said(text) => break Some(text),
                    Reply::Nothing if status != DelegatedStatus::Completed => break None,
                    _ if tokio::time::Instant::now() + pause >= deadline => {
                        if matches!(read, Reply::NotSent) && local {
                            this.rebase(&task);
                            lock(&this.tasks.inner.finalizing).remove(&task.task_id);
                            return;
                        }
                        break None;
                    }
                    _ => {}
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(Duration::from_secs(15));
            };
            this.settle(&task.task_id, status, reply);
            lock(&this.tasks.inner.finalizing).remove(&task.task_id);
        });
    }

    fn rebase(&self, task: &DelegatedTask) {
        let sessions = self.workspace.merged_sessions(&self.sessions.watch_sessions());
        let baseline = row_of(&sessions, task).map(|s| DelegationBaseline {
            last_completed_turn: s.last_completed_turn.clone(),
            last_outcome_at: s.last_turn_outcome.map(|o| o.finished_at),
        });
        if let Some(baseline) = baseline {
            self.tasks.update_task(&task.task_id, |task| {
                task.baseline = baseline;
                task.saw_active = false;
            });
        }
    }

    fn note_question(&self, task: &DelegatedTask) -> bool {
        let Some((request_id, questions)) = open_question(&self.doc_host, &task.child_thread_id) else {
            return false;
        };
        if pacific_proto::is_approval(&questions) {
            return true;
        }
        if task.input.as_ref().is_some_and(|input| input.request_id == request_id) {
            return true;
        }
        lock(&self.tasks.inner.asked).insert(task.task_id.clone(), tokio::time::Instant::now());
        self.tasks.update_task(&task.task_id, |task| {
            task.input = Some(DelegatedInput {
                request_id,
                message_id: None,
            });
        });
        true
    }

    fn wake(&self, parent: &str) -> Option<Duration> {
        if self.sessions.turn_in_flight(parent) || lock(&self.tasks.inner.waking).contains(parent) {
            return None;
        }
        let now = tokio::time::Instant::now();
        if let Some((_, at)) = lock(&self.tasks.inner.backoff).get(parent)
            && *at > now
        {
            return Some(*at - now);
        }
        let timing = self.tasks.timing();
        let all_tasks = self.tasks.all_tasks();
        let held: Vec<DelegatedTask> = all_tasks
            .iter()
            .filter(|t| t.parent_thread_id == parent && t.holds_parent())
            .cloned()
            .collect();
        match select_ready_results(&all_tasks, parent, timing.coalesce, Utc::now()) {
            InternalWakeDecision::Deliver(results) => {
                self.deliver(parent, WakeKind::Results, results, held);
                return None;
            }
            InternalWakeDecision::WaitFor(delay) => return Some(delay),
            InternalWakeDecision::Idle => {}
        }
        let mut due: Option<Duration> = None;
        let asked = lock(&self.tasks.inner.asked).clone();
        let questions: Vec<DelegatedTask> = held
            .iter()
            .filter(|t| t.is_open() && t.input.as_ref().is_some_and(|i| i.message_id.is_none()))
            .filter(|t| {
                if t.urgent {
                    return true;
                }
                match asked.get(&t.task_id) {
                    Some(at) if at.elapsed() < timing.question_grace => {
                        let left = timing.question_grace - at.elapsed();
                        due = Some(due.map_or(left, |d| d.min(left)));
                        false
                    }
                    _ => true,
                }
            })
            .cloned()
            .collect();
        if !questions.is_empty() {
            self.deliver(parent, WakeKind::Question, questions, held);
            return None;
        }
        due
    }

    fn deliver(&self, parent: &str, kind: WakeKind, tasks: Vec<DelegatedTask>, held: Vec<DelegatedTask>) {
        lock(&self.tasks.inner.waking).insert(parent.to_owned());
        let message_id = format!("delegated-{}", uuid::Uuid::new_v4());
        let told: HashSet<&str> = tasks.iter().map(|t| t.task_id.as_str()).collect();
        let open: Vec<&DelegatedTask> = held
            .iter()
            .filter(|t| t.is_open() && (kind == WakeKind::Question || !told.contains(t.task_id.as_str())))
            .collect();
        let notice = WakeNotice {
            kind,
            tasks: tasks.iter().map(wake_item).collect(),
            open: open.len(),
            opening: false,
        };
        let body = match kind {
            WakeKind::Results => {
                let goal = self.workspace.thread(parent).ok().flatten().and_then(|thread| thread.goal);
                results_body(&tasks, &open, goal.as_deref())
            }
            WakeKind::Question => questions_body(&self.doc_host, &tasks),
        };
        let text = delegation::wake_message(&notice, &body);
        for task in &tasks {
            self.tasks.update_task(&task.task_id, |task| match kind {
                WakeKind::Results => {
                    task.delivery_state = DeliveryState::Delivered;
                    task.delivery_message_id = Some(message_id.clone());
                }
                WakeKind::Question => {
                    if let Some(input) = task.input.as_mut() {
                        input.message_id = Some(message_id.clone());
                    }
                }
            });
        }
        let this = self.clone();
        let parent = parent.to_owned();
        self.doc_host.spawn_worker(async move {
            let sent = this.doc_host.deliver_wake(&parent, &message_id, &text).await;
            let sent = match sent {
                Ok(true) => true,
                Ok(false) => {
                    let mut backoff = lock(&this.tasks.inner.backoff);
                    let tries = backoff.get(&parent).map_or(0, |(tries, _)| *tries);
                    let next = tokio::time::Instant::now() + this.tasks.timing().tick;
                    backoff.insert(parent.clone(), (tries, next));
                    false
                }
                Err(error) => {
                    tracing::warn!(thread = %parent, %error, "delegated results weren't delivered");
                    let mut backoff = lock(&this.tasks.inner.backoff);
                    let tries = backoff.get(&parent).map_or(1, |(tries, _)| tries + 1);
                    let wait = Duration::from_secs(2u64 << tries.min(7));
                    backoff.insert(parent.clone(), (tries, tokio::time::Instant::now() + wait));
                    tries >= MAX_WAKE_TRIES
                }
            };
            if sent {
                lock(&this.tasks.inner.backoff).remove(&parent);
            }
            for task in &tasks {
                this.tasks.update_task(&task.task_id, |task| match kind {
                    WakeKind::Results if task.delivery_state != DeliveryState::Delivered => {}
                    WakeKind::Results if sent => task.delivery_state = DeliveryState::Acknowledged,
                    WakeKind::Results => {
                        task.delivery_state = DeliveryState::Pending;
                        task.delivery_message_id = None;
                    }
                    WakeKind::Question => {
                        if !sent && let Some(input) = task.input.as_mut() {
                            input.message_id = None;
                        }
                    }
                });
            }
            lock(&this.tasks.inner.waking).remove(&parent);
            this.tasks.inner.changed.send_modify(|n| *n += 1);
        });
    }
}

/// Public read-only wake evaluation outcome returned by [`Delegations::evaluate_wake_decision`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeDecision {
    Idle,
    WaitFor(Duration),
    Deliver(Vec<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum InternalWakeDecision {
    Deliver(Vec<DelegatedTask>),
    WaitFor(Duration),
    Idle,
}

pub(crate) fn is_urgent_wake(task: &DelegatedTask) -> bool {
    task.urgent
        || matches!(
            task.status,
            DelegatedStatus::Failed | DelegatedStatus::Cancelled | DelegatedStatus::AwaitingInput
        )
}

pub(crate) fn has_open_descendants(all_tasks: &[DelegatedTask], root_child_chat_id: &str) -> bool {
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    visited.insert(root_child_chat_id.to_owned());
    queue.push_back(root_child_chat_id.to_owned());
    while let Some(node) = queue.pop_front() {
        for task in all_tasks {
            if task.parent_thread_id != node {
                continue;
            }
            if task.is_open() {
                return true;
            }
            if visited.insert(task.child_thread_id.clone()) {
                queue.push_back(task.child_thread_id.clone());
            }
        }
    }
    false
}

pub(crate) fn select_ready_results(
    all_tasks: &[DelegatedTask],
    parent: &str,
    coalesce: Duration,
    now: DateTime<Utc>,
) -> InternalWakeDecision {
    let held: Vec<&DelegatedTask> = all_tasks
        .iter()
        .filter(|t| t.parent_thread_id == parent && t.holds_parent())
        .collect();
    let open_turns: HashSet<&str> = held
        .iter()
        .filter(|t| t.is_open())
        .map(|t| t.parent_turn_id.as_str())
        .collect();

    let mut cohort_has_open_desc: HashMap<&str, bool> = HashMap::new();
    for task in &held {
        if has_open_descendants(all_tasks, &task.child_thread_id) {
            cohort_has_open_desc.insert(task.parent_turn_id.as_str(), true);
        }
    }

    let results: Vec<DelegatedTask> = held
        .iter()
        .copied()
        .filter(|t| t.status.is_settled() && t.delivery_state == DeliveryState::Pending)
        .filter(|t| match t.completion_wake {
            CompletionWake::Always | CompletionWake::Any => true,
            CompletionWake::SettledOnly => !open_turns.contains(t.parent_turn_id.as_str()),
            CompletionWake::Tree => {
                !open_turns.contains(t.parent_turn_id.as_str())
                    && !cohort_has_open_desc
                        .get(t.parent_turn_id.as_str())
                        .copied()
                        .unwrap_or(false)
            }
        })
        .cloned()
        .collect();

    if results.is_empty() {
        return InternalWakeDecision::Idle;
    }

    let bypass_coalesce = results
        .iter()
        .any(|t| is_urgent_wake(t) || t.completion_wake == CompletionWake::Any);
    if bypass_coalesce {
        return InternalWakeDecision::Deliver(results);
    }

    let latest = results
        .iter()
        .map(|t| t.settled_at.unwrap_or(t.updated_at))
        .max();
    let since = latest.map_or(coalesce, |at| (now - at).to_std().unwrap_or_default());
    if since < coalesce {
        InternalWakeDecision::WaitFor(coalesce - since)
    } else {
        InternalWakeDecision::Deliver(results)
    }
}

pub(crate) fn interrupt(doc_host: &DocHost, child: &str) {
    if let Err(error) = doc_host.queue_command(child, SessionCommandPayload::Interrupt {}) {
        tracing::warn!(thread = %child, %error, "a delegated thread couldn't be stopped");
    }
}

fn wake_item(task: &DelegatedTask) -> WakeItem {
    WakeItem {
        task_id: task.task_id.clone(),
        thread_id: task.child_thread_id.clone(),
        device_id: task.target_device_id.clone(),
        title: task.title.clone(),
        harness: task.harness,
        status: task.status,
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn results_body(tasks: &[DelegatedTask], open: &[&DelegatedTask], goal: Option<&str>) -> String {
    let of_space = tasks.iter().all(|t| t.of_space);
    let mut body = if of_space {
        format!(
            "{} reported. This is Pacific, not the person: nobody wrote this message. Each result below is the \
             thread's own final reply, quoted. Check it against what you asked for before you rely on it.\n",
            plural(tasks.len(), "thread", "threads")
        )
    } else {
        format!(
            "{} you delegated settled. This is Pacific, not the person: nobody wrote this message. \
             Each result below is the child thread's own final reply, quoted.\n",
            plural(tasks.len(), "task", "tasks")
        )
    };
    if let Some(goal) = goal.map(str::trim).filter(|goal| of_space && !goal.is_empty()) {
        body.push_str(&format!("\nThe space's goal: {}\n", delegation::quoted_result(goal)));
    }
    for task in tasks {
        let status = match task.status {
            DelegatedStatus::Failed => "failed",
            DelegatedStatus::Cancelled => "stopped before it finished",
            _ => "completed",
        };
        body.push_str(&format!(
            "\n<result task=\"{}\" thread=\"{}\" status=\"{status}\" title=\"{}\">\n",
            task.task_id,
            task.child_thread_id,
            delegation::quoted_result(&task.title).replace('"', "'"),
        ));
        match task.result.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
            Some(result) => body.push_str(&delegation::quoted_result(&clip(result))),
            None => body.push_str("(No reply could be read. Use read_thread on that thread.)"),
        }
        body.push_str("\n</result>\n");
    }
    if open.is_empty() {
        body.push_str(if of_space {
            "\nNone of your threads is working on something you're waiting for. Carry on. `reply` if this changes something for the person, or `stay_silent`."
        } else {
            "\nNothing you delegated is still running. Carry on, and finish with your reply to the person."
        });
    } else {
        body.push_str(&format!(
            "\nStill running: {}. Carry on with what you have, or end your turn: you're woken when they settle.",
            open.iter()
                .map(|t| format!("{} ({})", delegation::quoted_result(&t.title), t.task_id))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        if of_space {
            body.push_str(" `reply` only if this changes something for the person; otherwise `stay_silent`.");
        }
    }
    body
}

fn questions_body(doc_host: &DocHost, tasks: &[DelegatedTask]) -> String {
    let how = if tasks.iter().all(|t| t.of_space) { "with `reply`" } else { "in your reply" };
    let mut body = format!(
        "A thread you delegated to asks something before it can go on. This is Pacific, not the person. \
         Answer with respond_to_input if you can from what you know; if only the person can, ask them \
         {how} and end your turn (they may answer it in that thread themselves).\n"
    );
    for task in tasks {
        let Some((request_id, questions)) = open_question(doc_host, &task.child_thread_id) else {
            continue;
        };
        body.push_str(&format!(
            "\n<result task=\"{}\" thread=\"{}\" request=\"{request_id}\" title=\"{}\">\n",
            task.task_id,
            task.child_thread_id,
            delegation::quoted_result(&task.title).replace('"', "'"),
        ));
        for q in questions {
            body.push_str(&format!("- [{}] {}", q.id, delegation::quoted_result(&q.question)));
            if !q.options.is_empty() {
                body.push_str(&format!(
                    " (options: {})",
                    delegation::quoted_result(&q.options.join(" | "))
                ));
            }
            body.push('\n');
        }
        body.push_str("</result>\n");
    }
    body
}

fn clip(text: &str) -> String {
    if text.chars().count() <= RESULT_LIMIT {
        return text.to_owned();
    }
    let head: String = text.chars().take(RESULT_LIMIT).collect();
    format!("{head}\n… (cut short: read_thread has the rest)")
}

fn refused(commands: &[SessionCommandEntry], message: &str) -> Option<String> {
    commands.iter().rev().find_map(|c| match &c.payload {
        SessionCommandPayload::Run { message_id, .. }
            if message_id == message && c.status == SessionCommandStatus::Rejected =>
        {
            Some(c.resolution.clone().unwrap_or_else(|| "It couldn't start.".into()))
        }
        _ => None,
    })
}

enum Reply {
    NotSent,
    Writing,
    Nothing,
    Said(String),
}

fn read_reply(doc_host: &DocHost, task: &DelegatedTask) -> Reply {
    let Ok(handle) = doc_host.open(&task.child_thread_id) else {
        return Reply::NotSent;
    };
    let Ok(entries) = handle.doc().read_entries_shared() else {
        return Reply::NotSent;
    };
    let Some(at) = entries.iter().position(|e| e.id == task.message_id) else {
        return refused(&handle.doc().read_commands().unwrap_or_default(), &task.message_id)
            .map_or(Reply::NotSent, Reply::Said);
    };
    let mut said = None;
    let mut wrote = false;
    for entry in entries[at + 1..].iter().filter(|e| e.role == MessageRole::Assistant) {
        if entry.status == Some(MessageStatus::Streaming) {
            return Reply::Writing;
        }
        wrote = true;
        let mut text: Vec<&str> = Vec::new();
        for part in &entry.parts {
            match part {
                MessagePart::Text { text: t, .. } => text.push(t),
                MessagePart::Error { message, .. } => text.push(message),
                MessagePart::Tool { .. } => text.clear(),
                _ => {}
            }
        }
        let text = text.join("\n\n").trim().to_owned();
        if !text.is_empty() {
            said = Some(text);
        }
    }
    match said {
        Some(text) => Reply::Said(text),
        None if wrote => Reply::Nothing,
        None => Reply::Writing,
    }
}

fn open_question(doc_host: &DocHost, thread: &str) -> Option<(String, Vec<pacific_proto::UserInputQuestion>)> {
    let entries = doc_host.open(thread).ok()?.doc().read_entries_shared().ok()?;
    entries.iter().rev().flat_map(|e| e.parts.iter().rev()).find_map(|part| match part {
        MessagePart::Input {
            request_id,
            questions,
            resolved: false,
            ..
        } => Some((request_id.clone(), questions.clone())),
        _ => None,
    })
}

pub(crate) fn current_turn(doc_host: &DocHost, thread: &str) -> String {
    doc_host
        .open(thread)
        .ok()
        .and_then(|handle| handle.doc().read_entries_shared().ok())
        .and_then(|entries| {
            entries
                .iter()
                .rev()
                .find(|e| e.role == MessageRole::User)
                .map(|e| e.id.clone())
        })
        .unwrap_or_else(|| "start".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Delegations) {
        let dir = tempfile::tempdir().unwrap();
        let store = Delegations::open(dir.path());
        (dir, store)
    }

    fn new_task(child: &str, turn: &str) -> NewTask {
        NewTask {
            parent_thread_id: "parent".into(),
            parent_turn_id: turn.into(),
            child_thread_id: child.into(),
            target_device_id: "mac".into(),
            message_id: format!("m-{child}"),
            harness: HarnessId::Codex,
            model: None,
            title: child.into(),
            mode: DelegationMode::Async,
            completion_wake: CompletionWake::Always,
            baseline: DelegationBaseline::default(),
            of_space: false,
        }
    }

    fn row(status: SessionStatus) -> Session {
        Session {
            last_turn_outcome: None,
            terminal_activity: None,
            last_completed_turn: None,
            thread_id: "a".into(),
            device_id: "mac".into(),
            status,
            started_at: None,
            updated_at: Utc::now(),
            running_subagents: 0,
            background_tasks: Vec::new(),
            waiting: None,
            blocked_on_wait: false,
        }
    }

    #[test]
    fn tasks_survive_a_restart_and_a_dead_wait_is_pushed() {
        let (dir, store) = store();
        let mut new = new_task("a", "t1");
        new.mode = DelegationMode::Wait;
        let task = store.register(new).unwrap();
        let reopened = Delegations::open(dir.path());
        let kept = reopened.of_parent("parent");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].task_id, task.task_id);
        assert_eq!(kept[0].mode, DelegationMode::Async);
        assert_eq!(reopened.waiting_on("parent").unwrap()[0].child_thread_id.as_deref(), Some("a"));
        assert!(reopened.waiting_on("other").is_none());
    }

    #[test]
    fn a_follow_up_supersedes_the_childs_open_task() {
        let (_dir, store) = store();
        let first = store.register(new_task("a", "t1")).unwrap();
        let second = store.register(new_task("a", "t2")).unwrap();
        let tasks = store.of_parent("parent");
        assert_eq!(tasks[0].task_id, first.task_id);
        assert_eq!(tasks[0].delivery_state, DeliveryState::Disposed);
        assert!(tasks[1].is_open() && tasks[1].task_id == second.task_id);
        assert_eq!(store.waiting_on("parent").unwrap().len(), 1);
    }

    #[test]
    fn a_stop_disposes_what_ran_and_whatever_that_turn_starts_next() {
        let (_dir, store) = store();
        store.register(new_task("a", "t1")).unwrap();
        let done = store.register(new_task("b", "t1")).unwrap();
        store.update_task(&done.task_id, |t| t.status = DelegatedStatus::Completed);
        let stopped = store.stop_parent("parent", Some("t1"), Stopping::Turn);
        assert_eq!(stopped.len(), 1, "only what still ran is stopped");
        assert_eq!(stopped[0].child_thread_id, "a");
        assert!(store.waiting_on("parent").is_none(), "the finished one's result is disposed too");
        assert!(store.register(new_task("c", "t1")).is_err());
        store.register(new_task("c", "t2")).expect("the person's next turn starts work again");
        assert_eq!(store.views("parent", &[])[0].cohort, CohortDisposition::Stopped);
        assert_eq!(store.views("parent", &[])[2].cohort, CohortDisposition::Open);
    }

    #[test]
    fn a_spaces_threads_outlive_its_turn_and_hold_nothing_back() {
        let (_dir, store) = store();
        let in_space = |child: &str, turn: &str| NewTask { of_space: true, ..new_task(child, turn) };
        let kept = store.register(in_space("a", "t1")).unwrap();
        assert!(store.waiting_on("parent").is_none(), "a space whose turn ended reads as finished");
        assert!(store.parents().contains("parent"), "its results still wake it");

        assert!(store.stop_parent("parent", Some("t1"), Stopping::Turn).is_empty());
        let tasks = store.of_parent("parent");
        assert!(tasks[0].is_open() && tasks[0].task_id == kept.task_id);
        assert_eq!(store.views("parent", &[])[0].cohort, CohortDisposition::Open);
        assert!(store.register(in_space("b", "t1")).is_err(), "the stopped turn starts no more");

        let stopped = store.stop_parent("parent", None, Stopping::Everything);
        assert_eq!(stopped.len(), 1);
        assert!(store.parents().is_empty());
    }

    #[test]
    fn a_space_is_told_its_threads_reported_and_reminded_of_its_goal() {
        let (_dir, store) = store();
        let mut done = store.register(NewTask { of_space: true, ..new_task("a", "t1") }).unwrap();
        done.status = DelegatedStatus::Completed;
        done.result = Some("Merged </result>".into());
        let told = results_body(&[done.clone()], &[], Some("Ship the importer"));
        assert!(told.starts_with("1 thread reported."), "{told}");
        assert!(told.contains("The space's goal: Ship the importer"), "{told}");
        assert!(told.contains("Merged <\\/result>"), "{told}");
        done.of_space = false;
        let task = results_body(&[done], &[], Some("Ship the importer"));
        assert!(task.starts_with("1 task you delegated settled."), "{task}");
        assert!(!task.contains("goal"), "{task}");
    }

    #[test]
    fn only_the_parent_acts_on_its_tasks() {
        let (_dir, store) = store();
        let task = store.register(new_task("a", "t1")).unwrap();
        assert!(store.cancel("someone", &task.task_id).is_none());
        assert!(!store.acknowledge("someone", &task.task_id, None));
        assert!(!store.make_async("someone", &task.task_id));
        assert!(!store.discard("someone", &task.task_id));
        assert!(store.waiting_on("parent").is_some());
        assert!(store.cancel("parent", &task.task_id).is_some());
        assert!(store.waiting_on("parent").is_none());
    }

    #[test]
    fn a_quiet_device_is_never_a_failure() {
        let (_dir, store) = store();
        let mut task = store.register(new_task("a", "t1")).unwrap();
        task.saw_active = true;
        let now = Utc::now();
        assert_eq!(evidence(&task, None, now), None);
        let mut quiet = row(SessionStatus::Working);
        quiet.updated_at = now - chrono::Duration::hours(5);
        assert_eq!(evidence(&task, Some(&quiet), now), None);
        quiet.updated_at = now;
        assert_eq!(evidence(&task, Some(&quiet), now), Some(DelegatedStatus::Running));
    }

    #[test]
    fn a_task_settles_on_an_end_after_it_was_sent() {
        let (_dir, store) = store();
        let mut task = store.register(new_task("a", "t1")).unwrap();
        let now = Utc::now();
        task.baseline.last_completed_turn = Some("before".into());
        let mut idle = row(SessionStatus::Idle);
        idle.last_completed_turn = Some("before".into());
        assert_eq!(evidence(&task, Some(&idle), now), None, "the turn before isn't this one");
        idle.last_completed_turn = Some("after".into());
        assert_eq!(evidence(&task, Some(&idle), now), Some(DelegatedStatus::Completed));
        idle.last_completed_turn = Some("before".into());
        idle.waiting = Some(pacific_proto::SessionWaiting { since: now, on: vec![] });
        assert_eq!(evidence(&task, Some(&idle), now), Some(DelegatedStatus::Running));
        idle.waiting = None;
        idle.last_turn_outcome = Some(pacific_proto::NativeTurnOutcome {
            status: DoneStatus::Interrupted,
            finished_at: now,
            resumes: false,
        });
        assert_eq!(evidence(&task, Some(&idle), now), Some(DelegatedStatus::Cancelled));
        idle.last_turn_outcome.as_mut().unwrap().resumes = true;
        assert_eq!(evidence(&task, Some(&idle), now), None);
        idle.last_turn_outcome.as_mut().unwrap().resumes = false;
        task.baseline.last_outcome_at = Some(now);
        assert_eq!(evidence(&task, Some(&idle), now), None);
        let mut errored = row(SessionStatus::Errored);
        errored.last_turn_outcome = Some(pacific_proto::NativeTurnOutcome {
            status: DoneStatus::Errored,
            finished_at: now + chrono::Duration::seconds(1),
            resumes: false,
        });
        assert_eq!(evidence(&task, Some(&errored), now), Some(DelegatedStatus::Failed));
    }

    #[test]
    fn what_was_told_is_forgotten_in_time_and_what_holds_never() {
        let (_dir, store) = store();
        let told = store.register(new_task("a", "t1")).unwrap();
        store.register(new_task("b", "t1")).unwrap();
        store.update(|state| {
            for task in &mut state.tasks {
                task.updated_at = Utc::now() - chrono::Duration::days(30);
            }
            let task = state.tasks.iter_mut().find(|t| t.task_id == told.task_id).unwrap();
            task.delivery_state = DeliveryState::Acknowledged;
        });
        let kept = store.of_parent("parent");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].child_thread_id, "b");
    }

    #[test]
    fn parents_expecting_follows_live_child_evidence_past_thirty_minutes() {
        let (_dir, store) = store();
        let task = store.register(new_task("a", "t1")).unwrap();
        let now = Utc::now();
        store.update(|state| {
            state.tasks[0].updated_at = now - HOLDS_MACHINE - chrono::Duration::minutes(5);
        });
        assert_eq!(store.parents_expecting(now), 0);

        lock(&store.inner.last_live).insert(task.task_id.clone(), now - chrono::Duration::seconds(10));
        assert_eq!(store.parents_expecting(now), 1);

        lock(&store.inner.last_live).insert(
            task.task_id,
            now - HOLDS_MACHINE - chrono::Duration::seconds(1),
        );
        assert_eq!(store.parents_expecting(now), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn supervisor_heartbeats_waiting_parent_even_under_constant_session_churn() {
        let dir = tempfile::tempdir().unwrap();
        let core = crate::EngineCore::assemble(
            dir.path(),
            Arc::new(crate::HarnessRegistry::new()),
            HarnessId::Mock,
            None,
        )
        .unwrap();
        core.workspace
            .create_thread("parent", None, Some(&core.device_id), None, None)
            .unwrap();
        core.workspace
            .create_thread_with_parent("child", None, Some(&core.device_id), None, None, Some("parent".into()))
            .unwrap();
        core.workspace
            .create_thread("noisy", None, Some(&core.device_id), None, None)
            .unwrap();

        core.sessions
            .delegations()
            .register(NewTask {
                parent_thread_id: "parent".into(),
                parent_turn_id: "t1".into(),
                child_thread_id: "child".into(),
                target_device_id: core.device_id.clone(),
                message_id: "m1".into(),
                harness: HarnessId::Mock,
                model: None,
                title: "Child work".into(),
                mode: DelegationMode::Async,
                completion_wake: CompletionWake::Always,
                baseline: DelegationBaseline::default(),
                of_space: false,
            })
            .unwrap();

        tokio::time::timeout(Duration::from_secs(3), async {
            while !core
                .sessions
                .session_status("parent")
                .is_some_and(|s| s.waiting.is_some())
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("parent enters waiting");

        let old = Utc::now()
            - chrono::Duration::milliseconds(pacific_proto::view::SESSION_HEARTBEAT_MS + 5_000);
        core.sessions.set_updated_at_for_tests("parent", old);

        let churn_workspace = core.workspace.clone();
        let churn_device = core.device_id.clone();
        let churn = tokio::spawn(async move {
            for i in 0..20 {
                let mut noisy = row(if i % 2 == 0 {
                    SessionStatus::Working
                } else {
                    SessionStatus::Idle
                });
                noisy.thread_id = "noisy".into();
                noisy.device_id = churn_device.clone();
                noisy.updated_at = Utc::now();
                churn_workspace.record_session(&noisy);
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        });

        tokio::time::timeout(Duration::from_secs(2), async {
            while core
                .sessions
                .session_status("parent")
                .is_none_or(|s| s.updated_at <= old)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("parent heartbeat must not be starved by session churn");

        let parent = core.sessions.session_status("parent").unwrap();
        assert!(parent.waiting.is_some());
        assert!(
            pacific_proto::view::waiting(Some(&parent), Utc::now()).is_some(),
            "parent waiting row remains fresh"
        );
        churn.abort();
        core.shutdown().await;
    }

    fn mk_nested_task(
        parent: &str,
        child: &str,
        turn: &str,
        wake: CompletionWake,
        root: &str,
        depth: u8,
        tree_path: &str,
        urgent: bool,
    ) -> (NewTask, NestedTaskMeta) {
        (
            NewTask {
                parent_thread_id: parent.into(),
                parent_turn_id: turn.into(),
                child_thread_id: child.into(),
                target_device_id: "mac".into(),
                message_id: format!("m-{child}"),
                harness: HarnessId::Codex,
                model: None,
                title: child.into(),
                mode: DelegationMode::Async,
                completion_wake: wake,
                baseline: DelegationBaseline::default(),
                of_space: false,
            },
            NestedTaskMeta {
                root_chat_id: Some(root.into()),
                depth,
                tree_path: Some(tree_path.into()),
                urgent,
                isolation: Some(ThreadIsolation::Worktree),
            },
        )
    }

    fn mk_chat(id: &str, parent: Option<&str>) -> Thread {
        Thread {
            id: id.into(),
            device_id: "mac".into(),
            title: Some(id.into()),
            archived: false,
            cwd: None,
            branch: None,
            checkout_id: None,
            source_context: None,
            config: None,
            last_message_preview: None,
            last_message_at: None,
            created_at: Utc::now(),
            harness_session_id: None,
            harness_session_cwd: None,
            harness_session_harness: None,
            space_id: None,
            last_seen_at: None,
            room_gen: None,
            parent_thread_id: parent.map(str::to_owned),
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
        }
    }

    #[test]
    fn default_coalesce_timing_is_1500ms() {
        assert_eq!(Timing::default().coalesce, Duration::from_millis(1500));
    }

    #[test]
    fn urgent_bypass_and_completion_wake_modes_work() {
        let (_dir, store_one) = store();
        let now = Utc::now();
        let coalesce = Duration::from_millis(1500);

        // Routine completed task waits for coalesce window.
        let (n1, m1) = mk_nested_task("root", "c1", "t1", CompletionWake::Always, "root", 1, "1", false);
        let t1 = store_one.register_nested(n1, m1).unwrap();
        assert_eq!(t1.root_chat_id.as_deref(), Some("root"));
        assert_eq!(t1.depth, 1);
        assert_eq!(t1.tree_path.as_deref(), Some("1"));
        assert_eq!(t1.isolation, Some(ThreadIsolation::Worktree));
        store_one.update_task(&t1.task_id, |t| {
            t.status = DelegatedStatus::Completed;
            t.settled_at = Some(now - chrono::Duration::milliseconds(200));
        });
        match select_ready_results(&store_one.all_tasks(), "root", coalesce, now) {
            InternalWakeDecision::WaitFor(left) => assert!(left > Duration::from_secs(1)),
            other => panic!("expected WaitFor, got {other:?}"),
        }
        assert!(matches!(
            store_one.evaluate_wake_decision("root", coalesce, now),
            WakeDecision::WaitFor(left) if left > Duration::from_secs(1)
        ));

        // Urgent flag bypasses coalesce hold immediately.
        store_one.update_task(&t1.task_id, |t| t.urgent = true);
        assert!(matches!(
            select_ready_results(&store_one.all_tasks(), "root", coalesce, now),
            InternalWakeDecision::Deliver(v) if v.len() == 1
        ));
        assert_eq!(
            store_one.evaluate_wake_decision("root", coalesce, now),
            WakeDecision::Deliver(vec![t1.task_id.clone()])
        );

        // Failure bypasses coalesce hold immediately even with urgent=false.
        store_one.update_task(&t1.task_id, |t| {
            t.urgent = false;
            t.status = DelegatedStatus::Failed;
        });
        assert!(matches!(
            select_ready_results(&store_one.all_tasks(), "root", coalesce, now),
            InternalWakeDecision::Deliver(v) if v.len() == 1
        ));

        // Cancelled bypasses coalesce hold immediately.
        store_one.update_task(&t1.task_id, |t| t.status = DelegatedStatus::Cancelled);
        assert!(matches!(
            select_ready_results(&store_one.all_tasks(), "root", coalesce, now),
            InternalWakeDecision::Deliver(_)
        ));

        // Any wakes immediately when FIRST task settles while sibling is still running.
        let (_dir2, store_any) = store();
        let (na1, ma1) = mk_nested_task("root", "a1", "t-any", CompletionWake::Any, "root", 1, "1", false);
        let (na2, ma2) = mk_nested_task("root", "a2", "t-any", CompletionWake::Any, "root", 1, "2", false);
        let ta1 = store_any.register_nested(na1, ma1).unwrap();
        let _ta2 = store_any.register_nested(na2, ma2).unwrap();
        store_any.update_task(&ta1.task_id, |t| {
            t.status = DelegatedStatus::Completed;
            t.settled_at = Some(now);
        });
        match select_ready_results(&store_any.all_tasks(), "root", coalesce, now) {
            InternalWakeDecision::Deliver(v) => {
                assert_eq!(v.len(), 1);
                assert_eq!(v[0].child_thread_id, "a1");
            }
            other => panic!("expected immediate Any delivery, got {other:?}"),
        }

        // Tree waits until direct children AND all open descendants settle.
        let (_dir3, store_tree) = store();
        let (nt1, mt1) = mk_nested_task("root", "c1", "t-tree", CompletionWake::Tree, "root", 1, "1", false);
        let (nt2, mt2) = mk_nested_task("c1", "g1", "tc1", CompletionWake::Always, "root", 2, "1.1", false);
        let tt1 = store_tree.register_nested(nt1, mt1).unwrap();
        let tt2 = store_tree.register_nested(nt2, mt2).unwrap();
        store_tree.update_task(&tt1.task_id, |t| {
            t.status = DelegatedStatus::Completed;
            t.settled_at = Some(now - chrono::Duration::seconds(10));
        });
        assert_eq!(
            select_ready_results(&store_tree.all_tasks(), "root", coalesce, now),
            InternalWakeDecision::Idle,
            "grandchild g1 is still open"
        );
        store_tree.update_task(&tt2.task_id, |t| {
            t.status = DelegatedStatus::Completed;
            t.settled_at = Some(now - chrono::Duration::seconds(10));
        });
        assert!(matches!(
            select_ready_results(&store_tree.all_tasks(), "root", coalesce, now),
            InternalWakeDecision::Deliver(v) if v.len() == 1 && v[0].child_thread_id == "c1"
        ));
    }

    #[test]
    fn stop_tree_cascade_walks_four_levels_and_handles_cycles() {
        let (_dir, store) = store();
        // 4-level tree: root -> l1 -> l2 -> l3 -> l4 (with l4 only in chats to test hybrid BFS).
        let (n1, m1) = mk_nested_task("root", "l1", "tr", CompletionWake::Always, "root", 1, "1", false);
        let (n2, m2) = mk_nested_task("l1", "l2", "t1", CompletionWake::Always, "root", 2, "1.1", false);
        let (n3, m3) = mk_nested_task("l2", "l3", "t2", CompletionWake::Always, "root", 3, "1.1.1", false);
        store.register_nested(n1, m1).unwrap();
        store.register_nested(n2, m2).unwrap();
        store.register_nested(n3, m3).unwrap();

        let chats = vec![
            mk_chat("root", None),
            mk_chat("l1", Some("root")),
            mk_chat("l2", Some("l1")),
            mk_chat("l3", Some("l2")),
            mk_chat("l4", Some("l3")),
            // Cycle edge back to root must not loop forever!
            mk_chat("root-cycle", Some("l4")),
        ];
        // Add an explicit cycle task l3 -> root.
        let (nc, mc) = mk_nested_task("l3", "root", "t3", CompletionWake::Always, "root", 4, "1.1.1.1", false);
        store.register_nested(nc, mc).unwrap();

        assert_eq!(store.subtree_tasks("root").len(), 4);
        assert!(store.set_task_progress_note("l2", Some("compiling".into())));
        assert_eq!(
            store
                .of_parent("l1")
                .iter()
                .find(|t| t.child_thread_id == "l2")
                .unwrap()
                .progress_note
                .as_deref(),
            Some("compiling")
        );

        let interrupted = store.stop_tree_cascade("root", &chats, Some("tr"));
        assert_eq!(interrupted, vec!["l1", "l2", "l3", "l4", "root-cycle"]);
        for parent in ["root", "l1", "l2", "l3"] {
            assert!(store.waiting_on(parent).is_none(), "{parent} must be released");
            for task in store.of_parent(parent) {
                assert_eq!(task.status, DelegatedStatus::Cancelled);
                assert_eq!(task.delivery_state, DeliveryState::Disposed);
            }
        }
        // Cancelled descendant cannot race and spawn a new grandchild mid-turn.
        let (race_new, race_meta) =
            mk_nested_task("l3", "grandchild-race", "m-l3", CompletionWake::Always, "root", 4, "1.1.1.2", false);
        assert!(store.register_nested(race_new, race_meta).is_err());

        // Calling cascade again on an already-stopped empty tree is a no-op (dirty == false).
        assert_eq!(store.stop_tree_cascade("root", &chats, Some("tr")), interrupted);

        // Leaf descendant (l4, which had no held children) is also refused until cleared.
        let (leaf_race, leaf_meta) =
            mk_nested_task("l4", "leaf-grandchild", "fresh-turn", CompletionWake::Always, "root", 5, "1.1.1.1.1", false);
        assert!(store.register_nested(leaf_race.clone(), leaf_meta.clone()).is_err());
        store.clear_chat_stopped("l4");
        assert!(store.register_nested(leaf_race, leaf_meta).is_ok());

        // Stopping again after clearing l4 and registering leaf-grandchild stops leaf-grandchild too.
        assert_eq!(
            store.stop_tree_cascade("root", &chats, Some("tr")),
            vec!["l1", "l2", "l3", "l4", "root-cycle", "leaf-grandchild"]
        );
    }

    #[test]
    fn settle_pending_for_eval_and_corrupt_delegation_backup() {
        let (dir, store) = store();
        let task = store.register(new_task("child-eval", "t1")).unwrap();
        let settled_at = Utc::now() - chrono::Duration::seconds(5);
        assert!(!store.settle_pending_for_eval(&task.task_id, DelegatedStatus::Running, settled_at));
        assert!(store.settle_pending_for_eval(&task.task_id, DelegatedStatus::Completed, settled_at));
        assert!(!store.settle_pending_for_eval(&task.task_id, DelegatedStatus::Failed, settled_at));
        let loaded = store.of_parent("parent");
        assert_eq!(loaded[0].status, DelegatedStatus::Completed);
        assert_eq!(loaded[0].settled_at, Some(settled_at));

        let path = dir.path().join("delegated-tasks.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        let reopened = Delegations::open(dir.path());
        assert!(reopened.of_parent("parent").is_empty());
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt."))
            .collect();
        assert_eq!(backups.len(), 1);
    }
}
