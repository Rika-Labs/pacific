use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use base64::Engine as _;
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use pacific_doc::{
    CommandBasedOn, CommandDisposition, DocError, EvaluationContext,
    MessagePart, MessageRole, MessageStatus, QueueDeliveryGate, QueuedMessage, SessionCommandEntry,
    SessionCommandPayload, SessionCommandStatus, SessionDoc, SessionMessageEntry, SubagentStatus,
    evaluate_command,
};
use pacific_proto::{ConversationSourceContext, HarnessId, UserInputAnswer, UserInputQuestion};
use pacific_sync::DocsStore;

use crate::thread2_checkpoint::{CheckpointPost, thread2_checkpoint_parts, post_thread2_checkpoint};
use crate::http_error::describe_http_error;
use crate::project_actions::{
    ProjectActionSetupHandoff, ProjectActionsStore, launch_project_setup_action,
};
use crate::sessions::{SessionsEngine, SteerOutcome};
use crate::workspace_host::WorkspaceHost;
use crate::{EngineError, Terminals, new_id, now_ms};

const SNAPSHOT_DEBOUNCE_MS: u64 = 1_000;
const ROOM_CHECKPOINT_LIMIT: usize = 256 * 1024 * 1024;

fn checkpoint_fits(bytes: usize) -> bool {
    bytes <= ROOM_CHECKPOINT_LIMIT
}

pub const QUEUE_EDIT_LEASE_MS: i64 = 60_000;

const WAKE_BOOT_MARGIN_MS: i64 = 60 * 60 * 1000;

const WARM_DOC_CAP: usize = 12;

const LONG_TRANSCRIPT_BYTES: usize = 1 << 20;

const RESIDENT_BYTES_PER_SNAPSHOT_BYTE: usize = 6;

const DOC_RESIDENT_FLOOR_BYTES: usize = 512 * 1024;

const SYNC_IDLE_MS: i64 = 10_000;
const SYNC_QUANTUM_MS: i64 = 30_000;
const ACTIVE_SYNC_CAP: usize = 28;
const SYNC_ADMISSION_BATCH: usize = 4;
const SYNC_PASS_SPACING: std::time::Duration = std::time::Duration::from_millis(100);
const SYNC_CATCH_UP_QUANTUM_MS: i64 = 300_000;
const REOPEN_REFRESH_SPACING_MS: i64 = 15_000;
const REOPEN_REFRESH_DEADLINE_MS: i64 = 20_000;
const QUIESCE_LEASE: std::time::Duration = std::time::Duration::from_secs(180);
pub(crate) const PARK_WATCHDOG_LEASE: std::time::Duration =
    std::time::Duration::from_secs(20 * 60);

#[cfg(test)]
static SYNC_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncAdmission {
    Join,
    Seed,
}

const TRANSFER_CHUNK_B64: usize = 60_000;
const TRANSFER_CHUNK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const TRANSFER_COMMIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
const TRANSFER_BACKOFF_BASE: std::time::Duration = std::time::Duration::from_secs(2);
const TRANSFER_BACKOFF_CAP: std::time::Duration = std::time::Duration::from_secs(30);
const ATTACHMENT_WAIT_MAX: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const ATTACHMENT_WAIT_MAX_MS: i64 = ATTACHMENT_WAIT_MAX.as_millis() as i64;
const ATTACHMENT_WAIT_RECHECK: std::time::Duration = std::time::Duration::from_secs(30);

enum TransferError {
    Transient(String),
    Permanent(String),
}

const ROWS_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
const ROWS_POLL: std::time::Duration = std::time::Duration::from_secs(1);
const RELAY_BACKOFF_BASE: std::time::Duration = std::time::Duration::from_secs(5);
const RELAY_BACKOFF_CAP: std::time::Duration = std::time::Duration::from_secs(30);
const RELAY_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
const RELAY_GIVE_UP: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const RELAY_MIN_VERSION: (u64, u64, u64) = (0, 2, 12);

#[derive(Clone)]
pub struct EdgeConfig {
    pub url: String,
    pub token: Arc<dyn pacific_rpc::TokenSource>,
    pub device_id: String,
}

impl std::fmt::Debug for EdgeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EdgeConfig")
            .field("url", &self.url)
            .field("token", &"<provider>")
            .finish()
    }
}

impl EdgeConfig {
    pub fn new(url: impl Into<String>, token: Arc<dyn pacific_rpc::TokenSource>) -> Self {
        Self {
            url: url.into(),
            token,
            device_id: String::new(),
        }
    }

    pub fn with_device(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = device_id.into();
        self
    }

    pub fn with_static_token(url: impl Into<String>, token: impl Into<String>) -> Self {
        Self::new(url, Arc::new(pacific_rpc::StaticToken(token.into())))
    }

    pub async fn bearer(&self) -> Result<String, pacific_rpc::TokenError> {
        self.token.token().await
    }

    pub fn token_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        self.token.subscribe()
    }

    pub fn room_url(&self, path: impl Into<String>) -> Arc<dyn pacific_sync::UrlProvider> {
        self.room_url_with_host(path, None)
    }

    fn room_url_with_host(
        &self,
        path: impl Into<String>,
        host_device: Option<String>,
    ) -> Arc<dyn pacific_sync::UrlProvider> {
        let ws_base = self.url.replacen("http", "ws", 1);
        Arc::new(EdgeRoomUrl {
            base: format!("{}{}", ws_base.trim_end_matches('/'), path.into()),
            token: self.token.clone(),
            device_id: self.device_id.clone(),
            host_device,
        })
    }
}

struct EdgeRoomUrl {
    base: String,
    token: Arc<dyn pacific_rpc::TokenSource>,
    device_id: String,
    host_device: Option<String>,
}

impl pacific_sync::UrlProvider for EdgeRoomUrl {
    fn url(&self) -> futures::future::BoxFuture<'static, Result<String, pacific_sync::SyncError>> {
        let token = self.token.clone();
        let base = self.base.clone();
        let device = self.device_id.clone();
        let host = self.host_device.clone();
        Box::pin(async move {
            let token = token.token().await.map_err(pacific_sync::SyncError::from)?;
            let mut url = format!("{base}?token={token}");
            if !device.is_empty() {
                url.push_str(&format!("&device={device}"));
            }
            if let Some(host) = host {
                let mut parsed = reqwest::Url::parse(&url)
                    .map_err(|e| pacific_sync::SyncError::Protocol(e.to_string()))?;
                parsed.query_pairs_mut().append_pair("hostDevice", &host);
                url = parsed.into();
            }
            Ok(url)
        })
    }
}

mod relay;
pub use relay::relay_layer_enabled;

#[derive(Debug, Clone)]
pub struct DocHostConfig {
    pub device_id: String,
    pub default_harness: HarnessId,
    pub edge: Option<EdgeConfig>,
}

const MAX_TOOL_SIDECAR_BYTES: usize = 1024 * 1024;

struct QueuedSidecarUpload {
    url: String,
    part_id: String,
    content_type: String,
    rev: u64,
    body: Vec<u8>,
    durable: bool,
    is_tombstone: bool,
}

fn sidecar_tombstone_body(part_id: &str, content_type: &str) -> Vec<u8> {
    if part_id.contains("--sub--") {
        let entry = pacific_doc::SessionMessageEntry {
            id: "redacted".into(),
            role: pacific_doc::MessageRole::Assistant,
            parts: vec![pacific_doc::MessagePart::Text {
                id: "t0".into(),
                text: "[Transcript withheld: exceeded sidecar size limit]".into(),
            }],
            created_at: 0,
            device_id: String::new(),
            status: Some(pacific_doc::MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        };
        serde_json::to_vec(&vec![entry])
            .unwrap_or_else(|_| b"[]".to_vec())
    } else if part_id.ends_with(".diff") || content_type.starts_with("application/json") {
        b"{}".to_vec()
    } else {
        b"[Output withheld: exceeded sidecar size limit]".to_vec()
    }
}

fn bound_sidecar_body(
    part_id: &str,
    content_type: &str,
    body: Vec<u8>,
    durable: bool,
) -> Option<(Vec<u8>, bool)> {
    if body.len() <= MAX_TOOL_SIDECAR_BYTES {
        return Some((body, false));
    }
    if durable {
        tracing::warn!(
            part_id,
            bytes = body.len(),
            limit = MAX_TOOL_SIDECAR_BYTES,
            "durable sidecar upload exceeded size limit; publishing bounded redacted tombstone"
        );
        Some((sidecar_tombstone_body(part_id, content_type), true))
    } else {
        tracing::warn!(
            part_id,
            bytes = body.len(),
            limit = MAX_TOOL_SIDECAR_BYTES,
            "routine sidecar upload exceeded size limit; skipping"
        );
        None
    }
}

struct SidecarUploadSlot {
    running: bool,
    pending: Option<QueuedSidecarUpload>,
    wake: Arc<tokio::sync::Notify>,
}

impl Default for SidecarUploadSlot {
    fn default() -> Self {
        Self {
            running: false,
            pending: None,
            wake: Arc::new(tokio::sync::Notify::new()),
        }
    }
}

struct DocHostInner {
    store: Arc<DocsStore>,
    config: DocHostConfig,
    sessions: Mutex<Option<SessionsEngine>>,
    quiesced: AtomicBool,
    quiesced_chats: Mutex<HashMap<String, (u64, std::time::Instant)>>,
    chat_quiesce_gen: AtomicU64,
    observed_host_epochs: Mutex<HashMap<String, u64>>,
    parked: AtomicBool,
    wake_epoch: AtomicU64,
    boot_recovery_finished: AtomicBool,
    quiesce_generation: AtomicU64,
    #[cfg(test)]
    wake_checks: AtomicUsize,
    dispatching: Arc<AtomicUsize>,
    workspace: OnceLock<WorkspaceHost>,
    repos: OnceLock<crate::repos::Repos>,
    project_action_runtime: OnceLock<(ProjectActionsStore, Terminals)>,
    shutdown: CancellationToken,
    edge_disconnected: AtomicBool,
    sync_kick: Arc<tokio::sync::Notify>,
    remote_wake_kick: Arc<tokio::sync::Notify>,
    #[cfg(test)]
    scheduler_passes: AtomicUsize,
    #[cfg(test)]
    remote_wake_scans: AtomicUsize,
    tasks: TaskTracker,
    handles: Mutex<HashMap<String, Arc<ThreadDocHandle>>>,
    document_loads: AtomicU64,
    focus_clock: AtomicU64,
    opening: Mutex<()>,
    seeding: Mutex<HashSet<String>>,
    seed_waiting: Mutex<HashSet<String>>,
    drain_waiting: Mutex<HashSet<String>>,
    sidecar_queue: Mutex<HashMap<String, SidecarUploadSlot>>,
    uploads: OnceLock<crate::uploads::Uploads>,
    connectivity: OnceLock<watch::Sender<pacific_proto::Connectivity>>,
    connectivity_started: AtomicBool,
    workspace_wired: tokio::sync::Notify,
    transfers: watch::Sender<Vec<pacific_proto::TransferProgress>>,
    connectivity_grace: Mutex<DegradeGrace>,
    executing: Mutex<HashSet<String>>,
    links: OnceLock<Arc<pacific_rpc::LinkCache>>,
    http: reqwest::Client,
    held_active: Mutex<HashSet<String>>,
    held_gate: Mutex<()>,
    held_kick: tokio::sync::Notify,
    held_status: watch::Sender<Vec<pacific_proto::HeldSendStatus>>,
    store_looks: Mutex<HashMap<String, attachment_store::StoreLook>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the thread has moved on from `turn_id`, the last message `entry` was sent after: someone
/// has written since. A prompt sent before `entry` that only landed after it isn't moving on, and
/// neither is the agent's own reply; a Stop sent after both still stops what they started.
fn turn_is_past(
    turn_id: &str,
    entry: &SessionCommandEntry,
    commands: &[SessionCommandEntry],
    messages: &[Arc<SessionMessageEntry>],
) -> bool {
    let Some(at) = messages.iter().position(|m| m.id == turn_id) else {
        return false;
    };
    let entry_at = commands.iter().position(|c| c.id == entry.id);
    let sent_before = |message: &str| {
        commands.iter().enumerate().any(|(i, c)| {
            let id = match &c.payload {
                SessionCommandPayload::Run { message_id, .. } => message_id,
                SessionCommandPayload::Steer { message_id, .. } => {
                    message_id.as_ref().unwrap_or(&c.id)
                }
                _ => return false,
            };
            id == message && entry_at.map_or(c.issued_at <= entry.issued_at, |at| i < at)
        })
    };
    messages[at + 1..]
        .iter()
        .any(|m| m.role == MessageRole::User && !sent_before(&m.id))
}

fn command_transfers(entry: &SessionCommandEntry) -> Vec<crate::uploads::AttachmentTransfer> {
    let refs: Vec<String> = match &entry.payload {
        SessionCommandPayload::Run { request, .. } => request
            .attachments
            .iter()
            .filter(|p| crate::uploads::is_pending_ref(p))
            .cloned()
            .collect(),
        SessionCommandPayload::Steer { prompt, .. } => crate::uploads::pending_refs_in(prompt),
        _ => Vec::new(),
    };
    refs.iter()
        .filter_map(|r| crate::uploads::parse_pending_ref(r))
        .map(
            |(upload_id, file_name)| crate::uploads::AttachmentTransfer {
                upload_id: upload_id.to_string(),
                file_name: file_name.to_string(),
            },
        )
        .collect()
}

struct TransferProgressGuard<'a> {
    host: &'a DocHost,
    upload_id: &'a str,
}

impl Drop for TransferProgressGuard<'_> {
    fn drop(&mut self) {
        self.host.transfer_progress_clear(self.upload_id);
    }
}

const DEGRADE_GRACE: std::time::Duration = std::time::Duration::from_secs(4);

const CONNECTIVITY_STEADY: std::time::Duration = std::time::Duration::from_secs(5);
const CONNECTIVITY_SETTLE_TICKS: u32 = 3;

fn connectivity_healthy(posture: &pacific_proto::Connectivity) -> bool {
    use pacific_proto::ConnectivityState as S;
    matches!(posture.state, S::Connected | S::Disabled) && posture.threads.iter().all(|thread| thread.connected)
}

enum GraceKey<'a> {
    OsPath,
    Registry,
    Thread(&'a str),
}

#[derive(Default)]
struct DegradeGrace {
    os_path: Option<std::time::Instant>,
    registry: Option<std::time::Instant>,
    threads: HashMap<String, std::time::Instant>,
}

impl DegradeGrace {
    fn degraded(&mut self, key: GraceKey, raw: bool, now: std::time::Instant) -> bool {
        let slot: &mut Option<std::time::Instant> = match key {
            GraceKey::OsPath => &mut self.os_path,
            GraceKey::Registry => &mut self.registry,
            GraceKey::Thread(id) => {
                if raw && !self.threads.contains_key(id) {
                    self.threads.insert(id.to_string(), now);
                }
                match self.threads.get_mut(id) {
                    Some(_) if !raw => {
                        self.threads.remove(id);
                        return false;
                    }
                    Some(since) => return now.duration_since(*since) >= DEGRADE_GRACE,
                    None => return false,
                }
            }
        };
        if !raw {
            *slot = None;
            return false;
        }
        let since = *slot.get_or_insert(now);
        now.duration_since(since) >= DEGRADE_GRACE
    }

    fn timing(&self) -> bool {
        self.os_path.is_some() || self.registry.is_some() || !self.threads.is_empty()
    }

    fn retain_threads(&mut self, keep: impl Fn(&str) -> bool) {
        self.threads.retain(|id, _| keep(id));
    }
}

struct ThreadConnectionSnapshot {
    sync_started: bool,
    sync_requested: bool,
    stats: Option<pacific_sync::ThreadStatsSnapshot>,
    delivery_live: bool,
}

impl ThreadConnectionSnapshot {
    fn read(handle: &ThreadDocHandle) -> Self {
        let sync_started = handle.sync_started.load(Ordering::Acquire);
        let sync_requested = handle.sync_requested.load(Ordering::Acquire);
        let client = lock(&handle.thread2);
        Self {
            sync_started,
            sync_requested,
            stats: client.as_ref().map(|client| client.stats()),
            delivery_live: sync_started
                && client.as_ref().is_some_and(|client| client.delivery_live()),
        }
    }

    fn sync_expected(&self) -> bool {
        self.sync_started || self.sync_requested
    }
}

#[derive(Clone)]
pub struct DocHost {
    inner: Arc<DocHostInner>,
}

#[derive(Clone)]
pub(crate) struct WeakDocHost(Weak<DocHostInner>);

impl WeakDocHost {
    pub(crate) fn upgrade(&self) -> Option<DocHost> {
        self.0.upgrade().map(|inner| DocHost { inner })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueueSend {
    NextTurn,
    Steer,
    Interrupt,
}

const ATTACHMENT_ONLY_PROMPT: &str = "See the attached image(s).";
const ATTACHMENT_PROMPT_HEADER: &str = "Attached images (local files — open them to view):";

fn queued_message_prompt(text: &str, attachments: &[String]) -> String {
    if attachments.is_empty() {
        return text.to_string();
    }
    let refs = attachments
        .iter()
        .map(|path| format!("- {path}"))
        .collect::<Vec<_>>()
        .join("\n");
    let trailer = format!("\n\n{ATTACHMENT_PROMPT_HEADER}\n{refs}");
    let body = text.strip_suffix(&trailer).unwrap_or(text);
    let body = if body.trim().is_empty() {
        ATTACHMENT_ONLY_PROMPT
    } else {
        body
    };
    format!("{body}{trailer}")
}

fn queued_row_text(text: &str, has_files: bool) -> &str {
    if has_files && text.trim().is_empty() {
        ATTACHMENT_ONLY_PROMPT
    } else {
        text
    }
}

fn queue_text_hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "outcome",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum BeginQueueEditOutcome {
    Acquired {
        lease_id: String,
        text: String,
        attachments: Vec<String>,
        base_text_hash: String,
        expires_at_ms: i64,
    },
    Locked {
        owner_device_id: String,
        expires_at_ms: i64,
    },
    Missing,
}

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "outcome",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RenewQueueEditOutcome {
    Renewed { expires_at_ms: i64 },
    Lost,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishQueueEditAction {
    Commit,
    Cancel,
    Discard,
    ReleaseUnchanged,
}

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "outcome",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum FinishQueueEditOutcome {
    Committed,
    Cancelled,
    Discarded,
    Released,
    Conflict { current_text: String },
    Lost,
    Missing,
}

#[derive(Clone, Default)]
pub struct TranscriptSnapshot {
    pub entries: Arc<Vec<Arc<SessionMessageEntry>>>,
    pub replay_baseline: Arc<pacific_doc::TranscriptBaseline>,
}

pub struct ThreadDocHandle {
    thread_id: String,
    device_id: String,
    doc: Arc<SessionDoc>,
    sync_kick: Arc<tokio::sync::Notify>,
    unwatch_waiter: Arc<AtomicBool>,
    unwatch_cancel: CancellationToken,
    runtime: Option<tokio::runtime::Handle>,
    messages_tx: watch::Sender<TranscriptSnapshot>,
    transcript_import: Mutex<()>,
    transcript_history: Arc<Mutex<crate::transcript_history::TranscriptHistory>>,
    queue_tx: watch::Sender<Vec<QueuedMessage>>,
    changes: watch::Receiver<u64>,
    drain_lock: tokio::sync::Mutex<()>,
    command_drain_lock: tokio::sync::Mutex<()>,
    steered_rows: Mutex<Vec<String>>,
    held_sends: Mutex<HashMap<String, pacific_proto::RunRequest>>,
    stopped_by: Mutex<Option<String>>,
    queue_paused: AtomicBool,
    queue_frozen_by_recovery: AtomicBool,
    mirror_dirty: AtomicBool,
    last_access: AtomicI64,
    last_focus: AtomicU64,
    sync_focus_served: AtomicU64,
    snapshot_bytes: AtomicUsize,
    room_gen: u32,
    checkpointing: Arc<AtomicBool>,
    retired: AtomicBool,
    thread2: Mutex<Option<pacific_sync::ThreadClient>>,
    sync_started: AtomicBool,
    sync_requested: AtomicBool,
    sync_background: AtomicBool,
    sync_last_started: AtomicI64,
    sync_wait_since: AtomicI64,
    sync_service_until: AtomicI64,
    sync_wake_version: AtomicI64,
    sync_wake_ticket: AtomicU64,
    wake_durable_mark: AtomicU64,
    sync_cancel: Mutex<CancellationToken>,
    writers: Arc<AtomicUsize>,
    pub(crate) persistence: Option<Arc<crate::thread_persistence::ThreadPersistence>>,
    thread2_pending_local: Mutex<Vec<PendingLocalUpdate>>,
    relay_import_publish: Mutex<RelayImportPublishState>,
    publication_failed: AtomicBool,
    checkpoint_barrier: AtomicBool,
    checkpoint_barrier_lock: Mutex<()>,
    barrier_wake: Arc<tokio::sync::Notify>,
    checkpoint_too_large_vv: Mutex<Option<loro::VersionVector>>,
    thread2_local_sub: Mutex<Option<loro::Subscription>>,
    relay: Mutex<Option<Arc<relay::ThreadRelayState>>>,
    reopen: Mutex<ReopenRefresh>,
    sync_caught_up_logged: AtomicBool,
    _sub: loro::Subscription,
}

#[derive(Default)]
struct RelayImportPublishState {
    in_flight: usize,
    deferred: Vec<crate::thread2_host::CappedExport>,
}

pub(crate) struct RelayImportPublishGuard {
    handle: Arc<ThreadDocHandle>,
    store: Arc<DocsStore>,
}

impl Drop for RelayImportPublishGuard {
    fn drop(&mut self) {
        loop {
            let batch = {
                let mut state = lock(&self.handle.relay_import_publish);
                if state.in_flight == 1 && !state.deferred.is_empty() {
                    std::mem::take(&mut state.deferred)
                } else {
                    state.in_flight = state.in_flight.saturating_sub(1);
                    return;
                }
            };
            for exported in batch {
                self.handle.publish_local_export(&self.store, exported);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingLocalKind {
    Local,
    Republish,
    Checkpoint,
}

#[derive(Clone)]
struct PendingLocalUpdate {
    batch_id: String,
    bytes: Vec<u8>,
    kind: PendingLocalKind,
}

#[derive(Default)]
struct ReopenRefresh {
    opened: i64,
    asked_at: i64,
    pending: Option<PendingRefresh>,
}

#[derive(Clone, Copy)]
struct PendingRefresh {
    catch_up: u64,
    host: Option<u64>,
    since: i64,
}

struct ResetFlag(Arc<AtomicBool>);
impl Drop for ResetFlag {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct DispatchGuard(Arc<AtomicUsize>);
impl Drop for DispatchGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct DocWriter {
    doc: Arc<SessionDoc>,
    writers: Arc<AtomicUsize>,
    sync_kick: Arc<tokio::sync::Notify>,
}
impl std::ops::Deref for DocWriter {
    type Target = SessionDoc;
    fn deref(&self) -> &Self::Target {
        &self.doc
    }
}
impl Drop for DocWriter {
    fn drop(&mut self) {
        if self.writers.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.sync_kick.notify_one();
        }
    }
}
impl Drop for DocHostInner {
    fn drop(&mut self) {
        self.sync_kick.notify_one();
        self.remote_wake_kick.notify_one();
    }
}

async fn changed<T>(rx: &mut Option<watch::Receiver<T>>) -> Option<Result<(), watch::error::RecvError>> {
    match rx {
        Some(rx) => Some(rx.changed().await),
        None => std::future::pending().await,
    }
}

impl Drop for ThreadDocHandle {
    fn drop(&mut self) {
        lock(&self.sync_cancel).cancel();
        self.unwatch_cancel.cancel();
    }
}

pub(crate) fn latest_switch(
    entries: &[impl std::borrow::Borrow<SessionMessageEntry>],
) -> Option<Option<HarnessId>> {
    for entry in entries.iter().rev().map(std::borrow::Borrow::borrow) {
        for part in &entry.parts {
            match part {
                MessagePart::Switch {
                    to_harness,
                    switch_kind,
                    ..
                } if switch_kind.as_deref() != Some("machine") => {
                    return Some(to_harness.as_deref().and_then(HarnessId::from_slug));
                }
                MessagePart::Fork { .. } => return None,
                _ => {}
            }
        }
    }
    None
}

impl ThreadDocHandle {
    pub(crate) fn uploadable_updates(&self, pending: Vec<(String, Vec<u8>)>) -> Vec<(String, Vec<u8>)> {
        match &*lock(&self.relay) {
            Some(state) => state.uploadable(pending),
            None => pending,
        }
    }

    pub(crate) fn republishes_imports(&self) -> bool {
        lock(&self.relay).as_ref().is_some_and(|state| state.republishes_queue_rows())
    }

    pub(crate) fn is_relay_host(&self) -> bool {
        lock(&self.relay).as_ref().is_some_and(|state| state.is_hosting())
    }

    pub(crate) fn has_checkpoint_barrier(&self) -> bool {
        self.checkpoint_barrier.load(Ordering::Acquire)
    }

    pub(crate) fn checkpoint_parked_for_size(&self) -> bool {
        let parked = lock(&self.checkpoint_too_large_vv);
        parked
            .as_ref()
            .is_some_and(|vv| *vv == self.doc.doc().oplog_vv())
    }

    pub(crate) fn park_checkpoint_too_large(&self, vv: loro::VersionVector) {
        let mut parked = lock(&self.checkpoint_too_large_vv);
        if self.doc.doc().oplog_vv() == vv {
            *parked = Some(vv);
        } else {
            *parked = None;
            drop(parked);
            if self.has_checkpoint_barrier() {
                self.barrier_wake.notify_one();
            }
        }
    }

    pub(crate) fn clear_checkpoint_too_large(&self) {
        *lock(&self.checkpoint_too_large_vv) = None;
    }

    pub(crate) fn wake_checkpoint_if_parked_for_size(&self) {
        if !self.has_checkpoint_barrier() {
            return;
        }
        let mut parked = lock(&self.checkpoint_too_large_vv);
        if parked
            .as_ref()
            .is_some_and(|vv| *vv != self.doc.doc().oplog_vv())
        {
            *parked = None;
            drop(parked);
            self.barrier_wake.notify_one();
        }
    }

    pub(crate) fn note_checkpoint_barrier(&self) {
        let _barrier = lock(&self.checkpoint_barrier_lock);
        self.checkpoint_barrier.store(true, Ordering::Release);
        self.barrier_wake.notify_one();
    }

    pub(crate) fn record_durable_rejection(
        &self,
        store: &DocsStore,
        batch_id: &str,
    ) -> Result<(), String> {
        let _barrier = lock(&self.checkpoint_barrier_lock);
        store
            .reject_thread_update(&self.thread_id, batch_id)
            .map_err(|e| e.to_string())?;
        self.checkpoint_barrier.store(true, Ordering::Release);
        self.barrier_wake.notify_one();
        Ok(())
    }

    pub(crate) fn park_undurable_updates(&self, updates: Vec<(String, Vec<u8>)>) {
        if updates.is_empty() {
            return;
        }
        let _barrier = lock(&self.checkpoint_barrier_lock);
        let mut pending = lock(&self.thread2_pending_local);
        let mut parked: Vec<PendingLocalUpdate> = updates
            .into_iter()
            .map(|(batch_id, bytes)| PendingLocalUpdate {
                batch_id,
                bytes,
                kind: PendingLocalKind::Local,
            })
            .collect();
        parked.append(&mut *pending);
        *pending = parked;
        self.publication_failed.store(true, Ordering::Release);
        self.checkpoint_barrier.store(true, Ordering::Release);
        drop(pending);
        self.sync_kick.notify_one();
        self.barrier_wake.notify_one();
    }

    fn select_uploadable_prefix_locked(
        &self,
        store: &DocsStore,
        _barrier: &std::sync::MutexGuard<'_, ()>,
    ) -> Result<(Vec<(String, Vec<u8>)>, bool), String> {
        let (updates, promoted_oversized) =
            crate::thread2_host::select_uploadable_prefix_in_store(store, &self.thread_id)?;
        let still_blocked = promoted_oversized
            || store
                .has_rejected_thread_updates(&self.thread_id)
                .unwrap_or(true)
            || lock(&self.thread2_pending_local)
                .iter()
                .any(|entry| entry.kind == PendingLocalKind::Checkpoint);
        self.checkpoint_barrier
            .store(still_blocked, Ordering::Release);
        if still_blocked {
            self.barrier_wake.notify_one();
        }
        Ok((updates, promoted_oversized))
    }

    pub(crate) fn select_uploadable_prefix(
        &self,
        store: &DocsStore,
    ) -> Result<(Vec<(String, Vec<u8>)>, bool), String> {
        let barrier = lock(&self.checkpoint_barrier_lock);
        self.select_uploadable_prefix_locked(store, &barrier)
    }

    pub(crate) fn release_checkpoint_barrier(&self, store: &DocsStore) {
        let client_guard = lock(&self.thread2);
        let relay_state = lock(&self.relay).clone();
        self.release_checkpoint_barrier_with_client(
            store,
            client_guard.as_ref(),
            relay_state.as_ref(),
        );
    }

    fn release_checkpoint_barrier_with_client(
        &self,
        store: &DocsStore,
        client: Option<&pacific_sync::ThreadClient>,
        relay_state: Option<&Arc<relay::ThreadRelayState>>,
    ) -> bool {
        loop {
            let epoch_before = client.map(|c| c.rejection_epoch());
            let (pending, promoted_oversized) = {
                let barrier = lock(&self.checkpoint_barrier_lock);
                match self.select_uploadable_prefix_locked(store, &barrier) {
                    Ok(result) => result,
                    Err(_) => return false,
                }
            };
            let Some(client) = client else {
                if promoted_oversized
                    && let Some(state) = relay_state
                {
                    state.publish_oversized_local(&[]);
                }
                return promoted_oversized;
            };
            let uploadable = match relay_state {
                Some(state) => state.uploadable(pending),
                None => pending,
            };
            match client.enqueue_replay_prefix(epoch_before.unwrap_or(0), uploadable) {
                pacific_sync::thread_client::EnqueueReplayResult::Enqueued
                | pacific_sync::thread_client::EnqueueReplayResult::Deferred => {
                    if promoted_oversized {
                        if let Some(state) = relay_state {
                            state.publish_oversized_local(&[]);
                        }
                        client.notify_checkpoint_needed();
                    }
                    return promoted_oversized;
                }
                pacific_sync::thread_client::EnqueueReplayResult::StaleEpoch => continue,
            }
        }
    }

    pub(crate) fn retire_covered_rejections(&self, store: &DocsStore, vv: &loro::VersionVector) {
        let mut retired = false;
        let mut kick_pending = false;
        {
            let _barrier = lock(&self.checkpoint_barrier_lock);
            let mut failed = lock(&self.thread2_pending_local);
            let mut idx = 0;
            while idx < failed.len() {
                let covered = failed[idx].kind == PendingLocalKind::Checkpoint
                    && loro::LoroDoc::decode_import_blob_meta(&failed[idx].bytes, true)
                        .ok()
                        .is_some_and(|meta| vv.includes_vv(&meta.partial_end_vv));
                if covered {
                    failed.remove(idx);
                    retired = true;
                } else {
                    idx += 1;
                }
            }
            if failed.is_empty() {
                self.publication_failed.store(false, Ordering::Release);
            } else if retired {
                kick_pending = true;
            }
            drop(failed);
            if let Ok(rejected) = store.rejected_thread_updates(&self.thread_id) {
                for (batch_id, bytes) in rejected {
                    let covered = loro::LoroDoc::decode_import_blob_meta(&bytes, true)
                        .ok()
                        .is_some_and(|meta| vv.includes_vv(&meta.partial_end_vv));
                    if covered && store.acknowledge_thread_update(&self.thread_id, &batch_id).is_ok() {
                        retired = true;
                    }
                }
            }
        }
        if kick_pending {
            self.sync_kick.notify_one();
        }
        if retired {
            self.release_checkpoint_barrier(store);
        }
    }

    pub(crate) fn retire_rejection_batch_ids(&self, store: &DocsStore, batch_ids: &[String]) {
        if batch_ids.is_empty() {
            return;
        }
        let mut retired_any = false;
        {
            let _barrier = lock(&self.checkpoint_barrier_lock);
            for batch_id in batch_ids {
                match store.acknowledge_thread_update(&self.thread_id, batch_id) {
                    Ok(()) => retired_any = true,
                    Err(err) => {
                        tracing::warn!(%err, "chat2: checkpoint obligation retirement failed; will retry");
                    }
                }
            }
        }
        if retired_any {
            self.release_checkpoint_barrier(store);
        }
    }

    pub(crate) fn republish_chunks(&self, store: &DocsStore, chunks: Vec<Vec<u8>>) {
        if chunks.is_empty() {
            return;
        }
        let client_guard = lock(&self.thread2);
        let Some(client) = &*client_guard else {
            return;
        };
        let relay_state = lock(&self.relay).clone();
        if self.publication_failed.load(Ordering::Acquire) {
            self.flush_pending_local_with_client(store, Some(client), relay_state.as_ref());
        }
        let batches: Vec<(String, Vec<u8>)> = chunks
            .into_iter()
            .map(|bytes| (uuid::Uuid::new_v4().to_string(), bytes))
            .collect();
        if self.publication_failed.load(Ordering::Acquire) {
            let mut pending = lock(&self.thread2_pending_local);
            for (batch_id, bytes) in batches {
                pending.push(PendingLocalUpdate {
                    batch_id,
                    bytes,
                    kind: PendingLocalKind::Republish,
                });
            }
            self.publication_failed.store(true, Ordering::Release);
            drop(pending);
            self.sync_kick.notify_one();
            return;
        }
        match store.enqueue_thread_updates(&self.thread_id, &batches) {
            Ok(()) => {
                let epoch_before = client.rejection_epoch();
                let blocked = {
                    let _barrier = lock(&self.checkpoint_barrier_lock);
                    self.checkpoint_barrier.load(Ordering::Acquire)
                };
                if !blocked
                    && client.enqueue_replay_prefix(epoch_before, batches)
                        == pacific_sync::thread_client::EnqueueReplayResult::StaleEpoch
                {
                    self.release_checkpoint_barrier_with_client(
                        store,
                        Some(client),
                        relay_state.as_ref(),
                    );
                }
            }
            Err(err) => {
                let mut pending = lock(&self.thread2_pending_local);
                for (batch_id, bytes) in batches {
                    pending.push(PendingLocalUpdate {
                        batch_id,
                        bytes,
                        kind: PendingLocalKind::Republish,
                    });
                }
                self.publication_failed.store(true, Ordering::Release);
                drop(pending);
                self.sync_kick.notify_one();
                tracing::error!(thread = %self.thread_id, %err, "chat2: durable outbox write failed");
            }
        }
    }

    pub(crate) fn flush_pending_local_with_client(
        &self,
        store: &DocsStore,
        client: Option<&pacific_sync::ThreadClient>,
        relay_state: Option<&Arc<relay::ThreadRelayState>>,
    ) {
        let persisted = {
            let _barrier = lock(&self.checkpoint_barrier_lock);
            let mut failed = lock(&self.thread2_pending_local);
            if failed.is_empty() {
                self.publication_failed.store(false, Ordering::Release);
                return;
            }
            let entries: Vec<(&str, &[u8], bool)> = failed
                .iter()
                .map(|entry| {
                    (
                        entry.batch_id.as_str(),
                        entry.bytes.as_slice(),
                        entry.kind == PendingLocalKind::Checkpoint,
                    )
                })
                .collect();
            if store
                .enqueue_thread_outbox_entries(&self.thread_id, &entries)
                .is_err()
            {
                return;
            }
            if failed
                .iter()
                .any(|entry| entry.kind == PendingLocalKind::Checkpoint)
            {
                self.checkpoint_barrier.store(true, Ordering::Release);
                self.barrier_wake.notify_one();
            }
            self.publication_failed.store(false, Ordering::Release);
            std::mem::take(&mut *failed)
        };
        let mut notify_checkpoint = false;
        let mut needs_replay = false;
        for entry in persisted {
            match entry.kind {
                PendingLocalKind::Checkpoint => {
                    if let Some(state) = relay_state {
                        state.publish_oversized_local(&entry.bytes);
                    }
                    notify_checkpoint = true;
                }
                PendingLocalKind::Local => {
                    if relay_state
                        .is_some_and(|state| state.publish_local(&entry.batch_id, &entry.bytes))
                    {
                        continue;
                    }
                    needs_replay = true;
                }
                PendingLocalKind::Republish => {
                    needs_replay = true;
                }
            }
        }
        if needs_replay && client.is_some() {
            self.release_checkpoint_barrier_with_client(store, client, relay_state);
        }
        if notify_checkpoint
            && let Some(client) = client
        {
            client.notify_checkpoint_needed();
        }
    }

    pub(crate) fn begin_relay_import_publish(
        self: &Arc<Self>,
        store: Arc<DocsStore>,
    ) -> RelayImportPublishGuard {
        lock(&self.relay_import_publish).in_flight += 1;
        RelayImportPublishGuard {
            handle: self.clone(),
            store,
        }
    }

    fn publish_local_export(
        &self,
        store: &DocsStore,
        exported: crate::thread2_host::CappedExport,
    ) {
        let client_guard = lock(&self.thread2);
        let relay_state = lock(&self.relay).clone();
        match exported {
            crate::thread2_host::CappedExport::Chunks(chunks) => {
                if self.publication_failed.load(Ordering::Acquire) {
                    self.flush_pending_local_with_client(
                        store,
                        client_guard.as_ref(),
                        relay_state.as_ref(),
                    );
                }
                let batches: Vec<(String, Vec<u8>)> = chunks
                    .into_iter()
                    .map(|bytes| (uuid::Uuid::new_v4().to_string(), bytes))
                    .collect();
                if self.publication_failed.load(Ordering::Acquire) {
                    let mut pending = lock(&self.thread2_pending_local);
                    for (batch_id, bytes) in batches {
                        pending.push(PendingLocalUpdate {
                            batch_id,
                            bytes,
                            kind: PendingLocalKind::Local,
                        });
                    }
                    self.publication_failed.store(true, Ordering::Release);
                    drop(pending);
                    self.sync_kick.notify_one();
                } else {
                    match store.enqueue_thread_updates(&self.thread_id, &batches) {
                        Ok(()) => {
                            let epoch_before = client_guard
                                .as_ref()
                                .map(|client| client.rejection_epoch());
                            let blocked = {
                                let _barrier = lock(&self.checkpoint_barrier_lock);
                                self.checkpoint_barrier.load(Ordering::Acquire)
                            };
                            let mut live_batches = Vec::new();
                            for (batch_id, bytes) in batches {
                                if relay_state.as_ref().is_some_and(|state| {
                                    state.publish_local(&batch_id, &bytes)
                                }) {
                                    continue;
                                }
                                if !blocked {
                                    live_batches.push((batch_id, bytes));
                                }
                            }
                            if !live_batches.is_empty()
                                && let Some(client) = &*client_guard
                                && client.enqueue_replay_prefix(
                                    epoch_before.unwrap_or(0),
                                    live_batches,
                                ) == pacific_sync::thread_client::EnqueueReplayResult::StaleEpoch
                            {
                                self.release_checkpoint_barrier_with_client(
                                    store,
                                    Some(client),
                                    relay_state.as_ref(),
                                );
                            }
                        }
                        Err(err) => {
                            let mut pending = lock(&self.thread2_pending_local);
                            for (batch_id, bytes) in batches {
                                pending.push(PendingLocalUpdate {
                                    batch_id,
                                    bytes,
                                    kind: PendingLocalKind::Local,
                                });
                            }
                            self.publication_failed.store(true, Ordering::Release);
                            drop(pending);
                            self.sync_kick.notify_one();
                            tracing::error!(thread = %self.thread_id, %err, "chat2: durable outbox write failed");
                        }
                    }
                }
            }
            crate::thread2_host::CappedExport::NeedsCheckpoint { blob } => {
                tracing::warn!(
                    thread = %self.thread_id,
                    bytes = blob.len(),
                    "chat2: indivisible local update exceeds row cap; routing to checkpoint recovery"
                );
                self.enqueue_checkpoint_obligation_with_client(
                    store,
                    &client_guard,
                    relay_state.as_ref(),
                    blob,
                );
            }
        }
    }

    pub(crate) fn enqueue_checkpoint_obligation(&self, store: &DocsStore, blob: Vec<u8>) {
        let client_guard = lock(&self.thread2);
        let relay_state = lock(&self.relay).clone();
        self.enqueue_checkpoint_obligation_with_client(
            store,
            &client_guard,
            relay_state.as_ref(),
            blob,
        );
    }

    pub(crate) fn enqueue_checkpoint_obligation_with_client(
        &self,
        store: &DocsStore,
        client_guard: &Option<pacific_sync::ThreadClient>,
        relay_state: Option<&Arc<relay::ThreadRelayState>>,
        blob: Vec<u8>,
    ) {
        if self.publication_failed.load(Ordering::Acquire) {
            self.flush_pending_local_with_client(store, client_guard.as_ref(), relay_state);
        }
        let batch_id = uuid::Uuid::new_v4().to_string();
        let (persisted, kick_sync) = {
            let _barrier = lock(&self.checkpoint_barrier_lock);
            self.checkpoint_barrier.store(true, Ordering::Release);
            self.barrier_wake.notify_one();
            let mut pending = lock(&self.thread2_pending_local);
            if !pending.is_empty() {
                pending.push(PendingLocalUpdate {
                    batch_id,
                    bytes: blob.clone(),
                    kind: PendingLocalKind::Checkpoint,
                });
                self.publication_failed.store(true, Ordering::Release);
                (false, true)
            } else {
                drop(pending);
                match store.enqueue_rejected_thread_update(&self.thread_id, &batch_id, &blob) {
                    Ok(()) => (true, false),
                    Err(err) => {
                        let mut pending = lock(&self.thread2_pending_local);
                        pending.push(PendingLocalUpdate {
                            batch_id,
                            bytes: blob.clone(),
                            kind: PendingLocalKind::Checkpoint,
                        });
                        self.publication_failed.store(true, Ordering::Release);
                        drop(pending);
                        tracing::error!(
                            thread = %self.thread_id,
                            %err,
                            "chat2: durable checkpoint obligation write failed"
                        );
                        (false, true)
                    }
                }
            }
        };
        if kick_sync {
            self.sync_kick.notify_one();
        }
        if persisted {
            if let Some(state) = relay_state {
                state.publish_oversized_local(&blob);
            }
            if let Some(client) = client_guard {
                client.notify_checkpoint_needed();
            }
        }
    }

    pub(crate) fn continues_with_sent_message(&self) -> bool {
        let in_flight = self.doc.read_commands().is_ok_and(|commands| {
            let pending: Vec<&str> = commands
                .iter()
                .filter(|c| c.status == SessionCommandStatus::Pending)
                .filter_map(|c| match &c.payload {
                    SessionCommandPayload::Run { message_id, .. } => Some(message_id.as_str()),
                    SessionCommandPayload::Steer { message_id, .. } => {
                        Some(message_id.as_deref().unwrap_or(c.id.as_str()))
                    }
                    _ => None,
                })
                .collect();
            !pending.is_empty()
                && self.doc.read_entries_shared().is_ok_and(|entries| {
                    pending
                        .iter()
                        .any(|id| !entries.iter().any(|e| e.id == *id))
                })
        });
        if in_flight {
            return true;
        }
        if self.queue_paused.load(Ordering::Acquire) {
            return false;
        }
        let Ok(Some(head)) = self.doc.read_queue().map(|q| q.into_iter().next()) else {
            return false;
        };
        head.delivery_gate.is_none()
            && (lock(&self.held_sends).contains_key(&head.id)
                || lock(&self.steered_rows).contains(&head.id))
    }

    fn sync_protected(&self) -> bool {
        self.messages_tx.receiver_count() > 0
            || self.queue_tx.receiver_count() > 0
            || self.writers.load(Ordering::Acquire) > 0
    }

    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    pub(crate) fn commit_voice(
        &self,
        transcript: &pacific_proto::voice::VoiceTranscript,
    ) -> Result<Option<String>, EngineError> {
        let _owner = lock(&self.transcript_import);
        pacific_doc::voice::commit_voice_transcript(
            &self.doc,
            transcript,
            &self.device_id,
            chrono::Utc::now().timestamp_millis(),
        )
        .map_err(EngineError::from)
    }

    pub fn doc(&self) -> &SessionDoc {
        &self.doc
    }

    pub fn writer(&self) -> DocWriter {
        self.writers.fetch_add(1, Ordering::AcqRel);
        DocWriter {
            doc: self.doc.clone(),
            writers: self.writers.clone(),
            sync_kick: self.sync_kick.clone(),
        }
    }

    pub fn doc_arc(&self) -> Arc<SessionDoc> {
        self.doc.clone()
    }

    pub fn watch_messages(&self) -> watch::Receiver<TranscriptSnapshot> {
        self.touch();
        if let Some(thread2) = lock(&self.thread2).as_ref() {
            thread2.probe();
        }
        let _import = lock(&self.transcript_import);
        let rx = {
            if self.messages_tx.receiver_count() == 0 {
                *lock(&self.transcript_history) = Default::default();
            }
            self.messages_tx.subscribe()
        };
        self.note_viewer();
        self.doc.set_keep_read_cache(true);
        if self.mirror_dirty.load(Ordering::Acquire) {
            self.publish_messages_locked();
        }
        rx
    }

    pub fn watch_queue(&self) -> watch::Receiver<Vec<QueuedMessage>> {
        self.touch();
        let rx = self.queue_tx.subscribe();
        self.note_viewer();
        self.publish_queue();
        rx
    }

    fn note_viewer(&self) {
        let Some(runtime) = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.runtime.clone())
        else {
            return;
        };
        if self.unwatch_waiter.swap(true, Ordering::AcqRel) {
            return;
        }
        let (messages, queue) = (self.messages_tx.clone(), self.queue_tx.clone());
        let (waiter, kick) = (self.unwatch_waiter.clone(), self.sync_kick.clone());
        let gone = self.unwatch_cancel.clone();
        runtime.spawn(async move {
            loop {
                tokio::select! {
                    _ = gone.cancelled() => return,
                    _ = async { messages.closed().await; queue.closed().await } => {}
                }
                waiter.store(false, Ordering::Release);
                kick.notify_one();
                if (messages.receiver_count() > 0 || queue.receiver_count() > 0)
                    && !waiter.swap(true, Ordering::AcqRel)
                {
                    continue;
                }
                break;
            }
        });
    }

    fn steer_slot(&self, id: &str) -> Result<usize, DocError> {
        let mut steered = lock(&self.steered_rows);
        let queue = self.doc.read_queue()?;
        steered.retain(|row| queue.iter().any(|q| &q.id == row));
        let slot = queue
            .iter()
            .take_while(|row| steered.contains(&row.id))
            .count();
        steered.push(id.to_string());
        Ok(slot)
    }

    fn publish_queue(&self) {
        match self.doc.read_queue() {
            Ok(items) => {
                self.queue_tx.send_if_modified(|slot| {
                    if *slot == items {
                        false
                    } else {
                        *slot = items;
                        true
                    }
                });
            }
            Err(err) => {
                tracing::warn!(thread = %self.thread_id, error = %err, "queue read failed");
            }
        }
    }

    fn touch(&self) {
        self.last_access.store(now_ms(), Ordering::Relaxed);
    }

    pub fn connected(&self) -> bool {
        lock(&self.thread2).is_some()
    }

    pub fn write_user_message(
        &self,
        message_id: &str,
        text: &str,
        created_at: i64,
    ) -> Result<(), DocError> {
        if self.doc.read_entries_shared()?.iter().any(|e| e.id == message_id) {
            return Ok(());
        }
        self.doc.push_message(&SessionMessageEntry {
            id: message_id.to_string(),
            role: MessageRole::User,
            parts: vec![MessagePart::Text {
                id: "t0".into(),
                text: text.to_string(),
            }],
            created_at,
            device_id: self.device_id.clone(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        })
    }

    pub fn write_provider_switch(
        &self,
        from: (HarnessId, &str),
        to: (HarnessId, &str),
        created_at: i64,
        before_message_id: Option<&str>,
    ) -> Result<bool, DocError> {
        let ((from_id, from), (to_id, to)) = (from, to);
        let entries = self.doc.read_entries_shared()?;
        if entries.is_empty() {
            return Ok(false);
        }
        if latest_switch(&entries) == Some(Some(to_id)) {
            return Ok(false);
        }
        let id = format!("switch:{created_at}");
        let before = match before_message_id {
            Some(msg_id) => entries
                .iter()
                .rposition(|entry| entry.id == msg_id)
                .map_or(0, |ix| entries.len() - ix),
            None => entries
                .iter()
                .rev()
                .take_while(|entry| entry.role == MessageRole::User)
                .count(),
        };
        self.doc.insert_message_before_last(before, &SessionMessageEntry {
            id: id.clone(),
            role: MessageRole::System,
            parts: vec![MessagePart::Switch {
                id,
                from: from.to_string(),
                to: to.to_string(),
                from_harness: Some(from_id.as_str().to_owned()),
                to_harness: Some(to_id.as_str().to_owned()),
                switch_kind: None,
                handoff: None,
            }],
            created_at,
            device_id: self.device_id.clone(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        })?;
        self.doc.mark_provider_switched()?;
        Ok(true)
    }

    pub fn write_machine_switch(
        &self,
        from_label: &str,
        to_label: &str,
        meta: &pacific_doc::HostHandoffMeta,
        created_at: i64,
    ) -> Result<bool, DocError> {
        let entries = self.doc.read_entries_shared()?;
        let already = entries.iter().any(|entry| {
            entry.parts.iter().any(|part| {
                matches!(
                    part,
                    MessagePart::Switch {
                        switch_kind: Some(kind),
                        handoff: Some(existing),
                        ..
                    } if kind == "machine" && existing.host_epoch == meta.host_epoch
                )
            })
        });
        if already {
            return Ok(false);
        }
        let id = format!("switch:machine:{}:{created_at}", meta.host_epoch);
        self.doc.push_message(&SessionMessageEntry {
            id: id.clone(),
            role: MessageRole::System,
            parts: vec![MessagePart::Switch {
                id,
                from: from_label.to_string(),
                to: to_label.to_string(),
                from_harness: None,
                to_harness: None,
                switch_kind: Some("machine".to_owned()),
                handoff: Some(meta.clone()),
            }],
            created_at,
            device_id: self.device_id.clone(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        })?;
        if self
            .doc
            .host_moved()
            .is_none_or(|existing| meta.host_epoch > existing.host_epoch)
        {
            self.doc.mark_host_moved(meta)?;
        }
        Ok(true)
    }

    pub fn mark_abandoned_streams(&self, note: &str) -> Result<Vec<(String, i64)>, DocError> {
        let mut stamped = Vec::new();
        let mut chips_changed = false;
        for entry in self.doc.read_entries_shared()? {
            if entry.role != MessageRole::Assistant || entry.device_id != self.device_id {
                continue;
            }
            for part in &entry.parts {
                if let MessagePart::Tool {
                    id,
                    subagent_status: Some(SubagentStatus::Running),
                    ..
                } = part
                {
                    chips_changed |=
                        self.doc
                            .update_subagent_chip(id, None, Some("failed"), None)?;
                }
            }
            if entry.status == Some(MessageStatus::Streaming)
                && self
                    .doc
                    .set_message_status(&entry.id, MessageStatus::Aborted)?
            {
                let part_id = format!("{}-recovery", entry.id);
                if let Err(err) = self.doc.append_error_part(&entry.id, &part_id, note) {
                    tracing::warn!(thread = %self.thread_id, error = %err, "recovery note append failed");
                }
                stamped.push((entry.id.clone(), entry.created_at));
            }
        }
        if chips_changed || !stamped.is_empty() {
            self.publish_messages();
        }
        Ok(stamped)
    }

    pub fn note_turn_failure(&self, key: &str, note: &str) -> Result<(), DocError> {
        let id = format!("{key}-interrupted");
        if self.doc.read_entries_shared()?.iter().any(|entry| entry.id == id) {
            return Ok(());
        }
        self.doc.push_message(&SessionMessageEntry {
            id: id.clone(),
            role: MessageRole::Assistant,
            parts: Vec::new(),
            created_at: now_ms(),
            device_id: self.device_id.clone(),
            status: Some(MessageStatus::Aborted),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        })?;
        self.doc
            .append_error_part(&id, &format!("{id}-note"), note)?;
        self.publish_messages();
        Ok(())
    }

    pub(crate) fn publish_messages(&self) {
        let _import = lock(&self.transcript_import);
        self.publish_messages_locked();
    }

    fn publish_messages_locked(&self) {
        self.mirror_dirty.store(false, Ordering::Release);
        match self.doc.read_entries_shared() {
            Ok(entries) => {
                let replay_baseline =
                    lock(&self.transcript_history).snapshot(self.doc.doc(), &entries);
                let joined = pacific_doc::join_continuation_shared(entries);
                self.messages_tx.send_replace(TranscriptSnapshot {
                    entries: Arc::new(joined),
                    replay_baseline: replay_baseline.clone(),
                });
            }
            Err(err) => {
                tracing::warn!(thread = %self.thread_id, error = %err, "transcript read failed");
            }
        }
    }

    pub(crate) fn import_transcript<T>(&self, import: impl FnOnce() -> T) -> T {
        let _guard = lock(&self.transcript_import);
        import()
    }

    fn publish_messages_if_watched(&self) {
        let _import = lock(&self.transcript_import);
        if self.messages_tx.receiver_count() == 0 {
            self.mirror_dirty.store(true, Ordering::Release);
            self.messages_tx.send_replace(TranscriptSnapshot::default());
            self.doc.set_keep_read_cache(false);
            *lock(&self.transcript_history) = Default::default();
        } else {
            self.publish_messages_locked();
        }
    }

    pub(crate) fn transcript_is_long(&self) -> bool {
        let bytes = self
            .snapshot_bytes
            .load(Ordering::Relaxed)
            .max(self.persistence.as_ref().map_or(0, |p| p.snapshot_bytes()));
        bytes >= LONG_TRANSCRIPT_BYTES
    }

    fn resident_estimate(&self) -> usize {
        let bytes = self
            .snapshot_bytes
            .load(Ordering::Relaxed)
            .max(self.persistence.as_ref().map_or(0, |p| p.snapshot_bytes()));
        (bytes * RESIDENT_BYTES_PER_SNAPSHOT_BYTE).max(DOC_RESIDENT_FLOOR_BYTES)
            + self.doc.cached_bytes()
    }
}

impl DocHost {
    pub(crate) fn downgrade(&self) -> WeakDocHost {
        WeakDocHost(Arc::downgrade(&self.inner))
    }

    pub fn new(store: Arc<DocsStore>, config: DocHostConfig) -> Self {
        let host = Self {
            inner: Arc::new(DocHostInner {
                store,
                config,
                sessions: Mutex::new(None),
                quiesced: AtomicBool::new(false),
                quiesced_chats: Mutex::new(HashMap::new()),
                chat_quiesce_gen: AtomicU64::new(0),
                observed_host_epochs: Mutex::new(HashMap::new()),
                parked: AtomicBool::new(false),
                wake_epoch: AtomicU64::new(0),
                boot_recovery_finished: AtomicBool::new(false),
                quiesce_generation: AtomicU64::new(0),
                #[cfg(test)]
                wake_checks: AtomicUsize::new(0),
                dispatching: Arc::new(AtomicUsize::new(0)),
                workspace: OnceLock::new(),
                repos: OnceLock::new(),
                project_action_runtime: OnceLock::new(),
                shutdown: CancellationToken::new(),
                edge_disconnected: AtomicBool::new(false),
                sync_kick: Arc::new(tokio::sync::Notify::new()),
                remote_wake_kick: Arc::new(tokio::sync::Notify::new()),
                #[cfg(test)]
                scheduler_passes: AtomicUsize::new(0),
                #[cfg(test)]
                remote_wake_scans: AtomicUsize::new(0),
                tasks: TaskTracker::new(),
                handles: Mutex::new(HashMap::new()),
                document_loads: AtomicU64::new(0),
                focus_clock: AtomicU64::new(0),
                opening: Mutex::new(()),
                seeding: Mutex::new(HashSet::new()),
                seed_waiting: Mutex::new(HashSet::new()),
                drain_waiting: Mutex::new(HashSet::new()),
                sidecar_queue: Mutex::new(HashMap::new()),
                uploads: OnceLock::new(),
                connectivity: OnceLock::new(),
                connectivity_started: AtomicBool::new(false),
                workspace_wired: tokio::sync::Notify::new(),
                transfers: watch::channel(Vec::new()).0,
                held_active: Mutex::new(HashSet::new()),
                held_gate: Mutex::new(()),
                held_kick: tokio::sync::Notify::new(),
                held_status: watch::channel(Vec::new()).0,
                store_looks: Mutex::new(HashMap::new()),
                connectivity_grace: Mutex::new(DegradeGrace::default()),
                executing: Mutex::new(HashSet::new()),
                links: OnceLock::new(),
                http: reqwest::Client::builder()
                    .pool_max_idle_per_host(2)
                    .pool_idle_timeout(std::time::Duration::from_secs(10))
                    .connect_timeout(std::time::Duration::from_secs(15))
                    .read_timeout(std::time::Duration::from_secs(30))
                    .timeout(std::time::Duration::from_secs(30))
                    .build()
                    .unwrap_or_else(|_| reqwest::Client::new()),
            }),
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            host.spawn_sync_scheduler();
            host.spawn_remote_wake_delivery();
            host.resume_pending_sidecar_corrections();
        }
        host
    }

    pub(crate) fn spawn_worker(&self, fut: impl std::future::Future<Output = ()> + Send + 'static) {
        let cancel = self.inner.shutdown.clone();
        self.inner.tasks.spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = fut => {}
            }
        });
    }

    fn spawn_worker_on(
        &self,
        runtime: &tokio::runtime::Handle,
        fut: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        let cancel = self.inner.shutdown.clone();
        self.inner.tasks.spawn_on(
            async move {
                tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = fut => {}
                }
            },
            runtime,
        );
    }

    fn sessions(&self) -> Option<SessionsEngine> {
        lock(&self.inner.sessions).clone()
    }

    fn dispatch_guard(&self) -> Option<DispatchGuard> {
        self.inner.dispatching.fetch_add(1, Ordering::SeqCst);
        let guard = DispatchGuard(self.inner.dispatching.clone());
        (!self.inner.quiesced.load(Ordering::SeqCst)).then_some(guard)
    }

    pub async fn quiesce_for_sleep(&self) -> Result<(), String> {
        self.quiesce_for_sleep_opts(false, false).await
    }

    pub async fn quiesce_for_sleep_opts(
        &self,
        park: bool,
        force_checkpoint: bool,
    ) -> Result<(), String> {
        self.quiesce_for_sleep_managed(park, force_checkpoint, true)
            .await
    }

    pub async fn quiesce_for_sleep_managed(
        &self,
        park: bool,
        force_checkpoint: bool,
        spawn_internal_watchdog: bool,
    ) -> Result<(), String> {
        let was_parked = self.inner.parked.load(Ordering::SeqCst);
        let generation = if was_parked && !park {
            self.inner.quiesce_generation.load(Ordering::SeqCst)
        } else {
            self.inner.quiesce_generation.fetch_add(1, Ordering::SeqCst) + 1
        };
        self.inner.quiesced.store(true, Ordering::SeqCst);
        let dispatch_wait = if force_checkpoint {
            std::time::Duration::from_secs(2)
        } else {
            std::time::Duration::from_secs(10)
        };
        let deadline = tokio::time::Instant::now() + dispatch_wait;
        while self.inner.dispatching.load(Ordering::SeqCst) > 0 {
            if tokio::time::Instant::now() >= deadline {
                if force_checkpoint {
                    tracing::warn!("force-checkpoint parking while dispatch is still draining");
                    break;
                }
                if !was_parked {
                    self.lift_quiesce();
                }
                return Err("work is still being dispatched".into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        if !force_checkpoint {
            let running = self
                .sessions()
                .map_or(0, |sessions| sessions.active_count());
            let background = self
                .sessions()
                .map_or(0, |sessions| sessions.background_count());
            let busy = if running > 0 {
                Some(format!("{running} chat(s) have a turn in flight"))
            } else if background > 0 {
                Some(format!("{background} chat(s) have background work running"))
            } else if self.has_waiting_commands() {
                Some("a message is waiting to run".to_string())
            } else {
                None
            };
            if let Some(why) = busy {
                if !was_parked {
                    self.lift_quiesce();
                }
                return Err(why);
            }
        }
        if let Err(why) = self.checkpoint_relayed_threads_for_sleep().await {
            if force_checkpoint {
                tracing::warn!(error = %why, "force-checkpoint parking despite thread checkpoint error");
            } else {
                if !was_parked {
                    self.lift_quiesce();
                }
                return Err(why);
            }
        }
        if park {
            // Stay parked across Boat's 10-minute warm-machine window until wake_from_park(),
            // with a 20-minute wall-time safety valve in case both stop and abort-park fail.
            self.inner.parked.store(true, Ordering::SeqCst);
            if spawn_internal_watchdog {
                let host = self.clone();
                self.spawn_worker(async move {
                    tokio::time::sleep(PARK_WATCHDOG_LEASE).await;
                    if host.inner.quiesce_generation.load(Ordering::SeqCst) == generation
                        && host.inner.parked.load(Ordering::SeqCst)
                    {
                        tracing::warn!(
                            "park watchdog lease expired after {}s without wake; self-unparking",
                            PARK_WATCHDOG_LEASE.as_secs()
                        );
                        host.wake_from_park();
                    }
                });
            }
            return Ok(());
        }
        let host = self.clone();
        self.spawn_worker(async move {
            tokio::time::sleep(QUIESCE_LEASE).await;
            if host.inner.quiesce_generation.load(Ordering::SeqCst) == generation
                && !host.inner.parked.load(Ordering::SeqCst)
            {
                tracing::warn!(
                    "quiesced for a sleep that never stopped this engine; resuming work"
                );
                host.lift_quiesce();
            }
        });
        Ok(())
    }

    pub fn quiesce_generation(&self) -> u64 {
        self.inner.quiesce_generation.load(Ordering::SeqCst)
    }

    pub fn is_parked(&self) -> bool {
        self.inner.parked.load(Ordering::SeqCst)
    }

    pub fn is_quiesced(&self) -> bool {
        self.inner.quiesced.load(Ordering::SeqCst)
    }

    pub fn wake_epoch(&self) -> u64 {
        self.inner.wake_epoch.load(Ordering::SeqCst)
    }

    pub fn next_wake_epoch(&self) -> u64 {
        self.inner.wake_epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn wake_from_park(&self) -> bool {
        let was_parked = self.inner.parked.swap(false, Ordering::SeqCst);
        self.lift_quiesce();
        was_parked
    }

    pub fn hold_work(&self) {
        self.inner.quiesced.store(true, Ordering::SeqCst);
    }

    pub fn quiesce_chat(&self, chat_id: &str) -> Result<(), String> {
        self.quiesce_chat_with_gen(chat_id).map(|_| ())
    }

    pub fn quiesce_chat_with_gen(&self, chat_id: &str) -> Result<u64, String> {
        if self.inner.dispatching.load(Ordering::SeqCst) > 0 {
            return Err("work is still being dispatched".into());
        }
        if let Some(sessions) = self.sessions() {
            if sessions.turn_in_flight(chat_id) {
                return Err("chat has an active turn in flight".into());
            }
            if sessions.background_count_for(chat_id) > 0 {
                return Err("chat has background work running".into());
            }
        }
        let token = self
            .inner
            .chat_quiesce_gen
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        lock(&self.inner.quiesced_chats)
            .insert(chat_id.to_owned(), (token, std::time::Instant::now()));
        let host = self.clone();
        let cid = chat_id.to_owned();
        self.spawn_worker(async move {
            tokio::time::sleep(QUIESCE_LEASE).await;
            host.lift_chat_quiesce_gen(&cid, token);
        });
        Ok(token)
    }

    pub fn is_chat_quiesced(&self, chat_id: &str) -> bool {
        let mut map = lock(&self.inner.quiesced_chats);
        match map.get(chat_id) {
            Some((_, started)) if started.elapsed() < QUIESCE_LEASE => true,
            Some(_) => {
                map.remove(chat_id);
                false
            }
            None => false,
        }
    }

    pub fn lift_chat_quiesce(&self, chat_id: &str) {
        let removed = lock(&self.inner.quiesced_chats).remove(chat_id).is_some();
        if !removed || self.is_quiesced() || !self.is_host(chat_id) {
            return;
        }
        let handle = lock(&self.inner.handles).get(chat_id).cloned();
        if let Some(handle) = handle {
            let host = self.clone();
            self.spawn_worker(async move {
                host.drain_commands(&handle).await;
                host.drain_queue(&handle).await;
            });
        }
    }

    pub fn lift_chat_quiesce_gen(&self, chat_id: &str, expected_gen: u64) {
        let removed = {
            let mut map = lock(&self.inner.quiesced_chats);
            if map.get(chat_id).is_some_and(|(g, _)| *g == expected_gen) {
                map.remove(chat_id).is_some()
            } else {
                false
            }
        };
        if !removed || self.is_quiesced() || !self.is_host(chat_id) {
            return;
        }
        let handle = lock(&self.inner.handles).get(chat_id).cloned();
        if let Some(handle) = handle {
            let host = self.clone();
            self.spawn_worker(async move {
                host.drain_commands(&handle).await;
                host.drain_queue(&handle).await;
            });
        }
    }

    pub fn lift_quiesce(&self) {
        self.inner.boot_recovery_finished.store(true, Ordering::Release);
        if !self.inner.quiesced.swap(false, Ordering::SeqCst) {
            return;
        }
        let handles: Vec<_> = lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            let host = self.clone();
            self.spawn_worker(async move {
                host.drain_commands(&handle).await;
                host.drain_queue(&handle).await;
            });
        }
    }

    async fn settle_rolled_back_turn(&self, weak: Weak<ThreadDocHandle>) {
        const CATCH_UP_WAIT: std::time::Duration = std::time::Duration::from_secs(120);
        let deadline = tokio::time::Instant::now() + CATCH_UP_WAIT;
        let handle = loop {
            let Some(handle) = weak.upgrade() else {
                return;
            };
            let caught_up = self.inner.config.edge.is_none()
                || lock(&handle.thread2).as_ref().is_some_and(|c| c.caught_up());
            if caught_up {
                break handle;
            }
            drop(handle);
            if tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        };
        let Some(sessions) = self.sessions() else {
            return;
        };
        if !self.is_host(&handle.thread_id)
            || sessions.has_run(&handle.thread_id)
            || sessions.reviving(&handle.thread_id)
        {
            return;
        }
        let Ok(commands) = handle.doc.read_commands() else {
            return;
        };
        let is_processed = |id: &str| self.inner.store.is_processed(id).unwrap_or(true);
        if commands.iter().any(|c| {
            c.status == SessionCommandStatus::Pending || lock(&self.inner.executing).contains(&c.id)
        }) {
            return;
        }
        let stamped = match handle.mark_abandoned_streams(ROLLED_BACK_NOTE) {
            Ok(stamped) => stamped,
            Err(err) => {
                tracing::warn!(thread = %handle.thread_id, error = %err, "settling a lost turn failed");
                return;
            }
        };
        if !stamped.is_empty() {
            tracing::warn!(thread = %handle.thread_id, "a turn was lost with this machine's disk");
            return;
        }
        let Ok(entries) = handle.doc.read_entries_shared() else {
            return;
        };
        let Some(last) = entries.last().filter(|entry| entry.role == MessageRole::User) else {
            return;
        };
        let lost = commands.iter().any(|c| {
            matches!(&c.payload, SessionCommandPayload::Run { message_id, .. } if *message_id == last.id)
                && c.status == SessionCommandStatus::Applied
                && !is_processed(&c.id)
        });
        if lost {
            tracing::warn!(thread = %handle.thread_id, "a turn was lost with this machine's disk");
            if let Err(err) = handle.note_turn_failure(&last.id, ROLLED_BACK_NOTE) {
                tracing::warn!(thread = %handle.thread_id, error = %err, "noting a lost turn failed");
            }
        }
    }

    pub(crate) fn has_waiting_commands(&self) -> bool {
        let handles: Vec<_> = lock(&self.inner.handles).values().cloned().collect();
        let is_processed = |id: &str| self.inner.store.is_processed(id).unwrap_or(false);
        handles.iter().any(|handle| {
            self.is_host(&handle.thread_id)
                && handle.doc.read_commands().is_ok_and(|commands| {
                    commands
                        .iter()
                        .any(|c| c.status == SessionCommandStatus::Pending && !is_processed(&c.id))
                })
        })
    }

    pub fn set_sessions(&self, sessions: SessionsEngine) {
        let statuses = sessions.watch_sessions();
        {
            let mut slot = lock(&self.inner.sessions);
            if slot.is_none() {
                *slot = Some(sessions);
            }
        }
        let handles: Vec<_> = lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            let host = self.clone();
            self.spawn_worker(async move {
                host.drain_commands(&handle).await;
                host.drain_queue(&handle).await;
            });
        }
        self.spawn_queue_flush_watcher(statuses);
    }

    fn spawn_queue_flush_watcher(&self, mut statuses: watch::Receiver<Vec<pacific_proto::Session>>) {
        let host = self.clone();
        self.spawn_worker(async move {
            while statuses.changed().await.is_ok() {
                let handles: Vec<_> = lock(&host.inner.handles).values().cloned().collect();
                for handle in handles {
                    host.drain_queue(&handle).await;
                }
            }
        });
    }

    pub async fn shutdown_workers(&self) {
        self.inner.shutdown.cancel();
        self.inner.tasks.close();
        self.inner.tasks.wait().await;
        let clients: Vec<_> = lock(&self.inner.handles)
            .values()
            .filter_map(|handle| lock(&handle.thread2).take())
            .collect();
        futures::future::join_all(clients.into_iter().map(|client| client.shutdown())).await;
        let host = self.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || host.flush_all()).await {
            tracing::error!(%error, "shutdown snapshot flush failed");
        }
        let handles = std::mem::take(&mut *lock(&self.inner.handles));
        drop(handles);
        lock(&self.inner.seeding).clear();
        lock(&self.inner.seed_waiting).clear();
        lock(&self.inner.sessions).take();
    }

    pub fn pause_all_queues(&self) {
        let handles: Vec<_> = lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            handle.queue_paused.store(true, Ordering::Release);
        }
    }

    #[doc(hidden)]
    pub fn retirement_probe(&self) -> Box<dyn Fn() -> bool + Send + Sync> {
        let weak = Arc::downgrade(&self.inner);
        Box::new(move || weak.upgrade().is_none())
    }

    pub fn set_repos(&self, repos: crate::repos::Repos) {
        let _ = self.inner.repos.set(repos);
    }

    pub fn set_project_action_runtime(
        &self,
        project_actions: ProjectActionsStore,
        terminals: Terminals,
    ) {
        let _ = self
            .inner
            .project_action_runtime
            .set((project_actions, terminals));
    }

    pub fn set_uploads(&self, uploads: crate::uploads::Uploads) {
        let _ = self.inner.uploads.set(uploads);
        if tokio::runtime::Handle::try_current().is_ok() {
            self.resume_held_sends();
        }
    }

    pub fn set_links(&self, links: Arc<pacific_rpc::LinkCache>) {
        let _ = self.inner.links.set(links);
    }

    pub fn boot_recovery_finished(&self) {
        self.inner.boot_recovery_finished.store(true, Ordering::Release);
        self.kick_drains();
    }

    fn thaw_recovered_queue(&self, handle: &ThreadDocHandle, sessions: &SessionsEngine) {
        if !handle.queue_frozen_by_recovery.load(Ordering::Acquire)
            || !pacific_proto::is_cloud_device(&self.inner.config.device_id, "")
            || !self.inner.boot_recovery_finished.load(Ordering::Acquire)
            || sessions.revival_pending(&handle.thread_id)
        {
            return;
        }
        if handle.queue_frozen_by_recovery.swap(false, Ordering::AcqRel) {
            handle.queue_paused.store(false, Ordering::Release);
        }
    }

    pub fn kick_drains(&self) {
        let handles: Vec<Arc<ThreadDocHandle>> =
            lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            let host = self.clone();
            self.spawn_worker(async move {
                host.drain_commands(&handle).await;
                host.drain_queue(&handle).await;
            });
        }
    }

    pub fn set_workspace(&self, workspace: WorkspaceHost) {
        let threads = workspace.watch_threads();
        if self.inner.workspace.set(workspace).is_ok() {
            self.inner.workspace_wired.notify_one();
            self.spawn_cutover_watcher(threads);
            self.spawn_migration_sweep();
            self.kick_sync();
            self.inner.remote_wake_kick.notify_one();
        }
    }

    fn spawn_migration_sweep(&self) {
        const TICK: std::time::Duration = std::time::Duration::from_secs(30);
        const RETRY_GAP_MS: i64 = 10 * 60 * 1000;
        let host = self.clone();
        self.spawn_worker(async move {
            let mut attempted: HashMap<String, i64> = HashMap::new();
            loop {
                tokio::time::sleep(TICK).await;
                let Some(edge) = host.inner.config.edge.clone() else {
                    return;
                };
                let Some(ws) = host.workspace() else { continue };
                let threads: Vec<pacific_proto::Thread> = ws.watch_threads().borrow().clone();
                let device = host.inner.config.device_id.clone();
                let now = now_ms();
                let candidate = threads.into_iter().find(|c| {
                    c.device_id == device
                        && c.room_gen.unwrap_or(1) < 2
                        && !attempted
                            .get(&c.id)
                            .is_some_and(|t| now - *t <= RETRY_GAP_MS)
                });
                let Some(thread) = candidate else { continue };
                attempted.insert(thread.id.clone(), now);
                let cached = lock(&host.inner.handles).get(&thread.id).cloned();
                match cached {
                    Some(handle) => {
                        if handle.room_gen < 2 && !handle.retired.load(Ordering::Relaxed) {
                            tracing::debug!(thread = %thread.id, "migration sweep: arming seed on warm s2 thread");
                            host.spawn_thread2_seed_when_quiet(edge, &thread.id, &handle);
                        }
                    }
                    None => {
                        tracing::debug!(thread = %thread.id, "migration sweep: opening cold s2 thread to seed");
                        if let Err(err) = host.open(&thread.id) {
                            tracing::warn!(thread = %thread.id, error = %err, "migration sweep open failed");
                        }
                    }
                }
            }
        });
    }

    fn spawn_cutover_watcher(&self, mut threads: watch::Receiver<Vec<pacific_proto::Thread>>) {
        let host = self.clone();
        self.spawn_worker(async move {
            loop {
                if threads.changed().await.is_err() {
                    return;
                }
                let flipped: Vec<String> = threads
                    .borrow_and_update()
                    .iter()
                    .filter(|c| c.room_gen.unwrap_or(1) >= 2)
                    .map(|c| c.id.clone())
                    .collect();
                if flipped.is_empty() {
                    continue;
                }
                let mut dropped: Vec<String> = Vec::new();
                let mut stuck_live: Vec<(String, Arc<ThreadDocHandle>)> = Vec::new();
                {
                    let mut handles = lock(&host.inner.handles);
                    for thread_id in flipped {
                        let Some(handle) = handles.get(&thread_id) else {
                            continue;
                        };
                        if handle.room_gen >= 2 {
                            continue;
                        }
                        let live_writer = Arc::strong_count(&handle.doc) > 1;
                        if live_writer {
                            stuck_live.push((thread_id, handle.clone()));
                            continue;
                        }
                        handle.retired.store(true, Ordering::Relaxed);
                        handles.remove(&thread_id);
                        tracing::info!(thread = %thread_id,
                            "s2 handle dropped on chat2 cutover; watchers resubscribe onto the new room");
                        dropped.push(thread_id);
                    }
                }
                for (thread_id, handle) in stuck_live {
                    if host.is_host(&thread_id)
                        && let Some(edge) = host.inner.config.edge.clone()
                    {
                        host.spawn_thread2_seed_when_quiet(edge, &thread_id, &handle);
                    }
                }
                for thread_id in dropped {
                    if !host.is_host(&thread_id) {
                        continue;
                    }
                    match host.open(&thread_id) {
                        Ok(_) => tracing::info!(thread = %thread_id,
                            "reopened as chat2 after cutover drop (host, pending work possible)"),
                        Err(err) => tracing::warn!(thread = %thread_id, error = %err,
                            "chat2 reopen after cutover drop failed"),
                    }
                }
            }
        });
    }

    pub fn workspace(&self) -> Option<&WorkspaceHost> {
        self.inner.workspace.get()
    }

    pub fn device_id(&self) -> &str {
        &self.inner.config.device_id
    }

    pub fn open(&self, thread_id: &str) -> Result<Arc<ThreadDocHandle>, EngineError> {
        let handle = self.open_local(thread_id)?;
        Self::note_reopen(&handle);
        self.activate_sync(&handle);
        Ok(handle)
    }

    pub fn focus_thread(&self, thread_id: &str) -> Result<(), EngineError> {
        let handle = self.open_local(thread_id)?;
        let focus = self.inner.focus_clock.fetch_add(1, Ordering::AcqRel) + 1;
        handle.last_focus.fetch_max(focus, Ordering::AcqRel);
        Self::note_reopen(&handle);
        self.activate_sync(&handle);
        Ok(())
    }

    fn note_reopen(handle: &ThreadDocHandle) {
        lock(&handle.reopen).opened = now_ms();
    }

    fn serve_reopen(&self, handle: &ThreadDocHandle) -> bool {
        let (opened, pending) = {
            let reopen = lock(&handle.reopen);
            (reopen.opened, reopen.pending.is_some())
        };
        if opened == 0 && !pending {
            return false;
        }
        if !pending && self.is_host(&handle.thread_id) {
            lock(&handle.reopen).opened = 0;
            return false;
        }
        let relay = lock(&handle.relay).clone();
        let client = lock(&handle.thread2);
        let mut reopen = lock(&handle.reopen);
        let opened = std::mem::take(&mut reopen.opened);
        let Some(client) = client.as_ref() else {
            reopen.pending = None;
            return false;
        };
        let now = now_ms();
        if opened != 0
            && reopen.pending.is_none()
            && now - reopen.asked_at >= REOPEN_REFRESH_SPACING_MS
        {
            reopen.asked_at = now;
            let catch_up = client.request_catch_up();
            let host = relay
                .as_ref()
                .filter(|_| client.relay_room())
                .map(|state| state.relay.ask_host());
            reopen.pending = Some(PendingRefresh { catch_up, host, since: now });
            tracing::info!(thread = %handle.thread_id, asks_host = host.is_some(),
                "chat2 reopened while connected; asking the room for anything missed");
        }
        let Some(pending) = reopen.pending else {
            return false;
        };
        let caught_up = client.catch_up_completed(pending.catch_up);
        let answered = pending.host.is_none_or(|ticket| {
            relay.as_ref().is_some_and(|state| state.relay.host_answered(ticket))
        });
        let elapsed_ms = now - pending.since;
        if caught_up && answered {
            reopen.pending = None;
            tracing::info!(thread = %handle.thread_id, elapsed_ms, host_asked = pending.host.is_some(),
                "chat2 reopen: caught up");
            return false;
        }
        if elapsed_ms < REOPEN_REFRESH_DEADLINE_MS {
            return true;
        }
        reopen.pending = None;
        if caught_up {
            tracing::info!(thread = %handle.thread_id, elapsed_ms,
                "chat2 reopen: rows caught up; the host hasn't answered yet");
        } else {
            tracing::info!(thread = %handle.thread_id, elapsed_ms,
                "chat2 reopen: catch-up didn't finish; redialing");
            client.redial();
        }
        false
    }

    pub fn open_local(&self, thread_id: &str) -> Result<Arc<ThreadDocHandle>, EngineError> {
        if thread_id.is_empty() {
            return Err(EngineError::Other("a thread needs an id".into()));
        }
        let thread_row = self
            .workspace()
            .and_then(|w| w.thread(thread_id).ok().flatten());
        let registry_gen = match thread_row.as_ref() {
            Some(row) => row.room_gen.unwrap_or(1),
            None => 2,
        };
        {
            let mut handles = lock(&self.inner.handles);
            if let Some(handle) = handles.get(thread_id) {
                let stale = registry_gen >= 2 && handle.room_gen < 2;
                if (stale || handle.retired.load(Ordering::Relaxed)) && !self.pinned(handle) {
                    handle.retired.store(true, Ordering::Relaxed);
                    handles.remove(thread_id);
                } else {
                    handle.touch();
                    return Ok(handle.clone());
                }
            }
        }
        let opening = lock(&self.inner.opening);
        if let Some(handle) = lock(&self.inner.handles).get(thread_id) {
            handle.touch();
            return Ok(handle.clone());
        }
        self.inner.document_loads.fetch_add(1, Ordering::Relaxed);
        let stored = self.inner.store.load_snapshot_with_cursor(thread_id)?;
        let stored_epoch = stored.as_ref().map(|(_, _, e)| *e).unwrap_or(0);
        let room_gen = if stored_epoch >= crate::thread2_host::THREAD2_DOC_EPOCH {
            if registry_gen < 2
                && let Some(ws) = self.workspace()
            {
                let _ = ws.set_thread_room_gen(thread_id, 2);
                tracing::info!(thread = %thread_id,
                    "completed interrupted chat2 flip (local epoch 2, registry said s2)");
            }
            2
        } else {
            registry_gen
        };
        let deferred_adoption = room_gen >= 2
            && stored_epoch < crate::thread2_host::THREAD2_DOC_EPOCH
            && self.inner.config.edge.is_none()
            && stored.is_some();
        let mut snapshot_len = 0usize;
        let mut thread2_cursor = 0u64;
        let mut requeue_commands: Vec<SessionCommandEntry> = Vec::new();
        let doc = if room_gen >= 2 {
            match stored {
                Some((bytes, cursor, epoch)) if epoch >= crate::thread2_host::THREAD2_DOC_EPOCH => {
                    snapshot_len = bytes.len();
                    thread2_cursor = cursor;
                    let raw = loro::LoroDoc::new();
                    raw.import(&bytes)
                        .map_err(|e| EngineError::Other(format!("snapshot import failed: {e}")))?;
                    SessionDoc::from_doc(raw)
                }
                Some((bytes, _cursor, epoch)) if self.inner.config.edge.is_none() => {
                    tracing::info!(thread = %thread_id, old_epoch = epoch,
                        "chat2 adopt deferred (no edge configured)");
                    snapshot_len = bytes.len();
                    let raw = loro::LoroDoc::new();
                    raw.import(&bytes)
                        .map_err(|e| EngineError::Other(format!("snapshot import failed: {e}")))?;
                    SessionDoc::from_doc(raw)
                }
                Some((bytes, _cursor, epoch)) => {
                    tracing::info!(thread = %thread_id, old_epoch = epoch,
                        "chat2 adopt: discarding pre-chat2 local doc (rollback copy kept)");
                    let rollback_id = format!("{thread_id}.pre-chat2");
                    if matches!(self.inner.store.load_snapshot(&rollback_id), Ok(None)) {
                        let _ = self.inner.store.save_snapshot(&rollback_id, &bytes);
                    }
                    if let Ok(raw) = {
                        let old = loro::LoroDoc::new();
                        old.import(&bytes).map(|_| old)
                    } {
                        let old_doc = SessionDoc::from_doc(raw);
                        if let Ok(commands) = old_doc.read_commands() {
                            requeue_commands = commands
                                .into_iter()
                                .filter(|c| {
                                    c.status == SessionCommandStatus::Pending
                                        && c.issued_by == self.inner.config.device_id
                                })
                                .collect();
                        }
                    }
                    SessionDoc::init(thread_id)?
                }
                None => {
                    let doc = SessionDoc::init(thread_id)?;
                    if let Ok(snapshot) = doc.export_snapshot() {
                        let _ = self.inner.store.save_snapshot_with_cursor(
                            thread_id,
                            &snapshot,
                            0,
                            crate::thread2_host::THREAD2_DOC_EPOCH,
                        );
                    }
                    doc
                }
            }
        } else {
            match stored {
                Some((bytes, _, _)) => {
                    snapshot_len = bytes.len();
                    let raw = loro::LoroDoc::new();
                    raw.import(&bytes)
                        .map_err(|e| EngineError::Other(format!("snapshot import failed: {e}")))?;
                    SessionDoc::from_doc(raw)
                }
                None => SessionDoc::init(thread_id)?,
            }
        };
        let mut parked_retirement: Option<(String, i64)> = None;
        if room_gen >= 2 {
            for (_, bytes) in self.inner.store.pending_thread_updates(thread_id)? {
                doc.import(&bytes)
                    .map_err(|e| EngineError::Other(e.to_string()))?;
            }
            let (received, _) = self.inner.store.pending_thread_inbox(thread_id)?;
            for bytes in received {
                if let Err(err) = doc.import(&bytes) {
                    tracing::warn!(thread = %thread_id, error = %err, "thread relay: couldn't replay a kept update");
                }
            }
            let parked_key = crate::thread2_host::parked_inbox(thread_id);
            let (parked, newest) = self.inner.store.pending_thread_inbox(&parked_key)?;
            if !parked.is_empty() {
                let mut waiting = false;
                for bytes in &parked {
                    match doc.import(bytes) {
                        Ok(status) => waiting |= status.pending.is_some(),
                        Err(err) => tracing::warn!(thread = %thread_id, error = %err, "thread relay: couldn't replay a parked update"),
                    }
                }
                if !waiting {
                    parked_retirement = Some((parked_key, newest));
                }
            }
        }
        let doc = Arc::new(doc);
        let persistence = (room_gen >= 2 && !deferred_adoption).then(|| {
            crate::thread_persistence::ThreadPersistence::new(
                &doc,
                self.inner.store.clone(),
                thread_id.to_string(),
                thread2_cursor,
            )
        });
        if let Some((parked_key, newest)) = parked_retirement {
            match &persistence {
                Some(persistence) => {
                    persistence.dirty(true);
                    persistence.flush_sync();
                    if persistence.is_clean() {
                        self.inner.store.retire_thread_inbox(&parked_key, newest)?;
                    }
                }
                None => tracing::info!(thread = %thread_id, "parked updates replayed; kept until a chat2 save holds them"),
            }
        }
        let changed_persistence = persistence.clone();

        let (changed_tx, changed_rx) = watch::channel(0u64);
        let (messages_tx, _) = watch::channel(TranscriptSnapshot::default());
        let transcript_history = Arc::new(Mutex::new(
            crate::transcript_history::TranscriptHistory::default(),
        ));
        let history = transcript_history.clone();
        let watched = messages_tx.clone();
        let weak_doc = Arc::downgrade(&doc);
        let sub = doc.doc().subscribe_root(Arc::new(move |diff| {
            if watched.receiver_count() > 0 {
                if let Some(doc) = weak_doc.upgrade() {
                    lock(&history).observe(doc.doc(), &diff);
                }
            } else {
                *lock(&history) = Default::default();
            }
            if let Some(persistence) = &changed_persistence {
                persistence.dirty(false);
            }
            changed_tx.send_modify(|v| *v = v.wrapping_add(1));
        }));
        let initial_queue = doc.read_queue().unwrap_or_default();
        let recovered_queue_pending = !initial_queue.is_empty();
        let (queue_tx, _) = watch::channel(initial_queue);

        doc.set_keep_read_cache(false);
        let handle = Arc::new(ThreadDocHandle {
            thread_id: thread_id.to_string(),
            device_id: self.inner.config.device_id.clone(),
            doc: doc.clone(),
            sync_kick: self.inner.sync_kick.clone(),
            unwatch_waiter: Arc::new(AtomicBool::new(false)),
            unwatch_cancel: CancellationToken::new(),
            runtime: tokio::runtime::Handle::try_current().ok(),
            messages_tx,
            transcript_import: Mutex::default(),
            transcript_history,
            queue_tx,
            changes: changed_rx.clone(),
            drain_lock: tokio::sync::Mutex::new(()),
            command_drain_lock: tokio::sync::Mutex::new(()),
            steered_rows: Mutex::new(Vec::new()),
            held_sends: Mutex::new(HashMap::new()),
            stopped_by: Mutex::new(None),
            queue_paused: AtomicBool::new(recovered_queue_pending),
            queue_frozen_by_recovery: AtomicBool::new(recovered_queue_pending),
            mirror_dirty: AtomicBool::new(true),
            last_access: AtomicI64::new(now_ms()),
            last_focus: AtomicU64::new(0),
            sync_focus_served: AtomicU64::new(0),
            snapshot_bytes: AtomicUsize::new(snapshot_len),
            room_gen,
            retired: AtomicBool::new(false),
            checkpointing: Arc::new(AtomicBool::new(false)),
            thread2: Mutex::new(None),
            sync_started: AtomicBool::new(false),
            sync_requested: AtomicBool::new(false),
            sync_background: AtomicBool::new(false),
            sync_last_started: AtomicI64::new(0),
            sync_wait_since: AtomicI64::new(0),
            sync_service_until: AtomicI64::new(0),
            sync_wake_version: AtomicI64::new(0),
            sync_wake_ticket: AtomicU64::new(0),
            wake_durable_mark: AtomicU64::new(0),
            sync_cancel: Mutex::new(CancellationToken::new()),
            writers: Arc::new(AtomicUsize::new(0)),
            persistence,
            thread2_pending_local: Mutex::new(Vec::new()),
            relay_import_publish: Mutex::new(RelayImportPublishState::default()),
            publication_failed: AtomicBool::new(false),
            checkpoint_barrier: AtomicBool::new(
                self.inner.config.edge.is_some()
                    && room_gen >= 2
                    && self
                        .inner
                        .store
                        .has_rejected_thread_updates(thread_id)
                        .unwrap_or(false),
            ),
            checkpoint_barrier_lock: Mutex::new(()),
            barrier_wake: Arc::new(tokio::sync::Notify::new()),
            checkpoint_too_large_vv: Mutex::new(None),
            thread2_local_sub: Mutex::new(None),
            relay: Mutex::new(None),
            reopen: Mutex::new(ReopenRefresh::default()),
            sync_caught_up_logged: AtomicBool::new(false),
            _sub: sub,
        });
        self.arm_existing_queue_edit_expiries(&handle);

        if self.inner.config.edge.is_some() {
            if room_gen >= 2 {
                if !self.inner.store.thread_outbox_initialized(thread_id)? {
                    match crate::thread2_host::publication_updates(doc.doc())
                        .map_err(EngineError::Other)?
                    {
                        crate::thread2_host::CappedExport::Chunks(updates) => {
                            self.inner.store.initialize_thread_outbox(thread_id, &updates)?;
                        }
                        crate::thread2_host::CappedExport::NeedsCheckpoint { blob } => {
                            tracing::warn!(
                                thread = %thread_id,
                                bytes = blob.len(),
                                "chat2: initial publication contains indivisible oversized op; scheduling checkpoint recovery"
                            );
                            self.inner
                                .store
                                .initialize_thread_outbox_rejected(thread_id, &blob)?;
                            handle.note_checkpoint_barrier();
                        }
                    }
                }
                let weak_push = Arc::downgrade(&handle);
                let publication_store = self.inner.store.clone();
                let own_order = Mutex::new(crate::thread2_host::OwnOpsOrder::new(doc.doc()));
                let sub = doc
                    .doc()
                    .subscribe_local_update(Box::new(move |bytes: &Vec<u8>| {
                        if let Some(handle) = weak_push.upgrade() {
                            handle.wake_checkpoint_if_parked_for_size();
                            let exported = {
                                let mut order = lock(&own_order);
                                let exported = order.order(handle.doc.doc(), bytes);
                                let mut state = lock(&handle.relay_import_publish);
                                if state.in_flight > 0 {
                                    state.deferred.push(exported);
                                    return true;
                                }
                                exported
                            };
                            handle.publish_local_export(&publication_store, exported);
                        }
                        true
                    }));
                *lock(&handle.thread2_local_sub) = Some(sub);
                for command in &requeue_commands {
                    let _ = doc.queue_command(command);
                }
            }
        }
        lock(&self.inner.handles).insert(thread_id.to_string(), handle.clone());
        drop(opening);
        self.kick_sync();
        self.spawn_worker(thread_task(self.clone(), Arc::downgrade(&handle), changed_rx));
        self.evict_over_budget();
        Ok(handle)
    }

    pub fn enqueue_wakeup(&self, thread_id: &str) -> Result<(), EngineError> {
        self.inner
            .store
            .schedule_sync_job(thread_id, if thread_id == "*" { "reconcile" } else { "wake" })?;
        Ok(())
    }

    pub fn activate_sync(&self, handle: &Arc<ThreadDocHandle>) {
        handle.sync_background.store(false, Ordering::Release);
        if !handle.sync_started.load(Ordering::Acquire) {
            let _ = handle.sync_wait_since.compare_exchange(
                0,
                now_ms(),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        if self.inner.config.edge.is_some() && !self.inner.edge_disconnected.load(Ordering::Acquire)
        {
            handle.sync_requested.store(true, Ordering::Release);
            self.kick_sync();
        }
    }

    pub(crate) fn kick_sync(&self) {
        self.inner.sync_kick.notify_one();
    }

    fn prepare_sync_admission(
        &self,
        handle: &ThreadDocHandle,
        wake_version: Option<i64>,
    ) -> Result<Option<SyncAdmission>, EngineError> {
        if handle.room_gen >= 2 {
            return Ok(Some(SyncAdmission::Join));
        }
        let row = match self.workspace() {
            Some(workspace) => workspace.thread(&handle.thread_id)?,
            None => None,
        };
        match row {
            None => Ok(Some(SyncAdmission::Seed)),
            Some(row) if row.device_id == self.inner.config.device_id => {
                Ok(Some(SyncAdmission::Seed))
            }
            Some(row) if row.room_gen.unwrap_or(1) < 2 => {
                if let Some(version) = wake_version {
                    self.inner
                        .store
                        .complete_sync_job(&handle.thread_id, "wake", version)?;
                }
                handle.sync_requested.store(false, Ordering::Release);
                Ok(None)
            }
            Some(_) => Ok(None),
        }
    }

    fn prepare_stored_sync_admission(
        &self,
        thread_id: &str,
        wake_version: Option<i64>,
    ) -> Result<Option<SyncAdmission>, EngineError> {
        if self.inner.store.snapshot_epoch(thread_id)? >= crate::thread2_host::THREAD2_DOC_EPOCH {
            return Ok(Some(SyncAdmission::Join));
        }
        let row = match self.workspace() {
            Some(ws) => ws.thread(thread_id)?,
            None => None,
        };
        match row {
            None => Ok(Some(SyncAdmission::Join)),
            Some(row) if row.room_gen.unwrap_or(1) >= 2 => Ok(Some(SyncAdmission::Join)),
            Some(row) if row.device_id == self.inner.config.device_id => {
                Ok(Some(SyncAdmission::Seed))
            }
            Some(_) => {
                if let Some(version) = wake_version {
                    self.inner
                        .store
                        .complete_sync_job(thread_id, "wake", version)?;
                }
                Ok(None)
            }
        }
    }

    fn spawn_sync_scheduler(&self) {
        let weak = Arc::downgrade(&self.inner);
        let kick = self.inner.sync_kick.clone();
        let mut jobs = self.inner.store.watch_sync_jobs();
        let mut outbox = self.inner.store.watch_outbox();
        let mut socket_contention = pacific_sync::budget::shared().watch_socket_contention();
        self.spawn_worker(async move {
            use futures::{StreamExt, stream::FuturesUnordered};
            let mut registry_threads: Option<watch::Receiver<Vec<pacific_proto::Thread>>> = None;
            let mut registry_synced: Option<watch::Receiver<bool>> = None;
            let mut busy = true;
            let mut last_pass: Option<tokio::time::Instant> = None;
            let mut turn = 0u64;
            let mut disk_cursor = String::new();
            let mut handoff: Option<(String, bool)> = None;
            let mut contention_since = None;
            let mut stopping = FuturesUnordered::<tokio::task::JoinHandle<String>>::new();
            let mut stopping_ids = HashSet::new();
            loop {
                if let Some(last) = last_pass {
                    tokio::select! {
                        _ = tokio::time::sleep_until(last + SYNC_PASS_SPACING), if busy => {}
                        _ = kick.notified() => {}
                        Ok(()) = jobs.changed() => {}
                        Ok(()) = outbox.changed() => {
                            let Some(inner) = weak.upgrade() else { return };
                            let changed = inner.store.take_outbox_changes();
                            let handles = lock(&inner.handles);
                            let own = changed.iter().all(|id| {
                                !stopping_ids.contains(id)
                                    && handles.get(id).is_some_and(|h| {
                                        h.sync_started.load(Ordering::Acquire)
                                            && !h.publication_failed.load(Ordering::Acquire)
                                    })
                            });
                            drop(handles);
                            if own && !busy {
                                continue;
                            }
                        }
                        Ok(()) = socket_contention.changed() => {}
                        Some(Ok(())) = changed(&mut registry_threads) => {}
                        Some(Ok(())) = changed(&mut registry_synced) => {}
                        Some(result) = stopping.next(), if !stopping.is_empty() => {
                            match result {
                                Ok(id) => { stopping_ids.remove(&id); }
                                Err(error) => tracing::error!(%error, "thread sync teardown failed"),
                            }
                            busy = true;
                            continue;
                        }
                    }
                    tokio::time::sleep_until(last + SYNC_PASS_SPACING).await;
                }
                last_pass = Some(tokio::time::Instant::now());
                jobs.borrow_and_update();
                outbox.borrow_and_update();
                if let Some(inner) = weak.upgrade() {
                    inner.store.take_outbox_changes();
                }
                socket_contention.borrow_and_update();
                let Some(inner) = weak.upgrade() else { return };
                let host = Self { inner };
                #[cfg(test)]
                host.inner.scheduler_passes.fetch_add(1, Ordering::Relaxed);
                if let Some(ws) = host.workspace() {
                    if registry_threads.is_none() {
                        registry_threads = Some(ws.watch_threads());
                        registry_synced = Some(ws.watch_registry_synced());
                    }
                }
                for rx in [&mut registry_threads].into_iter().flatten() {
                    rx.borrow_and_update();
                }
                for rx in [&mut registry_synced].into_iter().flatten() {
                    rx.borrow_and_update();
                }
                busy = host.evict_over_budget();
                if host.inner.edge_disconnected.load(Ordering::Acquire) {
                    continue;
                }
                let Some(edge) = host.inner.config.edge.clone() else {
                    continue;
                };
                if let Some(ws) = host.workspace() {
                    if ws.sync_status().is_some_and(|s| s.synced) {
                        let progress = host.inner.store.reconciliation_progress();
                        busy |= !matches!(progress, Ok(None));
                        if let Ok(Some((version, cursor))) = progress
                        {
                            let mut ids: Vec<_> = ws
                                .watch_threads()
                                .borrow()
                                .iter()
                                .filter(|c| {
                                    c.device_id == host.inner.config.device_id && c.id > cursor
                                })
                                .map(|c| c.id.clone())
                                .collect();
                            ids.sort();
                            ids.truncate(32);
                            let _ = host.inner.store.reconcile_page(version, &ids);
                        }
                    }
                }
                let handles: Vec<_> = lock(&host.inner.handles).values().cloned().collect();
                for handle in &handles {
                    if !handle.publication_failed.load(Ordering::Acquire) {
                        continue;
                    }
                    let client_guard = lock(&handle.thread2);
                    let relay_state = lock(&handle.relay).clone();
                    handle.flush_pending_local_with_client(
                        &host.inner.store,
                        client_guard.as_ref(),
                        relay_state.as_ref(),
                    );
                }

                let durable = match host.inner.store.pending_sync_docs(&disk_cursor, 4) {
                    Ok(page) => page,
                    Err(error) => {
                        tracing::warn!(%error, "durable sync discovery deferred");
                        busy = true;
                        Vec::new()
                    }
                };
                let durable_more = durable.len() == 4;
                busy |= durable_more;
                if durable.is_empty() {
                    disk_cursor.clear();
                }
                let disk_healthy = !handles.iter()
                    .any(|h| h.publication_failed.load(Ordering::Acquire));
                let mut candidates: Vec<_> = handles.iter()
                    .filter(|h| h.sync_requested.load(Ordering::Acquire)
                        && !h.sync_started.load(Ordering::Acquire)
                        && !stopping_ids.contains(&h.thread_id))
                    .map(|h| (h.thread_id.clone(), Some(h.clone()))).collect();
                if disk_healthy {
                    for id in durable {
                        disk_cursor = id.clone();
                        if candidates.iter().any(|(thread, _)| thread == &id)
                            || stopping_ids.contains(&id)
                            || handles.iter().any(|h| h.thread_id == id && h.sync_started.load(Ordering::Acquire))
                        {
                            continue;
                        }
                        candidates.push((id, None));
                    }
                }
                if !durable_more {
                    disk_cursor.clear();
                }
                if let Some((id, _)) = &handoff {
                    if !candidates.iter().any(|(thread, _)| thread == id) {
                        candidates.push((id.clone(), handles.iter().find(|h| &h.thread_id == id).cloned()));
                    }
                }
                let mut waiting = Vec::new();
                for (id, handle) in candidates {
                    let wake_version = match host.inner.store.sync_job_version(&id, "wake") {
                        Ok(version) => version,
                        Err(error) => {
                            tracing::warn!(thread = %id, %error, "sync admission deferred: wake read failed");
                            busy = true;
                            continue;
                        }
                    };
                    let admission = match &handle {
                        Some(h) => host.prepare_sync_admission(h, wake_version),
                        None => host.prepare_stored_sync_admission(&id, wake_version),
                    };
                    match admission {
                        Ok(Some(_)) => waiting.push((id, handle, wake_version)),
                        Ok(None) => {},
                        Err(error) => {
                            tracing::warn!(thread = %id, %error, "sync admission eligibility deferred");
                            busy = true;
                        }
                    }
                }
                if handoff.as_ref().is_some_and(|(id, _)| !waiting.iter().any(|(thread, _, _)| thread == id)) {
                    handoff = None;
                }
                let mut unsettled = false;
                for handle in &handles {
                    if !handle.sync_started.load(Ordering::Acquire)
                        || stopping_ids.contains(&handle.thread_id)
                    {
                        continue;
                    }
                    handle.sync_focus_served.fetch_max(handle.last_focus.load(Ordering::Acquire), Ordering::AcqRel);
                    unsettled |= host.serve_reopen(handle);
                    let mut captured = handle.sync_wake_version.load(Ordering::Acquire);
                    let pending_wake = host
                        .inner
                        .store
                        .sync_job_version(&handle.thread_id, "wake")
                        .ok()
                        .flatten();
                    if let Some(version) = pending_wake.filter(|v| *v != captured) {
                        if let Some(client) = lock(&handle.thread2).as_ref() {
                            let ticket = client.request_catch_up();
                            handle.sync_wake_ticket.store(ticket, Ordering::Release);
                            handle.sync_wake_version.store(version, Ordering::Release);
                            handle.wake_durable_mark.store(0, Ordering::Release);
                            captured = version;
                        }
                    }
                    let wake_read_complete = captured != 0
                        && pending_wake == Some(captured)
                        && lock(&handle.thread2).as_ref().is_some_and(|c|
                            c.catch_up_completed(handle.sync_wake_ticket.load(Ordering::Acquire)));
                    if wake_read_complete && host.wakeup_is_durable(handle)
                    {
                        let _ =
                            host.inner
                                .store
                                .complete_sync_job(&handle.thread_id, "wake", captured);
                    }
                    let caught_up = lock(&handle.thread2).as_ref().is_some_and(|c| c.caught_up());
                    if caught_up && !handle.sync_caught_up_logged.swap(true, Ordering::AcqRel) {
                        tracing::info!(thread = %handle.thread_id,
                            elapsed_ms = now_ms() - handle.sync_last_started.load(Ordering::Acquire),
                            "chat2 client caught up");
                    }
                    let idle = caught_up
                        && !handle.sync_protected()
                        && handle.relay_lets_socket_close()
                        && (now_ms() - handle.last_access.load(Ordering::Relaxed) >= SYNC_IDLE_MS
                            || (handle.sync_background.load(Ordering::Acquire) && caught_up))
                        && !host
                            .inner
                            .store
                            .has_pending_thread_updates(&handle.thread_id)
                            .unwrap_or(true);
                    if idle {
                        handle.sync_requested.store(false, Ordering::Release);
                        stopping_ids.insert(handle.thread_id.clone());
                        stopping.push(host.inner.tasks.spawn(host.stop_sync_owned(handle.clone())));
                    } else if !(caught_up && pending_wake.is_none() && handle.sync_protected()) {
                        unsettled = true;
                    }
                }
                let running = handles.iter().filter(|h|
                    h.sync_started.load(Ordering::Acquire) || stopping_ids.contains(&h.thread_id)
                ).count();
                let available = ACTIVE_SYNC_CAP.saturating_sub(running);
                let now = now_ms();
                let contended = available == 0 && !waiting.is_empty();
                let budget = pacific_sync::budget::shared().stats();
                let global_contended = !budget.resource_paused && budget.sockets >= budget.socket_limit && budget.socket_waiting > 0;
                busy |= global_contended
                    || (budget.resource_paused
                        && budget.sockets >= budget.socket_limit
                        && budget.socket_waiting > 0);
                if available > 0 && waiting.is_empty() {
                    contention_since = None;
                }
                let since = if !waiting.is_empty() { *contention_since.get_or_insert(now) } else { now };
                for (_, h, _) in &waiting {
                    if let Some(h) = h {
                        let _ = h.sync_wait_since.compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire);
                    }
                }
                let newest_focus = waiting.iter().filter_map(|(id, h, _)| {
                    let h = h.as_ref()?;
                    let focus = h.last_focus.load(Ordering::Acquire);
                    (focus > h.sync_focus_served.load(Ordering::Acquire)).then(|| (focus, id.clone()))
                }).max();
                let oldest_waiter = waiting.iter().filter(|(_, h, _)| {
                    now - h.as_ref().map_or(since, |h| h.sync_wait_since.load(Ordering::Acquire)) >= SYNC_QUANTUM_MS
                }).min_by_key(|(id, h, _)| (
                    h.as_ref().map_or(0, |h| h.sync_last_started.load(Ordering::Acquire)), id.clone(),
                ));
                let fair = oldest_waiter.is_some() && (newest_focus.is_none() || (turn + 1) % 4 == 0);
                let winner = if fair {
                    oldest_waiter.map(|(id, _, _)| id.clone())
                } else {
                    newest_focus.as_ref().map(|(_, id)| id.clone())
                };
                let latest_focus = handles.iter().map(|h| h.last_focus.load(Ordering::Acquire)).max().unwrap_or(0);
                if disk_healthy && (contended || global_contended) && handoff.is_none() && stopping_ids.is_empty() {
                    let mut victims = Vec::new();
                    for h in &handles {
                        if !h.sync_started.load(Ordering::Acquire)
                            || h.sync_service_until.load(Ordering::Acquire) > now {
                            continue;
                        }
                        let protected = h.sync_protected();
                        let focus = h.last_focus.load(Ordering::Acquire);
                        let caught_up = lock(&h.thread2).as_ref().is_some_and(|c| c.caught_up());
                        if !contended && !caught_up { continue; }
                        let pending = host.inner.store.has_pending_thread_updates(&h.thread_id).unwrap_or(true);
                        let age = now - h.sync_last_started.load(Ordering::Acquire);
                        let service_complete = (caught_up && age >= SYNC_QUANTUM_MS) || age >= SYNC_CATCH_UP_QUANTUM_MS;
                        let eligible = if !protected {
                            (caught_up && !pending) || service_complete
                        } else if fair || !contended {
                            service_complete && (focus == 0 || focus != latest_focus || running == 1)
                        } else {
                            newest_focus.as_ref().is_some_and(|(newest, _)| *newest > focus)
                        };
                        if eligible {
                            victims.push((protected, h.writers.load(Ordering::Acquire) > 0, focus,
                                h.sync_last_started.load(Ordering::Acquire), h.clone(), caught_up, pending));
                        }
                    }
                    victims.sort_by_key(|(protected, writer, focus, started, h, _, _)|
                        (*protected, *writer, *focus, *started, h.thread_id.clone()));
                    if let Some((protected, _, _, _, handle, caught_up, pending)) = victims.into_iter().next() {
                        let unfinished = protected || !caught_up || pending
                            || host.inner.store.sync_job_version(&handle.thread_id, "wake").map_or(true, |v| v.is_some());
                        handle.sync_requested.store(unfinished, Ordering::Release);
                        handle.sync_wait_since.store(now, Ordering::Release);
                        handoff = winner.map(|id| (id, fair));
                        stopping_ids.insert(handle.thread_id.clone());
                        stopping.push(host.inner.tasks.spawn(host.stop_sync_owned(handle)));
                    }
                }
                let admission_limit = if disk_healthy {
                    available.min(SYNC_ADMISSION_BATCH)
                } else {
                    0
                };
                let mut admitted = 0;
                while admitted < admission_limit && !waiting.is_empty() {
                    turn += 1;
                    waiting.sort_by_key(|(id, h, _)| {
                        let protected = h.as_ref().is_some_and(|h| h.sync_protected());
                        let focus = h.as_ref().map_or(0, |h| {
                            let focus = h.last_focus.load(Ordering::Acquire);
                            if focus > h.sync_focus_served.load(Ordering::Acquire) { focus } else { 0 }
                        });
                        (
                            handoff.as_ref().map(|(thread, _)| thread) != Some(id),
                            if turn % 4 == 0 { protected } else { !protected },
                            std::cmp::Reverse(if turn % 4 == 0 { 0 } else { focus }),
                            h.as_ref().map_or(0, |h| h.sync_last_started.load(Ordering::Acquire)),
                            id.clone(),
                        )
                    });
                    let (id, cached, wake_version) = waiting.remove(0);
                    let handle = match cached {
                        Some(h) => h,
                        None => match host.open_local(&id) {
                            Ok(h) => {
                                h.sync_background.store(true, Ordering::Release);
                                h.sync_requested.store(true, Ordering::Release);
                                h
                            }
                            Err(error) => {
                                tracing::warn!(thread = %id, %error, "durable sync work deferred");
                                busy = true;
                                continue;
                            }
                        },
                    };
                    let action = match host.prepare_sync_admission(&handle, wake_version) {
                        Ok(Some(action)) => action,
                        Ok(None) => continue,
                        Err(error) => {
                            tracing::warn!(thread = %id, %error, "sync admission recheck failed");
                            busy = true;
                            continue;
                        }
                    };
                    if handle.sync_started.swap(true, Ordering::AcqRel) {
                        continue;
                    }
                    admitted += 1;
                    let fair_turn = handoff.as_ref().is_some_and(|(thread, fair)| thread == &id && *fair);
                    if handoff.as_ref().is_some_and(|(thread, _)| thread == &id) {
                        handoff = None;
                    }
                    handle.sync_wait_since.store(0, Ordering::Release);
                    handle.sync_service_until.store(if fair_turn { now_ms() + SYNC_QUANTUM_MS } else { 0 }, Ordering::Release);
                    handle.sync_focus_served.fetch_max(handle.last_focus.load(Ordering::Acquire), Ordering::AcqRel);
                    handle.sync_last_started.store(now_ms(), Ordering::Release);
                    handle.sync_wake_version.store(wake_version.unwrap_or(0), Ordering::Release);
                    handle.wake_durable_mark.store(0, Ordering::Release);
                    handle.sync_wake_ticket.store(0, Ordering::Release);
                    handle.sync_caught_up_logged.store(false, Ordering::Release);
                    *lock(&handle.reopen) = ReopenRefresh { asked_at: now_ms(), ..Default::default() };
                    match action {
                        SyncAdmission::Join => {
                            let cursor = handle.persistence.as_ref().map_or(0, |p| p.cursor());
                            host.spawn_thread2_join(edge.clone(), &handle, cursor);
                        }
                        SyncAdmission::Seed => {
                            host.spawn_thread2_seed_when_quiet(edge.clone(), &handle.thread_id, &handle);
                        }
                    }
                }
                busy |= !waiting.is_empty()
                    || admitted > 0
                    || handoff.is_some()
                    || !stopping.is_empty()
                    || unsettled
                    || handles.iter().any(|h| h.publication_failed.load(Ordering::Acquire));
                drop(waiting);
                busy |= host.evict_over_budget();
            }
        });
    }

    fn stop_sync_owned(
        &self,
        handle: Arc<ThreadDocHandle>,
    ) -> impl std::future::Future<Output = String> + Send + 'static {
        let host = self.clone();
        async move {
            host.stop_sync(&handle).await;
            handle.thread_id.clone()
        }
    }

    async fn stop_sync(&self, handle: &ThreadDocHandle) {
        lock(&handle.sync_cancel).cancel();
        let client = lock(&handle.thread2).take();
        if let Some(client) = client {
            client.shutdown().await;
        }
        handle.sync_started.store(false, Ordering::Release);
    }

    fn wakeup_is_durable(&self, handle: &ThreadDocHandle) -> bool {
        #[cfg(test)]
        self.inner.wake_checks.fetch_add(1, Ordering::Relaxed);
        if handle.publication_failed.load(Ordering::Acquire) {
            return false;
        }
        if self.is_host(&handle.thread_id) {
            let Ok(commands) = handle.doc.read_commands() else {
                return false;
            };
            if commands.iter().any(|c| {
                c.status == SessionCommandStatus::Pending
                    && !self.inner.store.is_processed(&c.id).unwrap_or(false)
            }) {
                return false;
            }
        }
        let Some(persistence) = handle.persistence.as_ref() else {
            self.save_snapshot(handle);
            return false;
        };
        let mut mark = handle.wake_durable_mark.load(Ordering::Acquire);
        if mark == 0 {
            mark = persistence.generation() + 1;
            handle.wake_durable_mark.store(mark, Ordering::Release);
            persistence.request_flush();
        }
        persistence.saved_generation() + 1 >= mark
    }

    fn spawn_sync_worker(
        &self,
        cancel: CancellationToken,
        fut: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        self.spawn_worker(async move {
            tokio::select! { _ = cancel.cancelled() => {}, _ = fut => {} }
        });
    }

    fn spawn_thread2_join(&self, edge: EdgeConfig, handle: &Arc<ThreadDocHandle>, cursor: u64) {
        let cancel = CancellationToken::new();
        *lock(&handle.sync_cancel) = cancel.clone();
        let priority = if handle.sync_background.load(Ordering::Acquire) {
            pacific_sync::budget::Priority::Background
        } else {
            pacific_sync::budget::Priority::Interactive
        };
        let thread = handle.thread_id.clone();
        let doc = handle.doc.clone();
        let store = self.inner.store.clone();
        let http = self.inner.http.clone();
        let device = self.inner.config.device_id.clone();
        let weak = Arc::downgrade(handle);
        let host = self.clone();
        let mut token_changes = edge.token_changes();
        self.spawn_sync_worker(cancel.clone(), async move {
            let sink = Arc::new(crate::thread2_host::EngineThreadSink::for_handle(
                &doc,
                store,
                thread.clone(),
                weak.clone(),
            ));
            drop(doc);
            let fetcher = Arc::new(crate::thread2_host::EdgeCheckpointFetcher::new(
                http,
                edge.clone(),
                thread.clone(),
            ).with_priority(priority));
            let remote_host = host.remote_host_for(&thread);
            let url = edge.room_url_with_host(format!("/chat2/{thread}/ws"), remote_host.clone());
            let relay_state = relay::relay_layer_enabled()
                .then(|| host.relay_state_for(&weak, &device, sink.clone()))
                .flatten();
            let relay = relay_state.as_ref().map(|state| state.relay.clone());
            let mut wake = pacific_sync::wake::subscribe();
            let mut online = pacific_sync::wake::subscribe_online();
            let mut backoff = crate::workspace_host::JOIN_RETRY_BASE;
            loop {
                if weak.upgrade().is_none() {
                    return;
                }
                let transport = Arc::new(crate::thread2_host::EdgeThreadTransport::new(
                    host.inner.http.clone(),
                    edge.clone(),
                    thread.clone(),
                    device.clone(),
                ).with_host_device(remote_host.clone()).with_priority(priority).with_relay(relay.is_some()));
                let dial = tokio::time::timeout(
                    std::time::Duration::from_secs(60),
                    pacific_sync::ThreadClient::connect_via_relay(
                        url.clone(),
                        sink.clone(),
                        fetcher.clone(),
                        &device,
                        cursor,
                        transport,
                        relay.clone(),
                    ),
                )
                .await;
                match dial {
                    Ok(Ok(client)) => {
                        if matches!(edge.bearer().await, Err(pacific_rpc::TokenError::SignedOut)) {
                            return;
                        }
                        let Some(handle) = weak.upgrade() else {
                            return;
                        };
                        let mut events = client.events();
                        let mut lifecycle_events = client.events();
                        {
                            let mut client_slot = lock(&handle.thread2);
                            if host.inner.edge_disconnected.load(Ordering::Acquire) || cancel.is_cancelled() { return; }
                            *client_slot = Some(client);
                            let client_ref = client_slot.as_ref().unwrap();
                            let promoted_oversized = handle.release_checkpoint_barrier_with_client(
                                &host.inner.store,
                                Some(client_ref),
                                relay_state.as_ref(),
                            );
                            handle.flush_pending_local_with_client(
                                &host.inner.store,
                                Some(client_ref),
                                relay_state.as_ref(),
                            );
                            if !promoted_oversized && handle.has_checkpoint_barrier() {
                                if let Some(state) = &relay_state {
                                    state.publish_oversized_local(&[]);
                                }
                                if !handle.checkpoint_parked_for_size() {
                                    client_ref.notify_checkpoint_needed();
                                }
                            }
                        }
                        tracing::info!(thread = %thread, "chat2 client admitted (catch-up pending)");
                        match relay_state.clone() {
                            Some(state) => host.spawn_relay_maintenance(&handle, state, cancel.clone()),
                            None => host.spawn_rollback_heal(&handle, cancel.clone()),
                        }
                        let checkpoint_host = host.clone();
                        let checkpoint_weak = weak.clone();
                        host.spawn_sync_worker(cancel.clone(), async move {
                            loop {
                                let wake = {
                                    let Some(handle) = checkpoint_weak.upgrade() else { return };
                                    if checkpoint_host.inner.edge_disconnected.load(Ordering::Acquire) {
                                        return;
                                    }
                                    if handle.has_checkpoint_barrier()
                                        && !handle.checkpoint_parked_for_size()
                                    {
                                        None
                                    } else {
                                        Some(handle.barrier_wake.clone())
                                    }
                                };
                                if let Some(wake) = wake {
                                    let notified = wake.notified();
                                    tokio::pin!(notified);
                                    notified.as_mut().enable();
                                    let still_parked = checkpoint_weak
                                        .upgrade()
                                        .is_none_or(|h| {
                                            !h.has_checkpoint_barrier()
                                                || h.checkpoint_parked_for_size()
                                        });
                                    if still_parked {
                                        notified.await;
                                        continue;
                                    }
                                }
                                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                                let Some(handle) = checkpoint_weak.upgrade() else { return };
                                if checkpoint_host.inner.edge_disconnected.load(Ordering::Acquire) { return; }
                                if !handle.has_checkpoint_barrier()
                                    || handle.checkpoint_parked_for_size()
                                {
                                    continue;
                                }
                                let known = lock(&handle.thread2).as_ref().is_some_and(|c| c.stats().server_known);
                                if !known {
                                    continue;
                                }
                                if !checkpoint_host
                                    .inner
                                    .store
                                    .has_rejected_thread_updates(&handle.thread_id)
                                    .unwrap_or(false)
                                {
                                    handle.release_checkpoint_barrier(&checkpoint_host.inner.store);
                                    continue;
                                }
                                if checkpoint_host.can_post_checkpoint(&handle, "durable-rejection") {
                                    checkpoint_host.spawn_thread2_checkpoint(&handle, "durable-rejection");
                                } else {
                                    checkpoint_host.poll_host_checkpoint_for_rejection(&handle).await;
                                }
                            }
                        });

                        if host.is_host(&thread) {
                            let host = host.clone();
                            let weak = weak.clone();
                            host.clone().spawn_sync_worker(cancel.clone(), async move {
                                for _ in 0..40u32 {
                                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                                    let Some(handle) = weak.upgrade() else { return };
                                    let known = lock(&handle.thread2)
                                        .as_ref()
                                        .is_some_and(|c| c.stats().server_known);
                                    if known {
                                        break;
                                    }
                                }
                                let Some(handle) = weak.upgrade() else { return };
                                let no_checkpoint = lock(&handle.thread2)
                                    .as_ref()
                                    .is_some_and(|c| c.stats().server_known && c.stats().checkpoint_size == 0);
                                let has_content = handle
                                    .doc
                                    .read_entries()
                                    .map(|e| !e.is_empty())
                                    .unwrap_or(false);
                                let relayed = lock(&handle.relay).is_some()
                                    && host.workspace().and_then(|ws| ws.thread(&handle.thread_id).ok().flatten())
                                        .is_some_and(|thread| thread.room_gen.unwrap_or(1) >= pacific_proto::relay_gen::RELAY_ROOM_GEN);
                                if no_checkpoint && has_content && !relayed {
                                    tracing::info!(thread = %handle.thread_id,
                                        "chat2 room has rows but no checkpoint; posting bootstrap checkpoint");
                                    host.spawn_thread2_checkpoint(&handle, "bootstrap");
                                }
                            });
                        }
                        {
                            let host = host.clone();
                            let weak = weak.clone();
                            let thread = thread.clone();
                            let is_host = host.is_host(&thread);
                            host.clone().spawn_sync_worker(cancel.clone(), async move {
                                use pacific_sync::thread_client::ThreadEvent;
                                loop {
                                    match events.recv().await {
                                        Ok(ThreadEvent::ServerReset) if is_host => {
                                            let Some(handle) = weak.upgrade() else { return };
                                            tracing::warn!(thread = %thread, "chat2 room reset; posting seed checkpoint");
                                            host.spawn_thread2_checkpoint(&handle, "server-reset");
                                        }
                                        Ok(ThreadEvent::PushRejected) => {
                                            let Some(handle) = weak.upgrade() else { return };
                                            if host.can_post_checkpoint(&handle, "push-rejected") {
                                                tracing::warn!(thread = %thread, "chat2 push rejected; compensating via checkpoint");
                                                host.spawn_thread2_checkpoint(&handle, "push-rejected");
                                            }
                                        }
                                        Ok(_) => {}
                                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                                    }
                                }
                            });
                        }
                        drop(handle);
                        if token_changes.is_none() {
                            return;
                        }
                        loop {
                            tokio::select! {
                                event = lifecycle_events.recv() => match event {
                                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                                },
                                _ = crate::workspace_host::token_changed(&mut token_changes) => {
                                    if matches!(edge.bearer().await, Err(pacific_rpc::TokenError::SignedOut)) {
                                        if let Some(handle) = weak.upgrade() {
                                            lock(&handle.thread2).take();
                                        }
                                        tracing::info!(thread = %thread,
                                            "chat2 credentials removed; leaving room");
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        tracing::warn!(thread = %thread, error = %err,
                            backoff_ms = backoff.as_millis() as u64,
                            "chat2 join failed; retrying");
                    }
                    Err(_) => {
                        tracing::warn!(thread = %thread,
                            backoff_ms = backoff.as_millis() as u64,
                            "chat2 join timed out; retrying");
                    }
                }
                while online.try_recv().is_ok() {}
                tokio::select! {
                    _ = tokio::time::sleep(backoff + crate::workspace_host::join_retry_jitter()) => {
                        backoff = (backoff * 2).min(crate::workspace_host::JOIN_RETRY_CAP);
                    }
                    _ = wake.recv() => {
                        backoff = crate::workspace_host::JOIN_RETRY_BASE;
                    }
                    _ = online.recv() => {
                        backoff = crate::workspace_host::JOIN_RETRY_BASE;
                    }
                    _ = crate::workspace_host::token_changed(&mut token_changes) => {
                        backoff = crate::workspace_host::JOIN_RETRY_BASE;
                    }
                }
            }
        });
    }

    fn spawn_thread2_seed_when_quiet(
        &self,
        edge: EdgeConfig,
        thread_id: &str,
        handle: &Arc<ThreadDocHandle>,
    ) {
        const TICK: std::time::Duration = std::time::Duration::from_millis(500);
        const QUIET_TICKS: u32 = 4;
        if !lock(&self.inner.seed_waiting).insert(thread_id.to_string()) {
            return;
        }
        let host = self.clone();
        let thread = thread_id.to_string();
        let weak = Arc::downgrade(handle);
        self.spawn_worker(async move {
            async {
                let mut quiet = 0u32;
                let mut last_vv: Option<Vec<u8>> = None;
                loop {
                    tokio::time::sleep(TICK).await;
                    let Some(handle) = weak.upgrade() else { return };
                    if handle.retired.load(Ordering::Relaxed) {
                        return;
                    }
                    let vv = handle.doc.doc().oplog_vv().encode();
                    if last_vv.as_ref() == Some(&vv) {
                        quiet += 1;
                        if quiet >= QUIET_TICKS {
                            let doc = handle.doc.clone();
                            drop(handle);
                            host.spawn_thread2_seed(edge, &thread, doc);
                            return;
                        }
                    } else {
                        quiet = 0;
                        last_vv = Some(vv);
                    }
                }
            }
            .await;
            lock(&host.inner.seed_waiting).remove(&thread);
        });
    }

    fn spawn_thread2_seed(&self, edge: EdgeConfig, thread_id: &str, doc: Arc<SessionDoc>) {
        {
            let mut seeding = lock(&self.inner.seeding);
            if !seeding.insert(thread_id.to_string()) {
                return;
            }
        }
        let host = self.clone();
        let thread = thread_id.to_string();
        self.spawn_worker(async move {
            let outcome = host.seed_thread2(&edge, &thread, doc).await;
            lock(&host.inner.seeding).remove(&thread);
            match outcome {
                Ok(()) => {
                    tracing::info!(thread = %thread, "chat2 seeded; registry flipped to roomGen 2");
                }
                Err(err) => {
                    tracing::warn!(thread = %thread, error = %err,
                        "chat2 seed failed; thread stays on s2 (retries next open)");
                }
            }
        });
    }

    async fn seed_thread2(
        &self,
        edge: &EdgeConfig,
        thread_id: &str,
        doc: Arc<SessionDoc>,
    ) -> Result<(), String> {
        use base64::Engine as _;
        let vv_at_rebuild = doc.doc().oplog_vv().encode();
        let rebuilt = pacific_doc::rebuild::rebuild_thin_doc(&doc).map_err(|e| e.to_string())?;
        drop(doc);
        if !rebuilt.sidecar.is_empty() {
            tracing::info!(thread = %thread_id, payloads = rebuilt.sidecar.len(),
                "chat2 seed: sidecar parked; outputs stay local");
        }
        let snapshot = rebuilt.doc.export_snapshot().map_err(|e| e.to_string())?;
        let frontier = rebuilt.doc.doc().oplog_vv().encode();
        let bearer = edge.bearer().await.map_err(|e| e.to_string())?;
        let url = format!(
            "{}/chat2/{}/checkpoint?seqCovered=0",
            edge.url.trim_end_matches('/'),
            thread_id
        );
        let _permit = pacific_sync::budget::shared()
            .http(pacific_sync::budget::Priority::Background)
            .await
            .map_err(|e| e.to_string())?;
        let res = self
            .inner
            .http
            .post(&url)
            .bearer_auth(&bearer)
            .header(
                "x-chat2-frontier",
                base64::engine::general_purpose::STANDARD.encode(&frontier),
            )
            .body(snapshot.clone())
            .send()
            .await
            .map_err(|e| format!("seed checkpoint POST: {}", describe_http_error(e)))?;
        if !res.status().is_success() {
            return Err(format!("seed checkpoint HTTP {}", res.status()));
        }
        {
            let handles = lock(&self.inner.handles);
            if let Some(handle) = handles.get(thread_id) {
                if self.seed_blocked(handle) {
                    return Err("thread became active mid-seed; aborted before flip".into());
                }
                if handle.doc.doc().oplog_vv().encode() != vv_at_rebuild {
                    return Err("doc advanced mid-seed; aborted before flip".into());
                }
            }
        }
        let rollback_id = format!("{thread_id}.pre-chat2");
        if matches!(self.inner.store.load_snapshot(&rollback_id), Ok(None))
            && let Ok(Some(old)) = self.inner.store.load_snapshot(thread_id)
        {
            let _ = self.inner.store.save_snapshot(&rollback_id, &old);
        }
        self.inner
            .store
            .save_snapshot_with_cursor(thread_id, &snapshot, 0, crate::thread2_host::THREAD2_DOC_EPOCH)
            .map_err(|e| e.to_string())?;
        let flipped = self
            .workspace()
            .ok_or("no workspace host")?
            .set_thread_room_gen(thread_id, 2)
            .map_err(|e| e.to_string())?;
        if !flipped {
            return Err("thread row vanished during seed".into());
        }
        let dropped = {
            let mut handles = lock(&self.inner.handles);
            if let Some(handle) = handles.get(thread_id) {
                handle.retired.store(true, Ordering::Relaxed);
                if Arc::strong_count(&handle.doc) == 1 {
                    handles.remove(thread_id);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        tracing::info!(thread = %thread_id, handle_dropped = dropped, "chat2 seed complete");
        Ok(())
    }

    pub fn spawn_transcript_salvage(&self, journals_dir: std::path::PathBuf) {
        let host = self.clone();
        self.spawn_worker(async move {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let Some(ws) = host.workspace() else { return };
            let threads: Vec<pacific_proto::Thread> = ws.watch_threads().borrow().clone();
            for thread in threads {
                if thread.device_id != host.inner.config.device_id {
                    continue;
                }
                if thread.room_gen.unwrap_or(1) < 2 {
                    continue;
                }
                let journal = journals_dir.join(format!("{}.jsonl", thread.id));
                let journaled = std::fs::metadata(&journal)
                    .map(|m| m.len() > 0)
                    .unwrap_or(false);
                if !journaled {
                    continue;
                }
                if let Err(err) = host.salvage_thread_transcript(&thread.id).await {
                    let _ = host.inner.store.schedule_sync_job(&thread.id, "recovery");
                    tracing::warn!(thread = %thread.id, error = %err, "transcript salvage failed");
                }
            }
            let mut after = String::new();
            let mut jobs_changed = host.inner.store.watch_sync_jobs();
            loop {
                if after.is_empty() {
                    jobs_changed.borrow_and_update();
                    let owed = host
                        .inner
                        .store
                        .pending_sync_jobs("recovery", "", 1)
                        .map_or(true, |jobs| !jobs.is_empty());
                    if !owed {
                        if jobs_changed.changed().await.is_err() {
                            return;
                        }
                        continue;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                let jobs = host
                    .inner
                    .store
                    .pending_sync_jobs("recovery", &after, 1)
                    .unwrap_or_default();
                let Some(thread) = jobs.into_iter().next() else {
                    after.clear();
                    continue;
                };
                after = thread.clone();
                let version = host
                    .inner
                    .store
                    .sync_job_version(&thread, "recovery")
                    .ok()
                    .flatten();
                if host.salvage_thread_transcript(&thread).await.is_ok() {
                    if let Some(version) = version {
                        let _ = host
                            .inner
                            .store
                            .complete_sync_job(&thread, "recovery", version);
                    }
                }
            }
        });
    }

    async fn salvage_thread_transcript(&self, thread_id: &str) -> Result<(), String> {
        let stored = self
            .inner
            .store
            .load_snapshot_with_cursor(thread_id)
            .map_err(|e| e.to_string())?;
        if let Some((bytes, _, epoch)) = &stored {
            if *epoch >= crate::thread2_host::THREAD2_DOC_EPOCH || self.inner.config.edge.is_none() {
                let raw = loro::LoroDoc::new();
                raw.import(bytes).map_err(|e| e.to_string())?;
                for (_, update) in self
                    .inner
                    .store
                    .pending_thread_updates(thread_id)
                    .map_err(|e| e.to_string())?
                {
                    raw.import(&update).map_err(|e| e.to_string())?;
                }
                if !SessionDoc::from_doc(raw)
                    .read_entries()
                    .map_err(|e| e.to_string())?
                    .is_empty()
                {
                    return Ok(());
                }
            }
        }
        let rollback_id = format!("{thread_id}.pre-chat2");
        let source = self
            .inner
            .store
            .load_snapshot(&rollback_id)
            .map_err(|e| e.to_string())?
            .or_else(|| {
                stored
                    .filter(|(_, _, epoch)| *epoch < crate::thread2_host::THREAD2_DOC_EPOCH)
                    .map(|(bytes, _, _)| bytes)
            });
        let Some(bytes) = source else { return Ok(()) };
        let raw = loro::LoroDoc::new();
        raw.import(&bytes).map_err(|e| e.to_string())?;
        let fat = SessionDoc::from_doc(raw);
        let rebuilt = pacific_doc::rebuild::rebuild_thin_doc(&fat).map_err(|e| e.to_string())?;
        let entries = rebuilt.doc.read_entries().map_err(|e| e.to_string())?;
        if entries.is_empty() {
            return Ok(());
        }
        let handle = self.open(thread_id).map_err(|e| e.to_string())?;
        if self.inner.config.edge.is_some() {
            tokio::time::timeout(std::time::Duration::from_secs(90), async {
                loop {
                    if lock(&handle.thread2).as_ref().is_some_and(|c| c.caught_up()) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            })
            .await
            .map_err(|_| "recovery deferred: remote history has not converged".to_string())?;
        }
        if !handle
            .doc()
            .read_entries()
            .map_err(|e| e.to_string())?
            .is_empty()
        {
            return Ok(());
        }
        if matches!(self.inner.store.load_snapshot(&rollback_id), Ok(None)) {
            let _ = self.inner.store.save_snapshot(&rollback_id, &bytes);
        }
        let _drain = handle.drain_lock.lock().await;
        let _import = lock(&handle.transcript_import);
        if Arc::strong_count(&handle.doc) > 1
            || !handle
                .doc()
                .read_entries()
                .map_err(|e| e.to_string())?
                .is_empty()
        {
            return Err("doc gained entries mid-salvage; aborted".into());
        }
        for entry in &entries {
            handle
                .doc()
                .push_message(entry)
                .map_err(|e| e.to_string())?;
        }
        tracing::info!(thread = %thread_id, entries = entries.len(),
            "transcript salvaged into chat2 lineage");
        Ok(())
    }

    async fn thread2_maintenance(&self, handle: &Arc<ThreadDocHandle>) {
        if handle.retired.load(Ordering::Relaxed) {
            return;
        }
        if lock(&handle.relay).as_ref().is_some_and(|state| state.relaying()) {
            return;
        }
        let stats = match &*lock(&handle.thread2) {
            Some(client) => client.stats(),
            None => return,
        };
        let Some(edge) = self.inner.config.edge.clone() else {
            return;
        };
        let thread_id = handle.thread_id.clone();
        let doc = handle.doc.clone();
        let body = tokio::task::spawn_blocking(move || {
            let tail =
                pacific_doc::materialize_tail(&doc, now_ms(), pacific_doc::TAIL_MESSAGE_COUNT).ok()?;
            serde_json::to_vec(&tail).ok()
        })
        .await
        .ok()
        .flatten();
        if let Some(body) = body {
            let http = self.inner.http.clone();
            let edge_tail = edge.clone();
            let thread = thread_id.clone();
            self.spawn_worker(async move {
                let Ok(bearer) = edge_tail.bearer().await else {
                    return;
                };
                let url = format!(
                    "{}/chat2/{}/tail",
                    edge_tail.url.trim_end_matches('/'),
                    thread
                );
                let Ok(_permit) = pacific_sync::budget::shared()
                    .http(pacific_sync::budget::Priority::Background)
                    .await
                else {
                    return;
                };
                let _ = http
                    .put(&url)
                    .bearer_auth(&bearer)
                    .header("content-type", "application/json")
                    .body(body)
                    .send()
                    .await;
            });
        }
        let snapshot = handle
            .snapshot_bytes
            .load(Ordering::Relaxed)
            .max(handle.persistence.as_ref().map_or(0, |p| p.snapshot_bytes()));
        if !threshold_checkpoint_due(stats.row_bytes, stats.row_count, snapshot as u64) {
            return;
        }
        self.spawn_thread2_checkpoint(handle, "threshold");
    }

    fn can_post_checkpoint(&self, handle: &ThreadDocHandle, reason: &str) -> bool {
        if let Some(workspace) = self.workspace()
            && let Ok(Some(thread)) = workspace.thread(&handle.thread_id)
        {
            return relay::posts_checkpoint(
                reason,
                thread.room_gen.unwrap_or(1),
                workspace.is_host(&handle.thread_id),
            );
        }
        true
    }

    async fn poll_host_checkpoint_for_rejection(&self, handle: &Arc<ThreadDocHandle>) {
        if self.inner.edge_disconnected.load(Ordering::Acquire) {
            return;
        }
        let Some(edge) = self.inner.config.edge.clone() else {
            return;
        };
        if let Some(state) = lock(&handle.relay).clone() {
            state.publish_oversized_local(&[]);
        }
        let after = lock(&handle.thread2)
            .as_ref()
            .map_or(0, |client| client.stats().head_seq);
        let Ok(bearer) = edge.bearer().await else {
            return;
        };
        let Some(frontier) = crate::thread2_checkpoint::fetch_thread2_checkpoint_frontier(
            &self.inner.http,
            &edge.url,
            &handle.thread_id,
            &bearer,
            after,
        )
        .await
        else {
            return;
        };
        if let Ok(vv) = loro::VersionVector::decode(&frontier)
            && !vv.is_empty()
        {
            handle.retire_covered_rejections(&self.inner.store, &vv);
        }
    }

    fn spawn_thread2_checkpoint(&self, handle: &Arc<ThreadDocHandle>, reason: &'static str) {
        if self.inner.edge_disconnected.load(Ordering::Acquire) {
            return;
        }
        let Some(edge) = self.inner.config.edge.clone() else {
            return;
        };
        if !self.can_post_checkpoint(handle, reason) {
            return;
        }
        if matches!(reason, "durable-rejection" | "threshold")
            && handle.checkpoint_parked_for_size()
        {
            return;
        }
        let relay_state = lock(&handle.relay).clone();
        let relay_era = reason.starts_with("relay-")
            || relay_state.as_ref().is_some_and(|state| state.relaying());
        let (stats, client_caught_up) = match &*lock(&handle.thread2) {
            Some(client) => (client.stats(), client.caught_up()),
            None if relay_era => (Default::default(), false),
            None => return,
        };
        let thread_id = handle.thread_id.clone();
        if relay_era
            && let Some(state) = &relay_state
        {
            if !state.caught_up() && client_caught_up && stats.server_known {
                state.mark_caught_up();
            }
            if !state.checkpoint_may_run() || !state.caught_up() || state.refused_as_too_large() {
                return;
            }
        }
        if handle
            .checkpointing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let in_flight = handle.checkpointing.clone();
        let publication_store = self.inner.store.clone();
        let snapshot_doc = handle.doc.clone();
        let at_floor = relay_era;
        let seq_covered = if at_floor { stats.seq_floor } else { stats.cursor };
        let mode_epoch = relay_state.as_ref().map_or(0, |state| state.mode_epoch());
        let http = self.inner.http.clone();
        let weak_note = Arc::downgrade(handle);
        let relay_host = self.clone();
        let reset = ResetFlag(in_flight);
        self.spawn_worker(async move {
            let _reset = reset;
            if reason == relay::HEAL_REASON
                && let Some(state) = &relay_state
                && let Some(version) = state.heal_claim()
                && let Ok(bearer) = edge.bearer().await
            {
                let answer = crate::thread2_checkpoint::post_heal_claim(&http, &edge.url, &thread_id, &bearer, &version.encode()).await;
                state.heal_claim_answered(answer, mode_epoch);
                if answer == crate::thread2_checkpoint::HealClaim::Healed {
                    tracing::info!(thread = %thread_id, "chat2 heal: the room's checkpoint already covers it; nothing sent");
                    return;
                }
            }
            let store = publication_store.clone();
            let thread = thread_id.clone();
            let prepared = tokio::task::spawn_blocking(move || {
                let rejected = store.rejected_thread_updates(&thread).unwrap_or_default();
                let snapshot = snapshot_doc.export_snapshot().ok()?;
                let frontier = loro::LoroDoc::decode_import_blob_meta(&snapshot, true).ok()?.partial_end_vv.encode();
                let vv = loro::VersionVector::decode(&frontier).ok()?;
                let covered_rejections: Vec<String> = rejected.into_iter().filter_map(|(id, bytes)| {
                    loro::LoroDoc::decode_import_blob_meta(&bytes, true).ok()
                        .filter(|m| vv.includes_vv(&m.partial_end_vv)).map(|_| id)
                }).collect();
                Some((snapshot, frontier, covered_rejections))
            }).await;
            let Ok(Some((snapshot, frontier, covered_rejections))) = prepared else {
                return;
            };
            if !checkpoint_fits(snapshot.len()) {
                tracing::warn!(thread = %thread_id, bytes = snapshot.len(), reason, "chat2 checkpoint too big for the room; not sent");
                if let Some(handle) = weak_note.upgrade()
                    && let Ok(version) = loro::VersionVector::decode(&frontier)
                {
                    handle.park_checkpoint_too_large(version);
                }
                if let Some(state) = &relay_state {
                    state.checkpoint_refused(413, "", None);
                }
                return;
            }

            let Ok(bearer) = edge.bearer().await else {
                return;
            };
            let mut commit_flags = String::new();
            if at_floor {
                commit_flags.push_str("&atFloor=1");
            }
            if reason == relay::HEAL_REASON {
                commit_flags.push_str("&heal=1");
            }
            if !at_floor && (reason == "durable-rejection" || !covered_rejections.is_empty()) {
                commit_flags.push_str("&notify=1");
                if !edge.device_id.is_empty()
                    && let Ok(mut parsed) = reqwest::Url::parse("http://placeholder/")
                {
                    parsed.query_pairs_mut().append_pair("device", &edge.device_id);
                    if let Some(q) = parsed.query() {
                        commit_flags.push('&');
                        commit_flags.push_str(q);
                    }
                }
            }
            let Ok(_permit) = pacific_sync::budget::shared().http(pacific_sync::budget::Priority::Background).await else {
                return;
            };
            let size = snapshot.len() as u64;
            let frontier_sent = frontier.clone();
            let parts = thread2_checkpoint_parts(snapshot.len());
            match post_thread2_checkpoint(&http, &edge.url, &thread_id, &bearer, seq_covered, &frontier, &commit_flags, snapshot).await {
                Ok(()) => {
                    tracing::info!(thread = %thread_id, seq_covered, reason, size, parts, "chat2 checkpoint posted");
                    if let Some(handle) = weak_note.upgrade() {
                        handle.clear_checkpoint_too_large();
                    }
                    if let Some(state) = &relay_state
                        && let Ok(version) = loro::VersionVector::decode(&frontier_sent)
                    {
                        state.checkpoint_landed(version, reason, mode_epoch);
                    }
                    if relay_state.is_none() && reason == relay::HEAL_REASON {
                        relay_host.finish_rollback_heal(&thread_id);
                    }
                    if !covered_rejections.is_empty() {
                        if let Some(handle) = weak_note.upgrade() {
                            handle.retire_rejection_batch_ids(
                                &publication_store,
                                &covered_rejections,
                            );
                        } else {
                            for batch_id in &covered_rejections {
                                if let Err(err) =
                                    publication_store.acknowledge_thread_update(&thread_id, batch_id)
                                {
                                    tracing::warn!(%err, "chat2: checkpoint obligation retirement failed; will retry");
                                }
                            }
                        }
                    }

                    if !at_floor
                        && let Some(handle) = weak_note.upgrade()
                        && let Some(client) = &*lock(&handle.thread2)
                    {
                        client.note_checkpoint(seq_covered, size);
                    }
                }
                Err(CheckpointPost::Rejected(status, body)) => {
                    tracing::warn!(thread = %thread_id, status, %body, size, parts, "chat2 checkpoint rejected");
                    if status == 413
                        && let Some(handle) = weak_note.upgrade()
                        && let Ok(version) = loro::VersionVector::decode(&frontier_sent)
                    {
                        handle.park_checkpoint_too_large(version);
                    }
                    if status == 409
                        && relay_state.is_none()
                        && let Some(handle) = weak_note.upgrade()
                        && let Some(client) = &*lock(&handle.thread2)
                    {
                        client.refresh_checkpoint();
                    }
                    if let Some(state) = &relay_state {
                        state.checkpoint_failed();
                        state.checkpoint_refused(status, &body, weak_note.upgrade().as_deref());
                    }
                }
                Err(CheckpointPost::Failed(err)) => {
                    tracing::warn!(thread = %thread_id, error = %err, size, parts, "chat2 checkpoint POST failed");
                    if let Some(state) = &relay_state {
                        state.checkpoint_failed();
                    }
                }
            }
        });
    }

    fn evict_over_budget(&self) -> bool {
        let _opening = lock(&self.inner.opening);
        let mut by_age: Vec<(i64, String)> = {
            let handles = lock(&self.inner.handles);
            handles
                .values()
                .map(|h| (h.last_access.load(Ordering::Relaxed), h.thread_id.clone()))
                .collect()
        };
        by_age.sort_unstable();
        for (_, thread_id) in by_age {
            let (count, estimate) = {
                let handles = lock(&self.inner.handles);
                (
                    handles.len(),
                    handles
                        .values()
                        .map(|h| h.resident_estimate())
                        .sum::<usize>(),
                )
            };
            if count <= WARM_DOC_CAP && estimate <= pacific_doc::DOC_LRU_BYTE_BUDGET {
                return false;
            }
            let evicted = {
                let mut handles = lock(&self.inner.handles);
                match handles.get(&thread_id) {
                    Some(handle) if !self.pinned(handle) && Arc::strong_count(handle) == 1 => {
                        handles.remove(&thread_id)
                    }
                    _ => None,
                }
            };
            if let Some(handle) = evicted {
                self.save_snapshot_compacted(&handle);
                tracing::debug!(thread = %handle.thread_id, "doc evicted (LRU)");
            }
        }
        let handles = lock(&self.inner.handles);
        handles.len() > WARM_DOC_CAP
            || handles.values().map(|h| h.resident_estimate()).sum::<usize>()
                > pacific_doc::DOC_LRU_BYTE_BUDGET
    }

    fn seed_blocked(&self, handle: &Arc<ThreadDocHandle>) -> bool {
        if Arc::strong_count(&handle.doc) > 1 {
            return true;
        }
        if self.is_host(&handle.thread_id) {
            let is_processed = |id: &str| self.inner.store.is_processed(id).unwrap_or(false);
            match handle.doc.read_commands() {
                Ok(commands) => commands
                    .iter()
                    .any(|c| c.status == SessionCommandStatus::Pending && !is_processed(&c.id)),
                Err(_) => true,
            }
        } else {
            false
        }
    }

    fn pinned(&self, handle: &Arc<ThreadDocHandle>) -> bool {
        if handle.sync_started.load(Ordering::Acquire) {
            return true;
        }
        if handle.publication_failed.load(Ordering::Acquire) {
            return true;
        }
        if handle.messages_tx.receiver_count() > 0 || handle.queue_tx.receiver_count() > 0 {
            return true;
        }
        if !handle.relay_lets_socket_close() {
            return true;
        }
        if Arc::strong_count(&handle.doc) > 1 {
            return true;
        }
        if self.is_host(&handle.thread_id) {
            let is_processed = |id: &str| self.inner.store.is_processed(id).unwrap_or(false);
            match handle.doc.read_commands() {
                Ok(commands) => commands
                    .iter()
                    .any(|c| c.status == SessionCommandStatus::Pending && !is_processed(&c.id)),
                Err(_) => true,
            }
        } else {
            false
        }
    }

    pub fn probe_open_threads(&self) {
        let handles: Vec<Arc<ThreadDocHandle>> =
            lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            if let Some(thread2) = lock(&handle.thread2).as_ref() {
                thread2.probe();
            }
        }
    }

    pub fn probe_edge_reachability(&self) {
        let Some(edge) = self.inner.config.edge.clone() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let url = format!("{}/health", edge.url.trim_end_matches('/'));
        let http = self.inner.http.clone();
        self.spawn_worker_on(&runtime, async move {
            let res = http
                .get(&url)
                .timeout(std::time::Duration::from_secs(3))
                .send()
                .await;
            if let Ok(res) = res
                && res.status().is_success()
            {
                pacific_sync::wake::notify_online();
            }
        });
    }

    pub fn watch_transfers(&self) -> watch::Receiver<Vec<pacific_proto::TransferProgress>> {
        self.inner.transfers.subscribe()
    }

    fn transfer_progress_set(&self, upload_id: &str, file_name: &str, done: u64, total: u64) {
        self.inner.transfers.send_modify(|list| {
            match list.iter_mut().find(|t| t.upload_id == upload_id) {
                Some(t) => {
                    t.done = done;
                    t.total = total;
                }
                None => list.push(pacific_proto::TransferProgress {
                    upload_id: upload_id.to_string(),
                    file_name: file_name.to_string(),
                    done,
                    total,
                }),
            }
        });
    }

    fn transfer_progress_clear(&self, upload_id: &str) {
        self.inner.transfers.send_modify(|list| {
            list.retain(|t| t.upload_id != upload_id);
        });
    }

    pub fn watch_connectivity(&self) -> watch::Receiver<pacific_proto::Connectivity> {
        let tx = self
            .inner
            .connectivity
            .get_or_init(|| watch::channel(self.compute_connectivity()).0);
        let rx = tx.subscribe();
        if !self.inner.connectivity_started.swap(true, Ordering::SeqCst)
            && tokio::runtime::Handle::try_current().is_ok()
        {
            let host = self.clone();
            self.spawn_worker(async move {
                let mut held = 0u32;
                loop {
                    if !host.edge_expected() {
                        if host.inner.workspace.get().is_some() {
                            std::future::pending::<()>().await;
                        }
                        host.inner.workspace_wired.notified().await;
                        continue;
                    }
                    if held >= CONNECTIVITY_SETTLE_TICKS {
                        tokio::time::sleep_until(pacific_sync::wake::next_beat(CONNECTIVITY_STEADY))
                            .await;
                    } else {
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                    let next = host.compute_connectivity();
                    let healthy = connectivity_healthy(&next);
                    let changed = host.inner.connectivity.get().is_some_and(|tx| {
                        tx.send_if_modified(|cur| {
                            if *cur == next {
                                false
                            } else {
                                *cur = next;
                                true
                            }
                        })
                    });
                    let timing = lock(&host.inner.connectivity_grace).timing();
                    held = if changed || timing || !healthy { 0 } else { held.saturating_add(1) };
                }
            });
        }
        rx
    }

    fn edge_expected(&self) -> bool {
        self.inner.config.edge.is_some() || self.workspace().is_some_and(|w| w.edge_expected())
    }

    fn compute_connectivity(&self) -> pacific_proto::Connectivity {
        use pacific_proto::{ThreadConnectivity, Connectivity, ConnectivityState};
        let workspace = self.workspace();
        if !self.edge_expected() {
            return Connectivity::default();
        }
        let now = std::time::Instant::now();
        let mut handles: Vec<Arc<ThreadDocHandle>> =
            lock(&self.inner.handles).values().cloned().collect();
        handles.sort_by(|a, b| a.thread_id.cmp(&b.thread_id));
        let mut grace = lock(&self.inner.connectivity_grace);
        grace.retain_threads(|id| handles.iter().any(|handle| handle.thread_id == id));
        let threads = handles
            .into_iter()
            .map(|handle| {
                let snapshot = ThreadConnectionSnapshot::read(&handle);
                let stats = snapshot.stats.unwrap_or_default();
                let connected = !grace.degraded(
                    GraceKey::Thread(&handle.thread_id),
                    snapshot.sync_expected() && !stats.connected,
                    now,
                );
                ThreadConnectivity {
                    sync_state: self.thread_sync_state_for_handle(&handle, &snapshot),
                    thread_id: handle.thread_id.clone(),
                    connected,
                    delivery_live: snapshot.delivery_live,
                    pending_pushes: stats.pending_pushes,
                }
            })
            .collect();
        let reconnect = workspace.as_ref().and_then(|w| w.reconnect_state());
        let registry_connected = workspace
            .as_ref()
            .and_then(|w| w.sync_status())
            .is_some_and(|s| s.connected);
        let path_offline =
            grace.degraded(GraceKey::OsPath, pacific_sync::wake::path_is_offline(), now);
        let registry_down = grace.degraded(GraceKey::Registry, !registry_connected, now);
        let (state, retry_at_ms, last_failure) = if path_offline {
            (
                ConnectivityState::Offline,
                0,
                reconnect.and_then(|r| r.last_failure),
            )
        } else if !registry_down {
            (ConnectivityState::Connected, 0, None)
        } else {
            let reconnect = reconnect.unwrap_or_default();
            (
                ConnectivityState::Reconnecting,
                reconnect.retry_at_ms,
                reconnect.last_failure,
            )
        };
        Connectivity {
            state,
            retry_at_ms,
            last_failure,
            threads,
        }
    }

    pub fn thread_sync_state(&self, thread_id: &str) -> pacific_proto::ThreadSyncState {
        use pacific_proto::ThreadSyncState as S;
        let handle = lock(&self.inner.handles).get(thread_id).cloned();
        let Some(handle) = handle else {
            return S::Local;
        };
        let snapshot = ThreadConnectionSnapshot::read(&handle);
        self.thread_sync_state_for_handle(&handle, &snapshot)
    }

    fn thread_sync_state_for_handle(
        &self,
        handle: &ThreadDocHandle,
        snapshot: &ThreadConnectionSnapshot,
    ) -> pacific_proto::ThreadSyncState {
        use pacific_proto::ThreadSyncState as S;
        if handle.publication_failed.load(Ordering::Acquire) {
            return S::StorageError;
        }
        if self.inner.config.edge.is_none() {
            return S::Local;
        }
        if !snapshot.sync_started {
            return if snapshot.sync_requested {
                S::Waiting
            } else {
                S::Local
            };
        }
        match snapshot.stats {
            Some(stats) if snapshot.delivery_live && stats.pending_pushes == 0 => S::Synced,
            Some(_) if !snapshot.delivery_live && pacific_sync::wake::path_is_offline() => S::Offline,
            _ => S::Connecting,
        }
    }

    pub fn sync_resources(&self) -> serde_json::Value {
        let handles = lock(&self.inner.handles);
        let mut reasons =
            serde_json::json!({"views":0,"writers":0,"storageFailures":0,"connections":0});
        let mut waiting = 0usize;
        let mut oldest = 0i64;
        for h in handles.values() {
            if h.messages_tx.receiver_count() > 0 || h.queue_tx.receiver_count() > 0 {
                reasons["views"] = (reasons["views"].as_u64().unwrap() + 1).into();
            }
            if h.writers.load(Ordering::Acquire) > 0 {
                reasons["writers"] = (reasons["writers"].as_u64().unwrap() + 1).into();
            }
            if h.publication_failed.load(Ordering::Acquire) {
                reasons["storageFailures"] =
                    (reasons["storageFailures"].as_u64().unwrap() + 1).into();
            }
            if h.sync_started.load(Ordering::Acquire) {
                reasons["connections"] = (reasons["connections"].as_u64().unwrap() + 1).into();
            } else if h.sync_requested.load(Ordering::Acquire) {
                waiting += 1;
                oldest = oldest.max(now_ms() - h.last_access.load(Ordering::Relaxed));
            }
        }
        #[cfg(target_os = "linux")]
        let open_fds = std::fs::read_dir("/proc/self/fd")
            .ok()
            .map(|fds| fds.count());
        #[cfg(not(target_os = "linux"))]
        let open_fds: Option<usize> = None;
        #[cfg(unix)]
        let fd_limit = unsafe {
            let mut limit: libc::rlimit = std::mem::zeroed();
            (libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0).then_some(limit.rlim_cur as u64)
        };
        #[cfg(not(unix))]
        let fd_limit: Option<u64> = None;
        serde_json::json!({
            "budget": pacific_sync::budget::shared().stats(),
            "activeClientLimit": ACTIVE_SYNC_CAP,
            "openDocuments": handles.len(), "waitingDocuments": waiting,
            "documentLoads": self.inner.document_loads.load(Ordering::Relaxed),
            "oldestWaitingAccessAgeMs": oldest, "retainedBy": reasons,
            "openFileDescriptors": open_fds, "fileDescriptorLimit": fd_limit,
            "durable": self.inner.store.sync_work_counts().ok().map(|(batches, jobs)| serde_json::json!({"pendingBatches": batches, "pendingJobs": jobs})),
        })
    }

    pub fn sync_statuses(&self) -> Vec<(String, Option<pacific_sync::ThreadStatsSnapshot>)> {
        let handles: Vec<Arc<ThreadDocHandle>> =
            lock(&self.inner.handles).values().cloned().collect();
        let mut rows: Vec<(String, Option<pacific_sync::ThreadStatsSnapshot>)> = handles
            .iter()
            .map(|h| {
                (
                    h.thread_id.clone(),
                    lock(&h.thread2).as_ref().map(|client| client.stats()),
                )
            })
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    }

    pub fn purge_thread(&self, thread_id: &str) {
        let removed = lock(&self.inner.handles).remove(thread_id);
        drop(removed);
        if let Err(err) = self.inner.store.delete_snapshot(thread_id) {
            tracing::warn!(thread = %thread_id, error = %err, "snapshot delete failed");
        }
    }

    pub fn queue_command(
        &self,
        thread_id: &str,
        payload: SessionCommandPayload,
    ) -> Result<String, EngineError> {
        self.queue_command_with_transfers(thread_id, payload, Vec::new())
    }

    pub(crate) fn pending_input(&self, thread_id: &str) -> Result<Option<String>, EngineError> {
        let handle = self.open(thread_id)?;
        let entries = handle.doc.read_entries_shared()?;
        Ok(entries.iter().rev().flat_map(|e| e.parts.iter().rev()).find_map(|part| match part {
            pacific_doc::MessagePart::Input { request_id, resolved: false, .. } => Some(request_id.clone()),
            _ => None,
        }))
    }

    pub(crate) fn mark_sent_by(&self, thread_id: &str, id: &str, by: serde_json::Value) -> Result<(), EngineError> {
        self.open(thread_id)?.doc.mark_sent_by(id, by)?;
        Ok(())
    }

    pub fn queue_command_with_transfers(
        &self,
        thread_id: &str,
        payload: SessionCommandPayload,
        transfers: Vec<crate::uploads::AttachmentTransfer>,
    ) -> Result<String, EngineError> {
        tracing::debug!(target: "first_word", thread = %thread_id, "queue command");
        let handle = self.open(thread_id)?;
        if matches!(
            payload,
            SessionCommandPayload::Run { .. } | SessionCommandPayload::Steer { .. }
        ) && let Some(id) = self.hold_if_needed(thread_id, &payload, &transfers)?
        {
            self.unarchive_on_send(thread_id);
            return Ok(id);
        }
        let id = new_id();
        let now = now_ms();
        let based_on = handle.doc.read_entries_shared()?.last().map(|m| CommandBasedOn {
            turn_id: Some(m.id.clone()),
            frontier: None,
        });
        let is_message = matches!(
            payload,
            SessionCommandPayload::Run { .. } | SessionCommandPayload::Steer { .. }
        );
        let entry = SessionCommandEntry {
            id: id.clone(),
            payload,
            issued_by: self.inner.config.device_id.clone(),
            issued_at: now,
            based_on,
            expires_at: Some(now + self.command_ttl(thread_id)),
            status: SessionCommandStatus::Pending,
            resolution: None,
        };
        handle.doc.queue_command(&entry)?;
        if is_message {
            self.unarchive_on_send(thread_id);
        }
        self.nudge_remote_host(thread_id);
        self.spawn_command_delivery(thread_id, entry, transfers);
        Ok(id)
    }

    fn unarchive_on_send(&self, thread_id: &str) {
        let Some(workspace) = self.workspace() else {
            return;
        };
        match workspace.thread(thread_id) {
            Ok(Some(thread)) if thread.archived => {
                if let Err(err) = workspace.set_thread_archived(thread_id, false) {
                    tracing::warn!(thread = %thread_id, error = %err, "unarchive on send failed");
                }
            }
            _ => {}
        }
    }

    pub fn queue_message(
        &self,
        thread_id: &str,
        text: &str,
        attachments: Vec<String>,
    ) -> Result<String, EngineError> {
        self.queue_message_with_behavior(thread_id, text, attachments, false)
    }

    pub fn queue_message_with_behavior(
        &self,
        thread_id: &str,
        text: &str,
        attachments: Vec<String>,
        hold_for_turn_end: bool,
    ) -> Result<String, EngineError> {
        self.queue_message_with_transfers(
            thread_id,
            text,
            attachments,
            hold_for_turn_end,
            Vec::new(),
        )
    }

    pub fn queue_message_with_transfers(
        &self,
        thread_id: &str,
        text: &str,
        attachments: Vec<String>,
        hold_for_turn_end: bool,
        transfers: Vec<crate::uploads::AttachmentTransfer>,
    ) -> Result<String, EngineError> {
        self.queue_message_with_config(
            thread_id,
            text,
            attachments,
            hold_for_turn_end,
            transfers,
            None,
        )
    }

    pub fn queue_message_with_config(
        &self,
        thread_id: &str,
        text: &str,
        attachments: Vec<String>,
        hold_for_turn_end: bool,
        transfers: Vec<crate::uploads::AttachmentTransfer>,
        config: Option<pacific_proto::ThreadConfig>,
    ) -> Result<String, EngineError> {
        let handle = self.open(thread_id)?;
        let id = new_id();
        let item = QueuedMessage {
            id: id.clone(),
            text: queued_row_text(text, !attachments.is_empty()).to_string(),
            attachments,
            hold_for_turn_end,
            issued_by: self.inner.config.device_id.clone(),
            issued_at: now_ms(),
            edited_at: None,
            delivery_gate: None,
            config,
        };
        if self.hold_row_if_needed(thread_id, &item, &transfers)? {
            self.unarchive_on_send(thread_id);
            return Ok(id);
        }
        handle.doc.push_queued(&item)?;
        handle.publish_queue();
        self.spawn_row_transfers(thread_id, transfers);
        self.unarchive_on_send(thread_id);
        self.nudge_remote_host(thread_id);
        Ok(id)
    }

    pub fn update_queued_message(
        &self,
        thread_id: &str,
        id: &str,
        text: &str,
    ) -> Result<bool, EngineError> {
        let handle = self.open(thread_id)?;
        let changed = handle.doc.set_queued_text(id, text, now_ms())?;
        if changed {
            handle.publish_queue();
        }
        Ok(changed)
    }

    pub fn move_queued_message(
        &self,
        thread_id: &str,
        id: &str,
        to_index: usize,
    ) -> Result<bool, EngineError> {
        let handle = self.open(thread_id)?;
        let changed = handle.doc.move_queued(id, to_index)?;
        if changed {
            handle.publish_queue();
        }
        Ok(changed)
    }

    pub async fn remove_queued_message(
        &self,
        thread_id: &str,
        id: &str,
    ) -> Result<bool, EngineError> {
        if !self.is_host(thread_id) {
            return Err(EngineError::Other(format!(
                "device {} does not host thread {thread_id}",
                self.inner.config.device_id
            )));
        }
        let handle = self.open(thread_id)?;
        let _drain = handle.drain_lock.lock().await;
        let removed = handle.doc.remove_queued(id)?;
        if removed {
            handle.publish_queue();
        }
        Ok(removed)
    }

    pub async fn begin_queued_message_edit(
        &self,
        thread_id: &str,
        id: &str,
        owner_device_id: &str,
        owner_instance_id: &str,
    ) -> Result<BeginQueueEditOutcome, EngineError> {
        if !self.is_host(thread_id) {
            return Err(EngineError::Other(format!(
                "device {} does not host thread {thread_id}",
                self.inner.config.device_id
            )));
        }
        let handle = self.open(thread_id)?;
        let _drain = handle.drain_lock.lock().await;
        let now = now_ms();
        let Some(item) = handle
            .doc
            .read_queue()?
            .into_iter()
            .find(|item| item.id == id)
        else {
            return Ok(BeginQueueEditOutcome::Missing);
        };
        if let Some(QueueDeliveryGate::Editing {
            owner_device_id: held_device,
            owner_instance_id: held_instance,
            expires_at_ms,
            ..
        }) = &item.delivery_gate
            && *expires_at_ms > now
            && !(held_device == owner_device_id && held_instance == owner_instance_id)
        {
            return Ok(BeginQueueEditOutcome::Locked {
                owner_device_id: held_device.clone(),
                expires_at_ms: *expires_at_ms,
            });
        }

        let lease_id = new_id();
        let expires_at_ms = now + QUEUE_EDIT_LEASE_MS;
        let gate = QueueDeliveryGate::Editing {
            lease_id: lease_id.clone(),
            owner_device_id: owner_device_id.to_string(),
            owner_instance_id: owner_instance_id.to_string(),
            acquired_at_ms: now,
            expires_at_ms,
            base_text_hash: queue_text_hash(&item.text),
        };
        let base_text_hash = queue_text_hash(&item.text);
        if !handle.doc.set_queued_delivery_gate(id, Some(&gate))? {
            return Ok(BeginQueueEditOutcome::Missing);
        }
        handle.publish_queue();
        self.save_snapshot(&handle);
        self.arm_queue_edit_expiry(&handle, id, &lease_id, expires_at_ms);
        Ok(BeginQueueEditOutcome::Acquired {
            lease_id,
            text: item.text,
            attachments: item.attachments,
            base_text_hash,
            expires_at_ms,
        })
    }

    pub async fn renew_queued_message_edit(
        &self,
        thread_id: &str,
        id: &str,
        lease_id: &str,
    ) -> Result<RenewQueueEditOutcome, EngineError> {
        if !self.is_host(thread_id) {
            return Err(EngineError::Other(format!(
                "device {} does not host thread {thread_id}",
                self.inner.config.device_id
            )));
        }
        let handle = self.open(thread_id)?;
        let _drain = handle.drain_lock.lock().await;
        let now = now_ms();
        let Some(item) = handle
            .doc
            .read_queue()?
            .into_iter()
            .find(|item| item.id == id)
        else {
            return Ok(RenewQueueEditOutcome::Missing);
        };
        let QueueDeliveryGate::Editing {
            lease_id: current,
            owner_device_id,
            owner_instance_id,
            acquired_at_ms,
            expires_at_ms,
            base_text_hash,
        } = item
            .delivery_gate
            .unwrap_or(QueueDeliveryGate::ReviewRequired {
                previous_lease_id: String::new(),
                owner_device_id: String::new(),
                since_ms: now,
                base_text_hash: String::new(),
            })
        else {
            return Ok(RenewQueueEditOutcome::Lost);
        };
        if current != lease_id || expires_at_ms <= now {
            if current == lease_id && expires_at_ms <= now {
                let review = QueueDeliveryGate::ReviewRequired {
                    previous_lease_id: current,
                    owner_device_id,
                    since_ms: now,
                    base_text_hash,
                };
                let _ = handle.doc.set_queued_delivery_gate(id, Some(&review));
                handle.publish_queue();
                self.save_snapshot(&handle);
            }
            return Ok(RenewQueueEditOutcome::Lost);
        }
        let expires_at_ms = now + QUEUE_EDIT_LEASE_MS;
        let renewed = QueueDeliveryGate::Editing {
            lease_id: current,
            owner_device_id,
            owner_instance_id,
            acquired_at_ms,
            expires_at_ms,
            base_text_hash,
        };
        if !handle.doc.set_queued_delivery_gate(id, Some(&renewed))? {
            return Ok(RenewQueueEditOutcome::Missing);
        }
        handle.publish_queue();
        self.arm_queue_edit_expiry(&handle, id, lease_id, expires_at_ms);
        Ok(RenewQueueEditOutcome::Renewed { expires_at_ms })
    }

    pub async fn finish_queued_message_edit(
        &self,
        thread_id: &str,
        id: &str,
        lease_id: &str,
        action: FinishQueueEditAction,
        text: Option<&str>,
        expected_text_hash: Option<&str>,
    ) -> Result<FinishQueueEditOutcome, EngineError> {
        self.finish_queued_message_edit_with_attachments(
            thread_id,
            id,
            lease_id,
            action,
            text,
            expected_text_hash,
            None,
        )
        .await
    }

    pub async fn finish_queued_message_edit_with_attachments(
        &self,
        thread_id: &str,
        id: &str,
        lease_id: &str,
        action: FinishQueueEditAction,
        text: Option<&str>,
        expected_text_hash: Option<&str>,
        attachments: Option<&[String]>,
    ) -> Result<FinishQueueEditOutcome, EngineError> {
        if !self.is_host(thread_id) {
            return Err(EngineError::Other(format!(
                "device {} does not host thread {thread_id}",
                self.inner.config.device_id
            )));
        }
        if action == FinishQueueEditAction::Commit
            && (text.is_none() || expected_text_hash.is_none())
        {
            return Err(EngineError::Other(
                "commit requires text and expectedTextHash".into(),
            ));
        }
        let handle = self.open(thread_id)?;
        let outcome = {
            let _drain = handle.drain_lock.lock().await;
            let Some(item) = handle
                .doc
                .read_queue()?
                .into_iter()
                .find(|item| item.id == id)
            else {
                return Ok(FinishQueueEditOutcome::Missing);
            };
            let (current_lease, base_text_hash) = match &item.delivery_gate {
                Some(QueueDeliveryGate::Editing {
                    lease_id,
                    base_text_hash,
                    ..
                }) => (lease_id, base_text_hash),
                Some(QueueDeliveryGate::ReviewRequired {
                    previous_lease_id,
                    base_text_hash,
                    ..
                }) => (previous_lease_id, base_text_hash),
                None => return Ok(FinishQueueEditOutcome::Lost),
            };
            if current_lease != lease_id {
                return Ok(FinishQueueEditOutcome::Lost);
            }
            if action == FinishQueueEditAction::Commit
                && (expected_text_hash != Some(base_text_hash.as_str())
                    || queue_text_hash(&item.text) != *base_text_hash)
            {
                return Ok(FinishQueueEditOutcome::Conflict {
                    current_text: item.text,
                });
            }

            let replacement = match action {
                FinishQueueEditAction::Commit => Some(queued_row_text(
                    text.unwrap_or_default(),
                    attachments.map_or(!item.attachments.is_empty(), |kept| !kept.is_empty()),
                )),
                FinishQueueEditAction::Cancel | FinishQueueEditAction::ReleaseUnchanged => None,
                FinishQueueEditAction::Discard => Some(""),
            };
            if !handle.doc.finish_queued_edit_with_attachments(
                id,
                replacement,
                if action == FinishQueueEditAction::Commit {
                    attachments
                } else {
                    None
                },
                now_ms(),
            )? {
                return Ok(FinishQueueEditOutcome::Missing);
            }
            handle.publish_queue();
            self.save_snapshot(&handle);
            match action {
                FinishQueueEditAction::Commit => FinishQueueEditOutcome::Committed,
                FinishQueueEditAction::Cancel => FinishQueueEditOutcome::Cancelled,
                FinishQueueEditAction::Discard => FinishQueueEditOutcome::Discarded,
                FinishQueueEditAction::ReleaseUnchanged => FinishQueueEditOutcome::Released,
            }
        };
        self.drain_queue(&handle).await;
        Ok(outcome)
    }

    fn arm_existing_queue_edit_expiries(&self, handle: &Arc<ThreadDocHandle>) {
        let Ok(queue) = handle.doc.read_queue() else {
            return;
        };
        for item in queue {
            if let Some(QueueDeliveryGate::Editing {
                lease_id,
                expires_at_ms,
                ..
            }) = item.delivery_gate
            {
                self.arm_queue_edit_expiry(handle, &item.id, &lease_id, expires_at_ms);
            }
        }
    }

    fn arm_queue_edit_expiry(
        &self,
        handle: &Arc<ThreadDocHandle>,
        id: &str,
        lease_id: &str,
        expires_at_ms: i64,
    ) {
        let delay_ms = expires_at_ms.saturating_sub(now_ms()).max(0) as u64;
        let host = self.clone();
        let handle = handle.clone();
        let id = id.to_string();
        let lease_id = lease_id.to_string();
        self.spawn_worker(async move {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            host.expire_queued_message_edit(&handle, &id, &lease_id, expires_at_ms)
                .await;
        });
    }

    async fn expire_queued_message_edit(
        &self,
        handle: &Arc<ThreadDocHandle>,
        id: &str,
        lease_id: &str,
        scheduled_expires_at_ms: i64,
    ) {
        let changed = {
            let _drain = handle.drain_lock.lock().await;
            let Ok(queue) = handle.doc.read_queue() else {
                return;
            };
            let Some(item) = queue.into_iter().find(|item| item.id == id) else {
                return;
            };
            let Some(QueueDeliveryGate::Editing {
                lease_id: current_lease_id,
                owner_device_id,
                expires_at_ms,
                base_text_hash,
                ..
            }) = item.delivery_gate
            else {
                return;
            };
            if current_lease_id != lease_id
                || expires_at_ms != scheduled_expires_at_ms
                || expires_at_ms > now_ms()
            {
                return;
            }
            let review = QueueDeliveryGate::ReviewRequired {
                previous_lease_id: current_lease_id,
                owner_device_id,
                since_ms: now_ms(),
                base_text_hash,
            };
            let Ok(changed) = handle.doc.set_queued_delivery_gate(id, Some(&review)) else {
                return;
            };
            if changed {
                handle.publish_queue();
                self.save_snapshot(handle);
            }
            changed
        };
        if changed {
            self.drain_queue(handle).await;
        }
    }

    pub async fn send_queued_now(&self, thread_id: &str, id: &str) -> Result<bool, EngineError> {
        if !self.is_host(thread_id) {
            return Err(EngineError::Other(format!(
                "device {} does not host thread {thread_id}",
                self.inner.config.device_id
            )));
        }
        let handle = self.open(thread_id)?;
        let _drain = handle.drain_lock.lock().await;
        let Some(candidate) = handle
            .doc
            .read_queue()?
            .into_iter()
            .find(|item| item.id == id)
        else {
            return Ok(false);
        };
        if candidate.delivery_gate.is_some() {
            return Err(EngineError::Other(
                "queued message is blocked for editing or review".into(),
            ));
        }
        let Some(item) = handle.doc.take_queued(id)? else {
            return Ok(false);
        };
        let was_paused = handle.queue_paused.swap(false, Ordering::AcqRel);
        handle.publish_queue();
        if let Err(err) = self
            .dispatch_queued(&handle, &item, QueueSend::Interrupt)
            .await
        {
            if was_paused {
                handle.queue_paused.store(true, Ordering::Release);
            }
            let _ = handle.doc.insert_queued(0, &item);
            handle.publish_queue();
            return Err(err);
        }
        Ok(true)
    }

    pub async fn steer_queued_now(&self, thread_id: &str, id: &str) -> Result<bool, EngineError> {
        if !self.is_host(thread_id) {
            return Err(EngineError::Other(format!(
                "device {} does not host thread {thread_id}",
                self.inner.config.device_id
            )));
        }
        let handle = self.open(thread_id)?;
        let _drain = handle.drain_lock.lock().await;
        let Some(candidate) = handle
            .doc
            .read_queue()?
            .into_iter()
            .find(|item| item.id == id)
        else {
            return Ok(false);
        };
        if !self.missing_row_attachments(&candidate).is_empty() {
            return Err(EngineError::Other(
                "this message's images are still uploading".into(),
            ));
        }
        if candidate.delivery_gate.is_some() {
            return Err(EngineError::Other(
                "queued message is blocked for editing or review".into(),
            ));
        }
        if self.sessions().is_some_and(|sessions| {
            sessions.defers_to_turn_end(thread_id, None)
                || candidate
                    .config
                    .as_ref()
                    .is_some_and(|cfg| !sessions.live_run_matches_config(thread_id, cfg))
        }) {
            let Some(item) = handle.doc.take_queued(id)? else {
                return Ok(false);
            };
            handle
                .doc
                .insert_queued(handle.steer_slot(&item.id)?, &item)?;
            handle.queue_paused.store(false, Ordering::Release);
            handle.publish_queue();
            return Ok(true);
        }
        let Some(item) = handle.doc.take_queued(id)? else {
            return Ok(false);
        };
        let was_paused = handle.queue_paused.swap(false, Ordering::AcqRel);
        handle.publish_queue();
        if let Err(err) = self.dispatch_queued(&handle, &item, QueueSend::Steer).await {
            if was_paused {
                handle.queue_paused.store(true, Ordering::Release);
            }
            let _ = handle.doc.insert_queued(0, &item);
            handle.publish_queue();
            return Err(err);
        }
        Ok(true)
    }

    pub async fn drain_queue(&self, handle: &Arc<ThreadDocHandle>) {
        let Some(_dispatch) = self.dispatch_guard() else {
            return;
        };
        let Some(sessions) = self.sessions() else {
            return;
        };
        if !self.is_host(&handle.thread_id) || self.is_chat_quiesced(&handle.thread_id) {
            return;
        }
        let _drain = handle.drain_lock.lock().await;
        if !self.is_host(&handle.thread_id) || self.is_chat_quiesced(&handle.thread_id) {
            return;
        }
        self.thaw_recovered_queue(handle, &sessions);
        if handle.queue_paused.load(Ordering::Acquire) {
            return;
        }
        loop {
            let Ok(Some(head)) = handle.doc.read_queue().map(|q| q.into_iter().next()) else {
                return;
            };
            match &head.delivery_gate {
                Some(QueueDeliveryGate::Editing {
                    lease_id,
                    owner_device_id,
                    expires_at_ms,
                    base_text_hash,
                    ..
                }) if *expires_at_ms <= now_ms() => {
                    let review = QueueDeliveryGate::ReviewRequired {
                        previous_lease_id: lease_id.clone(),
                        owner_device_id: owner_device_id.clone(),
                        since_ms: now_ms(),
                        base_text_hash: base_text_hash.clone(),
                    };
                    let _ = handle.doc.set_queued_delivery_gate(&head.id, Some(&review));
                    handle.publish_queue();
                    self.save_snapshot(handle);
                    return;
                }
                Some(QueueDeliveryGate::Editing {
                    lease_id,
                    expires_at_ms,
                    ..
                }) => {
                    self.arm_queue_edit_expiry(handle, &head.id, lease_id, *expires_at_ms);
                    return;
                }
                Some(QueueDeliveryGate::ReviewRequired { .. }) => return,
                None => {}
            }
            if sessions.turn_in_flight(&handle.thread_id) {
                return;
            }
            if sessions.holds_background_work(&handle.thread_id) {
                let effective_cfg = head.config.clone().or_else(|| {
                    self.workspace()
                        .and_then(|ws| ws.thread_config(&handle.thread_id))
                });
                if let Some(cfg) = effective_cfg
                    && sessions.config_requires_transport_restart(&handle.thread_id, cfg.harness, cfg.access)
                {
                    return;
                }
            }
            let missing = self.missing_row_attachments(&head);
            if !missing.is_empty() {
                self.fetch_from_store(&handle.thread_id, &missing);
                if self.row_bytes_lost(&head, &missing) && self.fail_queued_row(handle, &head) {
                    self.forget_store_looks(&missing);
                    continue;
                }
                tracing::info!(thread = %handle.thread_id, row = %head.id,
                    "queued row held: attachment bytes in transit");
                self.arm_attachment_wait(handle);
                return;
            }
            let send = QueueSend::NextTurn;
            let Ok(Some(item)) = handle.doc.take_queued(&head.id) else {
                return;
            };
            lock(&handle.steered_rows).retain(|row| row != &item.id);
            handle.publish_queue();
            if let Err(err) = self.dispatch_queued(handle, &item, send).await {
                tracing::warn!(thread = %handle.thread_id, error = %err, "queued send failed");
                handle.queue_paused.store(true, Ordering::Release);
                let _ = handle.doc.insert_queued(0, &item);
                handle.publish_queue();
                return;
            }
        }
    }

    pub(crate) async fn deliver_wake(
        &self,
        thread_id: &str,
        message_id: &str,
        text: &str,
    ) -> Result<bool, EngineError> {
        let Some(_dispatch) = self.dispatch_guard() else {
            return Ok(false);
        };
        let Some(sessions) = self.sessions() else {
            return Ok(false);
        };
        if !self.is_host(thread_id) {
            return Err(EngineError::Other(format!("this device no longer hosts thread {thread_id}")));
        }
        let handle = self.open(thread_id)?;
        let _drain = handle.drain_lock.lock().await;
        if sessions.turn_in_flight(thread_id) {
            return Ok(false);
        }
        let item = QueuedMessage::new(message_id, text, self.inner.config.device_id.clone());
        self.dispatch_queued(&handle, &item, QueueSend::NextTurn).await?;
        Ok(true)
    }

    async fn await_earlier_prompts(
        &self,
        sessions: &SessionsEngine,
        handle: &Arc<ThreadDocHandle>,
        stop_id: &str,
    ) {
        let started = tokio::time::Instant::now();
        loop {
            let bound = if sessions.turn_in_flight(&handle.thread_id) {
                std::time::Duration::from_secs(2)
            } else {
                std::time::Duration::from_secs(15)
            };
            if started.elapsed() >= bound {
                return;
            }
            let Ok(commands) = handle.doc.read_commands() else {
                return;
            };
            let Some(at) = commands.iter().position(|c| c.id == stop_id) else {
                return;
            };
            let earlier_prompt = commands[..at].iter().any(|c| {
                c.status == SessionCommandStatus::Pending
                    && matches!(
                        c.payload,
                        SessionCommandPayload::Run { .. } | SessionCommandPayload::Steer { .. }
                    )
            });
            if !earlier_prompt {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    async fn await_earlier_controls(&self, handle: &Arc<ThreadDocHandle>, prompt_id: &str) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        while tokio::time::Instant::now() < deadline {
            let Ok(commands) = handle.doc.read_commands() else {
                return;
            };
            let Some(at) = commands.iter().position(|c| c.id == prompt_id) else {
                return;
            };
            let earlier_control = {
                let executing = lock(&self.inner.executing);
                commands[..at].iter().any(|c| {
                    c.status == SessionCommandStatus::Pending
                        && !matches!(
                            c.payload,
                            SessionCommandPayload::Run { .. } | SessionCommandPayload::Steer { .. }
                        )
                        && executing.contains(&c.id)
                })
            };
            if !earlier_control {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    async fn interrupt_and_pause_queue(
        &self,
        sessions: &SessionsEngine,
        handle: &Arc<ThreadDocHandle>,
    ) -> Result<bool, EngineError> {
        let _drain = handle.drain_lock.lock().await;
        let delegated = sessions.stop_delegated(&handle.thread_id);
        for child in &delegated {
            crate::delegation::interrupt(self, child);
        }
        if !sessions.turn_in_flight(&handle.thread_id)
            && !sessions.holds_background_work(&handle.thread_id)
        {
            return Ok(!delegated.is_empty());
        }
        handle.queue_frozen_by_recovery.store(false, Ordering::Release);
        handle.queue_paused.store(true, Ordering::Release);
        self.cancel_held_sends(handle);
        match sessions.interrupt(&handle.thread_id).await {
            Ok(true) => Ok(true),
            Ok(false) => {
                handle.queue_paused.store(false, Ordering::Release);
                Ok(false)
            }
            Err(err) => {
                handle.queue_paused.store(false, Ordering::Release);
                Err(err)
            }
        }
    }

    fn cancel_held_sends(&self, handle: &Arc<ThreadDocHandle>) {
        lock(&handle.held_sends).clear();
        lock(&handle.steered_rows).clear();
        handle.publish_queue();
    }

    async fn dispatch_queued(
        &self,
        handle: &Arc<ThreadDocHandle>,
        item: &QueuedMessage,
        send: QueueSend,
    ) -> Result<(), EngineError> {
        let Some(sessions) = self.sessions() else {
            return Err(EngineError::Other("sessions engine not wired".into()));
        };
        let thread_id = &handle.thread_id;
        let message_id = item.id.clone();
        if !self.missing_row_attachments(item).is_empty() {
            return Err(EngineError::Other(
                "this message's images are still uploading".into(),
            ));
        }
        let mut attachments = item.attachments.clone();
        let held = lock(&handle.held_sends).remove(&item.id);
        let mut prompt = if held.is_some() {
            item.text.clone()
        } else {
            queued_message_prompt(&item.text, &attachments)
        };
        self.resolve_attachment_refs(&mut prompt, &mut attachments);
        if send == QueueSend::Steer
            && item
                .config
                .as_ref()
                .is_none_or(|cfg| sessions.live_run_matches_config(thread_id, cfg))
        {
            match sessions
                .steer_now(
                    thread_id,
                    &prompt,
                    attachments.clone(),
                    Some(message_id.clone()),
                    now_ms(),
                )
                .await?
            {
                SteerOutcome::Accepted => return Ok(()),
                SteerOutcome::DeferredByUpdate => {
                    return Err(EngineError::Other(
                        "agent update pending; the message remains queued".into(),
                    ));
                }
                SteerOutcome::NotSteerable => {}
            }
        }
        if send == QueueSend::Interrupt && sessions.turn_in_flight(thread_id) {
            sessions.stop_turn(thread_id).await?;
        }
        let previous = sessions.last_request(thread_id);
        let request = held.or_else(|| {
            self.request_from_thread_row(thread_id, &prompt)
                .map(|mut current| {
                    if let Some(previous) = &previous {
                        current.auto_approve = previous.auto_approve;
                        current.worktree = previous.worktree.clone();
                    }
                    current
                })
                .or(previous)
        });
        let Some(mut request) = request else {
            return Err(EngineError::Other(
                "no live run and no prior run config".into(),
            ));
        };
        if let Some(cfg) = &item.config {
            request.harness = Some(cfg.harness);
            request.model = cfg.model.clone();
            request.reasoning = cfg.reasoning;
            request.model_options = cfg.model_options.clone();
        }
        request.prompt = prompt;
        request.resume = None;
        request.attachments = attachments;
        let harness = self.harness_for_request(thread_id, &request);
        self.dispatch_with_source_context(&sessions, thread_id, harness, request, Some(message_id))
            .await?;
        if let Some(cfg) = &item.config
            && let Some(ws) = self.workspace()
        {
            let mut updated = ws.thread_config(thread_id).unwrap_or_else(|| cfg.clone());
            updated.harness = cfg.harness;
            updated.model = cfg.model.clone();
            updated.reasoning = cfg.reasoning;
            updated.model_options = cfg.model_options.clone();
            if let Err(err) = ws.set_thread_config(thread_id, &updated) {
                tracing::warn!(thread = %thread_id, error = %err, "queued row thread config update failed");
            }
        }
        Ok(())
    }

    fn nudge_remote_host(&self, thread_id: &str) {
        if self.inner.config.edge.is_none() || self.remote_host_for(thread_id).is_none() {
            return;
        }
        if let Err(err) = self.inner.store.schedule_sync_job(thread_id, "remote-wake") {
            tracing::warn!(thread = %thread_id, %err, "remote host wake persistence failed");
        }
    }

    fn remote_host_for(&self, thread_id: &str) -> Option<String> {
        let workspace = self.workspace()?;
        let host_device = match workspace.thread(thread_id) {
            Ok(Some(thread)) => thread.device_id,
            _ => return None,
        };
        (host_device != self.inner.config.device_id).then_some(host_device)
    }

    fn spawn_command_delivery(
        &self,
        thread_id: &str,
        entry: SessionCommandEntry,
        transfers: Vec<crate::uploads::AttachmentTransfer>,
    ) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let host = self.clone();
        let thread = thread_id.to_string();
        self.spawn_worker_on(&runtime, async move {
            let Some(target) = host.remote_host_for(&thread) else {
                return;
            };
            if !transfers.is_empty() && !host.deliver_attachments(&thread, &transfers).await {
                return;
            }
            let mut wake = pacific_sync::wake::subscribe();
            let mut online = pacific_sync::wake::subscribe_online();
            let give_up = tokio::time::Instant::now() + RELAY_GIVE_UP;
            let grace_end = tokio::time::Instant::now() + ROWS_GRACE;
            while tokio::time::Instant::now() < grace_end {
                if host.rows_flushed(&thread) {
                    return;
                }
                tokio::time::sleep(ROWS_POLL).await;
            }
            let mut backoff = RELAY_BACKOFF_BASE;
            loop {
                if host.rows_flushed(&thread) {
                    return;
                }
                match host.relay_command(&target, &thread, &entry).await {
                    Ok(outcome) => {
                        tracing::info!(thread = %thread, device = %target, command = %entry.id,
                            outcome, "command delivered via peer relay");
                        return;
                    }
                    Err(err) => {
                        tracing::warn!(thread = %thread, device = %target, error = %err,
                            backoff_ms = backoff.as_millis() as u64,
                            "peer-relay delivery retrying");
                    }
                }
                if tokio::time::Instant::now() >= give_up {
                    tracing::warn!(thread = %thread, command = %entry.id,
                        "peer-relay delivery gave up; command remains queued in the doc");
                    return;
                }
                while wake.try_recv().is_ok() {}
                while online.try_recv().is_ok() {}
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    _ = wake.recv() => {}
                    _ = online.recv() => {}
                }
                backoff = (backoff * 2).min(RELAY_BACKOFF_CAP);
            }
        });
    }

    async fn deliver_attachments(
        &self,
        thread: &str,
        transfers: &[crate::uploads::AttachmentTransfer],
    ) -> bool {
        let mut wake = pacific_sync::wake::subscribe();
        let mut online = pacific_sync::wake::subscribe_online();
        let mut backoff = TRANSFER_BACKOFF_BASE;
        let deadline = tokio::time::Instant::now() + ATTACHMENT_WAIT_MAX;
        loop {
            let Some(target) = self.remote_host_for(thread) else {
                return true;
            };
            match self.push_attachments(&target, transfers).await {
                Ok(()) => {
                    tracing::info!(thread = %thread, device = %target,
                        count = transfers.len(), "queued attachments delivered");
                    self.nudge_remote_host(thread);
                    return true;
                }
                Err(TransferError::Permanent(err)) => {
                    tracing::warn!(thread = %thread, device = %target, error = %err,
                        "queued attachment transfer failed permanently");
                    return false;
                }
                Err(TransferError::Transient(err)) => {
                    tracing::warn!(thread = %thread, device = %target, error = %err,
                        backoff_ms = backoff.as_millis() as u64,
                        "queued attachment transfer retrying");
                }
            }
            if tokio::time::Instant::now() >= deadline {
                tracing::warn!(thread = %thread, "queued attachment transfer gave up (wait cap)");
                return false;
            }
            while wake.try_recv().is_ok() {}
            while online.try_recv().is_ok() {}
            tokio::select! {
                _ = tokio::time::sleep(backoff) => {}
                _ = wake.recv() => {}
                _ = online.recv() => {}
            }
            backoff = (backoff * 2).min(TRANSFER_BACKOFF_CAP);
        }
    }

    fn rows_flushed(&self, thread_id: &str) -> bool {
        let handle = lock(&self.inner.handles).get(thread_id).cloned();
        handle
            .and_then(|h| lock(&h.thread2).as_ref().map(|c| c.stats()))
            .is_some_and(|s| s.connected && s.pending_pushes == 0)
    }

    async fn relay_command(
        &self,
        target: &str,
        thread_id: &str,
        entry: &SessionCommandEntry,
    ) -> Result<&'static str, String> {
        let supported = self
            .workspace()
            .and_then(|ws| ws.read_devices().ok())
            .into_iter()
            .flatten()
            .find(|d| d.id == target)
            .and_then(|d| d.version.as_deref().and_then(pacific_proto::version_triple))
            .is_some_and(|v| v >= RELAY_MIN_VERSION);
        if !supported {
            return Err("host does not support relay delivery (version gate)".into());
        }
        let links = self
            .inner
            .links
            .get()
            .ok_or_else(|| "peer links not wired".to_string())?;
        let client = links
            .client(target)
            .await
            .map_err(|e| format!("peer link: {e}"))?;
        let params = serde_json::json!({ "chatId": thread_id, "entry": entry });
        let call = client.call(pacific_rpc::methods::RELAY_COMMAND, params);
        match tokio::time::timeout(RELAY_CALL_TIMEOUT, call).await {
            Err(_) => {
                links.invalidate(target);
                Err("relay call timed out; peer link suspect".into())
            }
            Ok(Err(pacific_rpc::RpcError::Failed(err))) => Err(format!("host refused: {err}")),
            Ok(Err(err)) => {
                links.invalidate(target);
                Err(format!("relay call failed: {err}"))
            }
            Ok(Ok(reply)) => Ok(match reply.get("outcome").and_then(|v| v.as_str()) {
                Some("executed") => "executed",
                Some("duplicate") => "duplicate",
                Some("expired") => "expired",
                Some("superseded") => "superseded",
                _ => "accepted",
            }),
        }
    }

    pub fn retry_delivery(&self, thread_id: &str) -> Result<(), EngineError> {
        self.retry_delivery_within(thread_id, 0)
    }

    pub fn restart_waiting_clocks(&self, thread_id: &str) -> Result<(), EngineError> {
        let known = self
            .workspace()
            .and_then(|w| w.thread(thread_id).ok().flatten())
            .is_some();
        if !known {
            return Ok(());
        }
        self.retry_delivery_within(thread_id, WAKE_BOOT_MARGIN_MS)
    }

    fn retry_delivery_within(&self, thread_id: &str, ending_within: i64) -> Result<(), EngineError> {
        let handle = self.open(thread_id)?;
        if let Some(thread2) = lock(&handle.thread2).as_ref() {
            thread2.redial();
        }
        let held_messages = self.held_message_ids(thread_id);
        if held_messages.is_empty() {
            self.nudge_remote_host(thread_id);
        }
        self.retry_held_sends(thread_id)?;
        let peer_transfers = self.peer_transfers_needed(thread_id);
        let commands = handle.doc.read_commands()?;
        let ends_by = now_ms() + ending_within;
        let ending = |c: &SessionCommandEntry| {
            c.status == SessionCommandStatus::Pending && c.effective_expiry() <= ends_by
        };
        let pending: Vec<SessionCommandEntry> = commands
            .iter()
            .filter(|c| {
                c.status == SessionCommandStatus::Pending
                    && !ending(c)
                    && !self.inner.store.is_processed(&c.id).unwrap_or(false)
            })
            .cloned()
            .collect();
        for entry in pending {
            let transfers = if peer_transfers {
                command_transfers(&entry)
            } else {
                Vec::new()
            };
            self.spawn_command_delivery(thread_id, entry, transfers);
        }
        let messages = handle.doc.read_entries_shared().unwrap_or_default();
        let message_landed = |mid: &str| messages.iter().any(|m| m.id == mid);
        let mut latest_dead: HashMap<String, &SessionCommandEntry> = HashMap::new();
        for c in &commands {
            let Some(mid) = (match &c.payload {
                SessionCommandPayload::Run { message_id, .. } => Some(message_id.as_str()),
                SessionCommandPayload::Steer { message_id, .. } => message_id.as_deref(),
                _ => None,
            }) else {
                continue;
            };
            if message_landed(mid) || held_messages.iter().any(|held| held == mid) {
                continue;
            }
            let dead = match c.status {
                SessionCommandStatus::Rejected | SessionCommandStatus::Expired => true,
                SessionCommandStatus::Pending if ending(c) => {
                    !lock(&self.inner.executing).contains(&c.id)
                }
                SessionCommandStatus::Pending => {
                    self.inner.store.is_processed(&c.id).unwrap_or(false)
                        && !lock(&self.inner.executing).contains(&c.id)
                }
                _ => false,
            };
            if !dead {
                continue;
            }
            let live_attempt = commands.iter().any(|o| {
                o.id != c.id
                    && o.status == SessionCommandStatus::Pending
                    && !ending(o)
                    && !self.inner.store.is_processed(&o.id).unwrap_or(false)
                    && match (&o.payload, &c.payload) {
                        (
                            SessionCommandPayload::Run { message_id: a, .. },
                            SessionCommandPayload::Run { message_id: b, .. },
                        ) => a == b,
                        (
                            SessionCommandPayload::Steer { message_id: a, .. },
                            SessionCommandPayload::Steer { message_id: b, .. },
                        ) => a == b,
                        _ => false,
                    }
            });
            if live_attempt {
                continue;
            }
            match latest_dead.entry(mid.to_string()) {
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    if c.issued_at > slot.get().issued_at {
                        slot.insert(c);
                    }
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(c);
                }
            }
        }
        for old in latest_dead.values() {
            if old.status == SessionCommandStatus::Pending {
                let why = if ending(old) {
                    "its time ran out while it waited — superseded by retry"
                } else {
                    "interrupted before completion — superseded by retry"
                };
                self.resolve_command(&handle, &old.id, SessionCommandStatus::Rejected, Some(why));
            }
            let now = now_ms();
            let reissue = SessionCommandEntry {
                id: new_id(),
                payload: old.payload.clone(),
                issued_by: self.inner.config.device_id.clone(),
                issued_at: now,
                based_on: messages.last().map(|m| CommandBasedOn {
                    turn_id: Some(m.id.clone()),
                    frontier: None,
                }),
                expires_at: Some(now + self.command_ttl(thread_id)),
                status: SessionCommandStatus::Pending,
                resolution: None,
            };
            tracing::info!(thread = %thread_id, old = %old.id, new = %reissue.id,
                "retry re-issues a dead send attempt");
            let transfers = command_transfers(&reissue);
            if self.hold_reissue(thread_id, &reissue, &transfers)? {
                continue;
            }
            handle.doc.queue_command(&reissue)?;
            self.spawn_command_delivery(thread_id, reissue, transfers);
        }
        if tokio::runtime::Handle::try_current().is_ok() {
            let host = self.clone();
            let handle = handle.clone();
            self.spawn_worker(async move { host.drain_commands(&handle).await });
        }
        Ok(())
    }

    pub async fn ingest_relayed_command(
        &self,
        thread_id: &str,
        entry: SessionCommandEntry,
    ) -> Result<&'static str, EngineError> {
        let handle = self.open(thread_id)?;
        let missing = self.missing_attachments(&entry);
        if !missing.is_empty() {
            self.fetch_from_store(thread_id, &missing);
            return Err(EngineError::Other("attachments not landed yet".into()));
        }
        let sessions = self
            .sessions()
            .ok_or_else(|| EngineError::Other("executor unavailable".into()))?;
        let _prompt_guard = if matches!(
            entry.payload,
            SessionCommandPayload::Run { .. } | SessionCommandPayload::Steer { .. }
        ) {
            Some(handle.command_drain_lock.lock().await)
        } else {
            None
        };
        let commands = handle.doc.read_commands()?;
        let messages = handle.doc.read_entries_shared().unwrap_or_default();
        let current_turn_id = messages.last().map(|m| m.id.clone());
        let turn_is_past = |turn_id: &str| turn_is_past(turn_id, &entry, &commands, &messages);
        let is_processed = |id: &str| self.inner.store.is_processed(id).unwrap_or(false);
        let disposition = evaluate_command(
            &entry,
            &EvaluationContext {
                is_processed: &is_processed,
                now_ms: now_ms(),
                entries: &commands,
                current_turn_id: current_turn_id.as_deref(),
                turn_is_past: &turn_is_past,
            },
        );
        if matches!(disposition, CommandDisposition::Skip) {
            return Ok("duplicate");
        }
        if !lock(&self.inner.executing).insert(entry.id.clone()) {
            return Ok("duplicate");
        }
        let marked = self.inner.store.mark_processed(&entry.id);
        let result = match marked {
            Err(err) => Err(err.into()),
            Ok(false) => Ok("duplicate"),
            Ok(true) => match disposition {
                CommandDisposition::Skip => Ok("duplicate"),
                CommandDisposition::Expired => Ok("expired"),
                CommandDisposition::Superseded => Ok("superseded"),
                CommandDisposition::Execute => match {
                    if _prompt_guard.is_some() {
                        self.await_earlier_controls(&handle, &entry.id).await;
                    }
                    self.execute(&sessions, &handle, &entry).await
                } {
                    Ok(_) => Ok("executed"),
                    Err(err) => Err(err),
                },
            },
        };
        lock(&self.inner.executing).remove(&entry.id);
        result
    }

    async fn push_attachments(
        &self,
        target: &str,
        transfers: &[crate::uploads::AttachmentTransfer],
    ) -> Result<(), TransferError> {
        use TransferError::{Permanent, Transient};
        let Some(links) = self.inner.links.get() else {
            return Err(Permanent("peer links not wired".into()));
        };
        let Some(uploads) = self.inner.uploads.get() else {
            return Err(Permanent("uploads not wired".into()));
        };
        let client = links
            .client(target)
            .await
            .map_err(|e| Transient(format!("peer link: {e}")))?;
        for transfer in transfers {
            let source = uploads.pending_target(&transfer.upload_id, &transfer.file_name);
            let bytes = tokio::fs::read(&source)
                .await
                .map_err(|e| Permanent(format!("staged attachment missing: {e}")))?;
            let total = bytes.len() as u64;
            self.transfer_progress_set(&transfer.upload_id, &transfer.file_name, 0, total);
            let _progress = TransferProgressGuard {
                host: self,
                upload_id: &transfer.upload_id,
            };
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let mut start = 0usize;
            let mut seq = 0u64;
            loop {
                let end = (start + TRANSFER_CHUNK_B64).min(b64.len());
                let params = serde_json::json!({
                    "uploadId": transfer.upload_id, "seq": seq, "data": &b64[start..end],
                });
                let call = client.call(pacific_rpc::methods::UPLOAD_CHUNK, params);
                match tokio::time::timeout(TRANSFER_CHUNK_TIMEOUT, call).await {
                    Err(_) => {
                        links.invalidate(target);
                        return Err(Transient("chunk push timed out; peer link suspect".into()));
                    }
                    Ok(Err(pacific_rpc::RpcError::Failed(err))) => {
                        return Err(Permanent(format!("host refused chunk: {err}")));
                    }
                    Ok(Err(err)) => {
                        links.invalidate(target);
                        return Err(Transient(format!("chunk push failed: {err}")));
                    }
                    Ok(Ok(_)) => {}
                }
                start = end;
                seq += 1;
                let done = ((start as u64) * 3 / 4).min(total);
                self.transfer_progress_set(&transfer.upload_id, &transfer.file_name, done, total);
                if start >= b64.len() {
                    break;
                }
            }
            let params = serde_json::json!({
                "uploadId": transfer.upload_id, "fileName": transfer.file_name,
            });
            let call = client.call(pacific_rpc::methods::UPLOAD_COMMIT, params);
            match tokio::time::timeout(TRANSFER_COMMIT_TIMEOUT, call).await {
                Err(_) => {
                    links.invalidate(target);
                    return Err(Transient("commit timed out; peer link suspect".into()));
                }
                Ok(Err(pacific_rpc::RpcError::Failed(err))) => {
                    return Err(Permanent(format!("host refused commit: {err}")));
                }
                Ok(Err(err)) => {
                    links.invalidate(target);
                    return Err(Transient(format!("commit failed: {err}")));
                }
                Ok(Ok(_)) => {}
            }
        }
        Ok(())
    }

    pub fn upload_tool_sidecar(&self, thread_id: &str, payload: pacific_doc::SidecarPayload) {
        self.enqueue_tool_sidecar(thread_id, payload, false);
    }

    pub fn upload_tool_sidecar_durable(&self, thread_id: &str, payload: pacific_doc::SidecarPayload) {
        self.enqueue_tool_sidecar(thread_id, payload, true);
    }

    fn enqueue_tool_sidecar(
        &self,
        thread_id: &str,
        payload: pacific_doc::SidecarPayload,
        durable: bool,
    ) {
        let Some(edge) = self.inner.config.edge.clone() else {
            return;
        };
        let mut items: Vec<(String, String, &'static str, Vec<u8>)> = Vec::new();
        if let Some(output) = payload.output {
            items.push((
                format!("{thread_id}/{}", payload.part_id),
                payload.part_id.clone(),
                "text/plain; charset=utf-8",
                output.into_bytes(),
            ));
        }
        if let Some(diff) = &payload.diff
            && let Ok(json) = serde_json::to_vec(diff)
        {
            let diff_part = format!("{}.diff", payload.part_id);
            items.push((
                format!("{thread_id}/{diff_part}"),
                diff_part,
                "application/json",
                json,
            ));
        }
        for (blob_key, part_id, content_type, raw_body) in items {
            let Some((body, is_tombstone)) =
                bound_sidecar_body(&part_id, content_type, raw_body, durable)
            else {
                continue;
            };
            let rev = match self.inner.store.next_sidecar_rev(
                &blob_key,
                thread_id,
                &part_id,
                content_type,
                durable.then_some(body.as_slice()),
            ) {
                Ok(rev) => rev,
                Err(err) => {
                    tracing::warn!(blob_key, error = %err, "failed to persist sidecar revision");
                    continue;
                }
            };
            let url = format!(
                "{}/blob/{}/{}",
                edge.url.trim_end_matches('/'),
                thread_id,
                encode_part_segment(&part_id)
            );
            self.enqueue_sidecar_item(
                blob_key,
                QueuedSidecarUpload {
                    url,
                    part_id,
                    content_type: content_type.to_owned(),
                    rev,
                    body,
                    durable,
                    is_tombstone,
                },
            );
        }
    }

    fn resume_pending_sidecar_corrections(&self) {
        let Some(edge) = self.inner.config.edge.clone() else {
            return;
        };
        let pending = match self.inner.store.list_pending_sidecar_corrections() {
            Ok(rows) if !rows.is_empty() => rows,
            Ok(_) => return,
            Err(err) => {
                tracing::warn!(error = %err, "failed to load pending sidecar corrections");
                return;
            }
        };
        for row in pending {
            let Some((body, is_tombstone)) =
                bound_sidecar_body(&row.part_id, &row.content_type, row.body, true)
            else {
                continue;
            };
            let url = format!(
                "{}/blob/{}/{}",
                edge.url.trim_end_matches('/'),
                row.thread_id,
                encode_part_segment(&row.part_id)
            );
            self.enqueue_sidecar_item(
                row.blob_key,
                QueuedSidecarUpload {
                    url,
                    part_id: row.part_id,
                    content_type: row.content_type,
                    rev: row.rev,
                    body,
                    durable: true,
                    is_tombstone,
                },
            );
        }
    }

    fn enqueue_sidecar_item(&self, blob_key: String, item: QueuedSidecarUpload) {
        let Some(edge) = self.inner.config.edge.clone() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (should_spawn, wake) = {
            let mut queues = lock(&self.inner.sidecar_queue);
            let slot = queues.entry(blob_key.clone()).or_default();
            let replace = slot.pending.as_ref().is_none_or(|cur| {
                if cur.durable && !item.durable {
                    false
                } else {
                    item.rev > cur.rev || (item.rev == cur.rev && item.durable)
                }
            });
            if replace {
                slot.pending = Some(item);
            }
            let wake = slot.wake.clone();
            if slot.running {
                (false, wake)
            } else {
                slot.running = true;
                (true, wake)
            }
        };
        wake.notify_one();
        if !should_spawn {
            return;
        }
        let inner = self.inner.clone();
        self.spawn_worker_on(&runtime, async move {
            enum UploadResult {
                Acked,
                RetryTransient,
                RetryWithTombstone,
                TerminalDrop,
            }

            let mut current: Option<QueuedSidecarUpload> = None;
            let mut backoff = std::time::Duration::from_millis(100);
            loop {
                let mut next = {
                    let mut queues = lock(&inner.sidecar_queue);
                    let newer = queues.get_mut(&blob_key).and_then(|slot| {
                        let take = match (&current, &slot.pending) {
                            (Some(cur), Some(pend)) => {
                                pend.rev > cur.rev && (!cur.durable || pend.durable)
                            }
                            (None, Some(_)) => true,
                            _ => false,
                        };
                        if take { slot.pending.take() } else { None }
                    });
                    if let Some(item) = newer {
                        backoff = std::time::Duration::from_millis(100);
                        item
                    } else if let Some(retry) = current.take() {
                        retry
                    } else {
                        if let Some(slot) = queues.get_mut(&blob_key) {
                            slot.running = false;
                            if slot.pending.is_none() {
                                queues.remove(&blob_key);
                            }
                        }
                        break;
                    }
                };

                let outcome = match edge.bearer().await {
                    Ok(bearer) => {
                        let sent = inner
                            .http
                            .put(&next.url)
                            .bearer_auth(&bearer)
                            .header("content-type", &next.content_type)
                            .header("x-pacific-blob-rev", next.rev.to_string())
                            .body(next.body.clone())
                            .send()
                            .await;
                        match sent {
                            Ok(res) if res.status().is_success() => UploadResult::Acked,
                            Ok(res) if res.status() == reqwest::StatusCode::CONFLICT => {
                                let verified_superseded = match res.json::<serde_json::Value>().await
                                {
                                    Ok(val) => {
                                        val.get("stale").and_then(serde_json::Value::as_bool)
                                            == Some(true)
                                            && val
                                                .get("currentRev")
                                                .and_then(serde_json::Value::as_str)
                                                .and_then(|s| s.parse::<u64>().ok())
                                                .is_some_and(|cur| cur >= next.rev)
                                    }
                                    Err(_) => false,
                                };
                                if verified_superseded {
                                    UploadResult::Acked
                                } else {
                                    tracing::warn!(
                                        url = %next.url,
                                        rev = next.rev,
                                        durable = next.durable,
                                        "tool sidecar upload returned unverified 409; retrying"
                                    );
                                    UploadResult::RetryTransient
                                }
                            }
                            Ok(res) if res.status() == reqwest::StatusCode::PAYLOAD_TOO_LARGE => {
                                if next.durable && !next.is_tombstone {
                                    tracing::warn!(
                                        url = %next.url,
                                        rev = next.rev,
                                        "tool sidecar upload rejected 413; falling back to bounded tombstone"
                                    );
                                    UploadResult::RetryWithTombstone
                                } else {
                                    tracing::error!(
                                        url = %next.url,
                                        rev = next.rev,
                                        durable = next.durable,
                                        "tool sidecar upload permanently rejected with 413; dropping"
                                    );
                                    UploadResult::TerminalDrop
                                }
                            }
                            Ok(res)
                                if res.status().is_client_error()
                                    && !matches!(
                                        res.status(),
                                        reqwest::StatusCode::UNAUTHORIZED
                                            | reqwest::StatusCode::FORBIDDEN
                                            | reqwest::StatusCode::REQUEST_TIMEOUT
                                            | reqwest::StatusCode::TOO_MANY_REQUESTS
                                    ) =>
                            {
                                tracing::error!(
                                    url = %next.url,
                                    rev = next.rev,
                                    status = res.status().as_u16(),
                                    durable = next.durable,
                                    "tool sidecar upload permanently rejected; dropping"
                                );
                                UploadResult::TerminalDrop
                            }
                            Ok(res) => {
                                tracing::warn!(
                                    url = %next.url,
                                    rev = next.rev,
                                    status = res.status().as_u16(),
                                    durable = next.durable,
                                    "tool sidecar upload rejected transiently"
                                );
                                UploadResult::RetryTransient
                            }
                            Err(err) => {
                                let err = describe_http_error(err);
                                tracing::warn!(
                                    url = %next.url,
                                    rev = next.rev,
                                    error = %err,
                                    durable = next.durable,
                                    "tool sidecar upload failed"
                                );
                                UploadResult::RetryTransient
                            }
                        }
                    }
                    Err(_) => UploadResult::RetryTransient,
                };

                match outcome {
                    UploadResult::Acked | UploadResult::TerminalDrop => {
                        if next.durable {
                            let _ = inner.store.ack_sidecar_correction(&blob_key, next.rev);
                        }
                        backoff = std::time::Duration::from_millis(100);
                        continue;
                    }
                    UploadResult::RetryWithTombstone => {
                        next.body = sidecar_tombstone_body(&next.part_id, &next.content_type);
                        next.is_tombstone = true;
                        current = Some(next);
                        continue;
                    }
                    UploadResult::RetryTransient => {
                        if !next.durable {
                            continue;
                        }
                    }
                }
                current = Some(next);
                tokio::select! {
                    biased;
                    _ = inner.shutdown.cancelled() => {
                        let mut queues = lock(&inner.sidecar_queue);
                        if let Some(slot) = queues.get_mut(&blob_key) {
                            slot.running = false;
                            if slot.pending.is_none() {
                                queues.remove(&blob_key);
                            }
                        }
                        break;
                    }
                    _ = wake.notified() => {}
                    _ = tokio::time::sleep(backoff) => {
                        backoff = (backoff * 2).min(std::time::Duration::from_secs(30));
                    }
                }
            }
        });
    }

    pub async fn fetch_tool_blob(&self, blob_ref: &str) -> Result<String, EngineError> {
        let valid = blob_ref.split_once('/').is_some_and(|(thread, part)| {
            !thread.is_empty()
                && thread.len() <= 128
                && thread
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                && !part.is_empty()
                && part.len() <= 200
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:#~-".contains(&b))
        });
        if !valid {
            return Err(EngineError::Other(format!("bad blob ref: {blob_ref}")));
        }
        let Some(edge) = self.inner.config.edge.clone() else {
            return Err(EngineError::Other("offline: no edge configured".into()));
        };
        let bearer = edge.bearer().await?;
        let (thread, part) = blob_ref.split_once('/').expect("validated above");
        let url = format!(
            "{}/blob/{}/{}",
            edge.url.trim_end_matches('/'),
            thread,
            encode_part_segment(part)
        );
        let res = self
            .inner
            .http
            .get(&url)
            .bearer_auth(&bearer)
            .send()
            .await
            .map_err(|e| {
                EngineError::Other(format!("sidecar fetch failed: {}", describe_http_error(e)))
            })?;
        if !res.status().is_success() {
            return Err(EngineError::Other(format!(
                "sidecar fetch: HTTP {}",
                res.status().as_u16()
            )));
        }
        res.text().await.map_err(|e| {
            EngineError::Other(format!(
                "sidecar body read failed: {}",
                describe_http_error(e)
            ))
        })
    }

    fn is_host(&self, thread_id: &str) -> bool {
        let Some(ws) = self.workspace() else {
            return true;
        };
        let Ok(Some(thread)) = ws.thread(thread_id) else {
            return ws.is_host(thread_id);
        };
        let mut epochs = lock(&self.inner.observed_host_epochs);
        if let Some(prev_epoch) = epochs.get(thread_id).copied() {
            if thread.host_epoch < prev_epoch {
                tracing::warn!(
                    thread = %thread_id,
                    observed = prev_epoch,
                    seen = thread.host_epoch,
                    "hostEpoch regressed; fencing thread host"
                );
                return false;
            }
            if thread.host_epoch > prev_epoch {
                epochs.insert(thread_id.to_owned(), thread.host_epoch);
            }
        } else {
            epochs.insert(thread_id.to_owned(), thread.host_epoch);
        }
        thread.device_id == self.inner.config.device_id
    }

    pub(crate) fn harness_for(&self, thread_id: &str) -> HarnessId {
        self.workspace()
            .and_then(|ws| ws.thread_config(thread_id))
            .map(|config| config.harness)
            .unwrap_or(self.inner.config.default_harness)
    }

    pub(crate) fn harness_for_request(
        &self,
        thread_id: &str,
        request: &pacific_proto::RunRequest,
    ) -> HarnessId {
        request.harness.unwrap_or_else(|| self.harness_for(thread_id))
    }

    pub async fn drain_commands(&self, handle: &Arc<ThreadDocHandle>) {
        self.drain_command_kind(handle, false).await;
    }

    async fn drain_command_kind(&self, handle: &Arc<ThreadDocHandle>, controls_only: bool) {
        if controls_only && self.inner.parked.load(Ordering::SeqCst) {
            return;
        }
        let _dispatch = if controls_only {
            None
        } else {
            match self.dispatch_guard() {
                Some(guard) => Some(guard),
                None => return,
            }
        };
        let Some(sessions) = self.sessions() else {
            return;
        };
        if !self.is_host(&handle.thread_id) || self.is_chat_quiesced(&handle.thread_id) {
            return;
        }
        let mut prompt_guard = if controls_only {
            None
        } else {
            handle.command_drain_lock.try_lock().ok()
        };
        let mut skipped: HashSet<String> = HashSet::new();
        loop {
            if !self.is_host(&handle.thread_id) || self.is_chat_quiesced(&handle.thread_id) {
                return;
            }
            let commands = match handle.doc.read_commands() {
                Ok(commands) => commands,
                Err(err) => {
                    tracing::warn!(thread = %handle.thread_id, error = %err, "command read failed");
                    return;
                }
            };
            let is_processed = |id: &str| self.inner.store.is_processed(id).unwrap_or(false);
            let still_pending = |id: &str| {
                handle.doc.read_commands().is_ok_and(|now| {
                    now.iter()
                        .any(|c| c.id == id && c.status == SessionCommandStatus::Pending)
                })
            };
            for c in &commands {
                if c.status == SessionCommandStatus::Pending
                    && !skipped.contains(&c.id)
                    && is_processed(&c.id)
                    && !lock(&self.inner.executing).contains(&c.id)
                    && still_pending(&c.id)
                {
                    tracing::warn!(thread = %handle.thread_id, command = %c.id,
                        "command consumed but never resolved (crash mid-execute?); rejecting");
                    self.resolve_command(
                        handle,
                        &c.id,
                        SessionCommandStatus::Rejected,
                        Some("interrupted before completion — retry to send again"),
                    );
                    skipped.insert(c.id.clone());
                }
            }
            let Some(entry) = commands
                .iter()
                .find(|c| {
                    c.status == SessionCommandStatus::Pending
                        && !skipped.contains(&c.id)
                        && !is_processed(&c.id)
                        && (prompt_guard.is_some()
                            || !matches!(
                                c.payload,
                                SessionCommandPayload::Run { .. }
                                    | SessionCommandPayload::Steer { .. }
                            ))
                })
                .cloned()
            else {
                if prompt_guard.is_none() && !controls_only {
                    prompt_guard = Some(handle.command_drain_lock.lock().await);
                    continue;
                }
                return;
            };
            let messages = handle.doc.read_entries_shared().unwrap_or_default();
            let current_turn_id = messages.last().map(|m| m.id.clone());
            let turn_is_past = |turn_id: &str| turn_is_past(turn_id, &entry, &commands, &messages);
            let disposition = evaluate_command(
                &entry,
                &EvaluationContext {
                    is_processed: &is_processed,
                    now_ms: now_ms(),
                    entries: &commands,
                    current_turn_id: current_turn_id.as_deref(),
                    turn_is_past: &turn_is_past,
                },
            );
            if matches!(disposition, CommandDisposition::Execute) {
                let missing = self.missing_attachments(&entry);
                if !missing.is_empty() {
                    self.fetch_from_store(&handle.thread_id, &missing);
                    if now_ms().saturating_sub(entry.issued_at) < ATTACHMENT_WAIT_MAX_MS
                        || self.bytes_on_their_way(&missing)
                    {
                        tracing::info!(thread = %handle.thread_id, command = %entry.id,
                            missing = missing.len(), "command deferred: attachment bytes in transit");
                        self.arm_attachment_wait(handle);
                        return;
                    }
                    if !lock(&self.inner.executing).insert(entry.id.clone()) {
                        skipped.insert(entry.id.clone());
                        continue;
                    }
                    if let Err(err) = self.inner.store.mark_processed(&entry.id) {
                        tracing::error!(thread = %handle.thread_id, error = %err,
                            "processed-ledger write failed; halting drain");
                        lock(&self.inner.executing).remove(&entry.id);
                        return;
                    }
                    tracing::warn!(thread = %handle.thread_id, command = %entry.id,
                        "command rejected: attachments never arrived");
                    self.forget_store_looks(&missing);
                    self.resolve_command(
                        handle,
                        &entry.id,
                        SessionCommandStatus::Rejected,
                        Some("attachments never arrived"),
                    );
                    lock(&self.inner.executing).remove(&entry.id);
                    continue;
                }
            }
            if !lock(&self.inner.executing).insert(entry.id.clone()) {
                skipped.insert(entry.id.clone());
                continue;
            }
            if let Err(err) = self.inner.store.mark_processed(&entry.id) {
                tracing::error!(thread = %handle.thread_id, error = %err, "processed-ledger write failed; halting drain");
                lock(&self.inner.executing).remove(&entry.id);
                return;
            }
            match disposition {
                CommandDisposition::Skip => {
                    skipped.insert(entry.id.clone());
                }
                CommandDisposition::Expired => {
                    self.resolve_command(handle, &entry.id, SessionCommandStatus::Expired, None);
                }
                CommandDisposition::Superseded => {
                    self.resolve_command(handle, &entry.id, SessionCommandStatus::Superseded, None);
                }
                CommandDisposition::Execute => {
                    if matches!(
                        entry.payload,
                        SessionCommandPayload::Run { .. } | SessionCommandPayload::Steer { .. }
                    ) {
                        crate::wake_trace::mark_command(entry.issued_at);
                        tracing::debug!(target: "first_word", thread = %handle.thread_id, "drain picked the run");
                        self.await_earlier_controls(handle, &entry.id).await;
                    }
                    let (status, resolution) = match self.execute(&sessions, handle, &entry).await {
                        Ok(outcome) => outcome,
                        Err(err) => (SessionCommandStatus::Rejected, Some(err.to_string())),
                    };
                    self.resolve_command(handle, &entry.id, status, resolution.as_deref());
                    if status == SessionCommandStatus::Rejected
                        && matches!(&entry.payload, SessionCommandPayload::Run { request, .. } if request.worktree.is_some())
                    {
                        sessions.failed_to_start(&handle.thread_id);
                    }
                }
            }
            lock(&self.inner.executing).remove(&entry.id);
        }
    }

    fn missing_attachments(&self, entry: &SessionCommandEntry) -> Vec<String> {
        let refs: Vec<String> = match &entry.payload {
            SessionCommandPayload::Run { request, .. } => request
                .attachments
                .iter()
                .filter(|p| crate::uploads::is_pending_ref(p))
                .cloned()
                .collect(),
            SessionCommandPayload::Steer { prompt, .. } => crate::uploads::pending_refs_in(prompt),
            _ => Vec::new(),
        };
        if refs.is_empty() {
            return refs;
        }
        let Some(uploads) = self.inner.uploads.get() else {
            return Vec::new();
        };
        refs.into_iter()
            .filter(|r| uploads.resolve_pending(r).is_none())
            .collect()
    }

    fn arm_attachment_wait(&self, handle: &Arc<ThreadDocHandle>) {
        let thread = handle.thread_id.clone();
        if !lock(&self.inner.drain_waiting).insert(thread.clone()) {
            return;
        }
        let weak = Arc::downgrade(handle);
        let host = self.clone();
        self.spawn_worker(async move {
            loop {
                tokio::time::sleep(ATTACHMENT_WAIT_RECHECK).await;
                let Some(handle) = weak.upgrade() else { break };
                if !host.awaiting_attachments(&handle) {
                    break;
                }
                host.drain_commands(&handle).await;
                host.drain_queue(&handle).await;
                let Some(handle) = weak.upgrade() else { break };
                if !host.awaiting_attachments(&handle) {
                    break;
                }
            }
            lock(&host.inner.drain_waiting).remove(&thread);
        });
    }

    fn awaiting_attachments(&self, handle: &Arc<ThreadDocHandle>) -> bool {
        let commands = handle.doc.read_commands().unwrap_or_default();
        let command_waiting = commands.iter().any(|c| {
            c.status == SessionCommandStatus::Pending
                && !self.inner.store.is_processed(&c.id).unwrap_or(false)
                && !self.missing_attachments(c).is_empty()
        });
        command_waiting
            || handle
                .doc
                .read_queue()
                .ok()
                .and_then(|q| q.into_iter().next())
                .is_some_and(|head| !self.missing_row_attachments(&head).is_empty())
    }

    fn resolve_request_attachments(&self, request: &mut pacific_proto::RunRequest) {
        self.resolve_attachment_refs(&mut request.prompt, &mut request.attachments);
    }

    fn resolve_attachment_refs(&self, prompt: &mut String, attachments: &mut [String]) {
        let Some(uploads) = self.inner.uploads.get() else {
            return;
        };
        for path in attachments.iter_mut() {
            if let Some(abs) = uploads.localize(path) {
                *prompt = crate::uploads::rewrite_pending_ref(prompt, path, &abs);
                *path = abs;
            }
        }
        for path in crate::uploads::attachment_lines_in(&prompt.clone()) {
            if let Some(abs) = uploads.localize(&path) {
                *prompt = crate::uploads::rewrite_pending_ref(prompt, &path, &abs);
            }
        }
    }

    fn missing_row_attachments(&self, item: &QueuedMessage) -> Vec<String> {
        let Some(uploads) = self.inner.uploads.get() else {
            return Vec::new();
        };
        let mut refs: Vec<String> = item
            .attachments
            .iter()
            .filter(|p| crate::uploads::is_pending_ref(p))
            .cloned()
            .collect();
        for r in crate::uploads::pending_refs_in(&item.text) {
            if !refs.contains(&r) {
                refs.push(r);
            }
        }
        refs.into_iter()
            .filter(|r| uploads.resolve_pending(r).is_none())
            .collect()
    }

    fn resolve_prompt_attachments(&self, prompt: &str) -> String {
        let Some(uploads) = self.inner.uploads.get() else {
            return prompt.to_string();
        };
        let mut out = prompt.to_string();
        let mut refs = crate::uploads::pending_refs_in(prompt);
        for path in crate::uploads::attachment_lines_in(prompt) {
            if !refs.contains(&path) {
                refs.push(path);
            }
        }
        for r in refs {
            if let Some(abs) = uploads.localize(&r) {
                out = crate::uploads::rewrite_pending_ref(&out, &r, &abs);
            }
        }
        out
    }

    fn resolve_command(
        &self,
        handle: &ThreadDocHandle,
        command_id: &str,
        status: SessionCommandStatus,
        resolution: Option<&str>,
    ) {
        if let Err(err) = handle
            .doc
            .set_command_status(command_id, status, resolution)
        {
            tracing::warn!(
                thread = %handle.thread_id,
                command = %command_id,
                error = %err,
                "command outcome write failed"
            );
        }
    }

    fn cancelled_by_stop(
        &self,
        handle: &Arc<ThreadDocHandle>,
        entry: &SessionCommandEntry,
    ) -> Option<String> {
        let message_id = match &entry.payload {
            SessionCommandPayload::Run { message_id, .. } => message_id.clone(),
            SessionCommandPayload::Steer { message_id, .. } => {
                message_id.clone().unwrap_or_else(|| entry.id.clone())
            }
            _ => return None,
        };
        let stop = lock(&handle.stopped_by).clone()?;
        let commands = handle.doc.read_commands().ok()?;
        let at = commands.iter().position(|c| c.id == entry.id)?;
        let stop_at = commands.iter().position(|c| c.id == stop)?;
        (at < stop_at).then_some(message_id)
    }

    async fn execute(
        &self,
        sessions: &SessionsEngine,
        handle: &Arc<ThreadDocHandle>,
        entry: &SessionCommandEntry,
    ) -> Result<(SessionCommandStatus, Option<String>), EngineError> {
        let thread_id = &handle.thread_id;
        if let Some(message_id) = self.cancelled_by_stop(handle, entry) {
            let (prompt, attachments) = match &entry.payload {
                SessionCommandPayload::Run { request, .. } => {
                    (request.prompt.clone(), request.attachments.clone())
                }
                SessionCommandPayload::Steer { prompt, .. } => (prompt.clone(), Vec::new()),
                _ => (String::new(), Vec::new()),
            };
            let row = QueuedMessage {
                id: message_id,
                text: prompt,
                attachments,
                hold_for_turn_end: false,
                issued_by: entry.issued_by.clone(),
                issued_at: entry.issued_at.min(now_ms()),
                edited_at: None,
                delivery_gate: None,
                config: None,
            };
            let queued = handle.doc.read_queue().is_ok_and(|q| q.iter().any(|r| r.id == row.id));
            if !queued && let Err(err) = handle.doc.insert_queued(0, &row) {
                tracing::warn!(thread = %thread_id, error = %err, "message cancelled by a Stop not kept in the queue");
            }
            handle.queue_paused.store(true, Ordering::Release);
            handle.publish_queue();
            tracing::info!(thread = %thread_id, "prompt sent before a Stop that has acted: held in the queue");
            return Ok((
                SessionCommandStatus::Applied,
                Some("cancelled by the Stop sent after it".into()),
            ));
        }
        match &entry.payload {
            SessionCommandPayload::Run {
                request,
                message_id,
            } => {
                let mut request = request.clone();
                request.mcp = None;
                request.extra_mcp.clear();
                request.env.clear();
                request.system_instructions = None;
                request.disable_native_subagents = false;
                request.code_mode = false;
                request.pacific_mcp_only = false;
                self.resolve_request_attachments(&mut request);
                let worktree_spec = request.worktree.take();
                let fresh_worktree = match &worktree_spec {
                    Some(spec) => {
                        let (cwd, fresh) = self.materialize_worktree(thread_id, &spec).await?;
                        request.cwd = cwd;
                        fresh
                    }
                    None => None,
                };
                if let Some(ws) = self.workspace() {
                    ws.claim_thread(thread_id, Some(&request.cwd))?;
                    if pacific_proto::projectless::is_home_cwd(&request.cwd)
                        && let Ok(Some(thread)) = ws.thread(thread_id)
                        && let Some(cwd) = thread.cwd.filter(|cwd| {
                            thread.space_id.is_none() && pacific_proto::projectless::is_scratch_cwd(cwd)
                        })
                    {
                        request.cwd = cwd;
                    }
                    if let Some(wt) = &fresh_worktree {
                        if let Err(err) = ws.set_thread_cwd(thread_id, &wt.path) {
                            tracing::warn!(thread = %thread_id, error = %err, "worktree cwd stamp failed");
                        }
                        if let Err(err) = ws.set_thread_branch(thread_id, &wt.branch) {
                            tracing::warn!(thread = %thread_id, error = %err, "worktree branch stamp failed");
                        }
                    }
                }
                if let Some(spec) = worktree_spec.as_ref()
                    && spec.space_id.is_some()
                {
                    self.complete_worktree_setup_handoff(
                        &entry.id,
                        thread_id,
                        spec,
                        fresh_worktree.as_ref(),
                    );
                }
                let harness = self.harness_for_request(thread_id, &request);
                let thread_config = self.workspace().and_then(|ws| ws.thread_config(thread_id));
                if let Some(config) = &thread_config {
                    request.inherit_thread_config(harness, config);
                }
                if let Some(ws) = self.workspace()
                    && thread_config.is_none()
                {
                    let config = pacific_proto::ThreadConfig {
                        harness,
                        model: request.model.clone(),
                        reasoning: request.reasoning,
                        unrecognized_reasoning: None,
                        unrecognized_sandbox: None,
                        model_options: request.model_options.clone(),
                        sandbox: request.sandbox,
                        access: request.access,
                        plan: request.plan,
                    };
                    if let Err(err) = ws.set_thread_config(thread_id, &config) {
                        tracing::warn!(thread = %thread_id, error = %err, "run-config backfill failed");
                    }
                }
                let other_provider = sessions.live_harness(thread_id).is_some_and(|live| live != harness);
                let sent_before_turn = sessions
                    .turn_started_ms(thread_id)
                    .is_some_and(|started| entry.issued_at < started)
                    && self.live_turn_sent_earlier(handle, entry, message_id);
                if other_provider
                    || sent_before_turn
                    || sessions.transport_restart_blocked_by_busy(thread_id, harness, &request)
                    || sessions.defers_to_turn_end(thread_id, Some((harness, &request)))
                {
                    self.hold_until_turn_end(
                        handle,
                        message_id,
                        &request.prompt,
                        entry.issued_at,
                        false,
                        Some(&request),
                    )?;
                    return Ok((
                        SessionCommandStatus::Applied,
                        Some("held until the turn ends".into()),
                    ));
                }
                sessions.note_provider_switch(thread_id, harness, handle, Some(message_id));
                if let Err(err) = handle.write_user_message(
                    message_id,
                    &request.prompt,
                    entry.issued_at.min(now_ms()),
                ) {
                    tracing::warn!(thread = %thread_id, error = %err, "canonical user-message write failed");
                }
                self.dispatch_with_source_context(
                    sessions,
                    thread_id,
                    harness,
                    request,
                    Some(message_id.clone()),
                )
                .await?;
                handle.queue_paused.store(false, Ordering::Release);
                Ok((SessionCommandStatus::Applied, None))
            }
            SessionCommandPayload::Steer { prompt, message_id } => {
                self.deliver_prompt(
                    sessions,
                    handle,
                    prompt,
                    message_id.clone(),
                    entry.issued_at,
                )
                .await
            }
            SessionCommandPayload::Interrupt {} => {
                self.await_earlier_prompts(sessions, handle, &entry.id)
                    .await;
                *lock(&handle.stopped_by) = Some(entry.id.clone());
                if let Ok(commands) = handle.doc.read_commands()
                    && let Some(at) = commands.iter().position(|c| c.id == entry.id)
                {
                    let earlier = commands[..at]
                        .iter()
                        .filter(|c| c.status == SessionCommandStatus::Pending)
                        .filter_map(|c| match &c.payload {
                            SessionCommandPayload::Run { message_id, .. } => {
                                Some(message_id.clone())
                            }
                            SessionCommandPayload::Steer { message_id, .. } => {
                                Some(message_id.clone().unwrap_or_else(|| c.id.clone()))
                            }
                            _ => None,
                        })
                        .collect();
                    sessions.cancel_sent_messages(&handle.thread_id, earlier);
                }
                self.interrupt_and_pause_queue(sessions, handle).await?;
                Ok((SessionCommandStatus::Applied, None))
            }
            SessionCommandPayload::RespondInput {
                request_id,
                answers,
            } => {
                if sessions.respond_input(thread_id, request_id, answers.clone())? {
                    return Ok((SessionCommandStatus::Applied, None));
                }
                let questions = handle.doc.read_entries_shared().ok().and_then(|entries| {
                    entries
                        .iter()
                        .rev()
                        .filter(|e| e.status != Some(MessageStatus::Streaming))
                        .find_map(|e| {
                            e.parts.iter().find_map(|p| match p {
                                MessagePart::Input {
                                    request_id: rid,
                                    questions,
                                    resolved: false,
                                    ..
                                } if rid == request_id => Some(questions.clone()),
                                _ => None,
                            })
                        })
                });
                let Some(questions) = questions else {
                    return Ok((
                        SessionCommandStatus::Rejected,
                        Some("no pending input request".into()),
                    ));
                };
                if answers.is_empty() {
                    handle.doc.resolve_input(request_id, answers)?;
                    return Ok((
                        SessionCommandStatus::Applied,
                        Some("closed unanswered".into()),
                    ));
                }
                let request = sessions
                    .last_request(thread_id)
                    .or_else(|| self.request_from_thread_row(thread_id, ""));
                let Some(mut request) = request else {
                    return Ok((
                        SessionCommandStatus::Rejected,
                        Some("no pending input request and no prior run config".into()),
                    ));
                };
                request.prompt = respond_input_prompt(&questions, answers);
                request.resume = None;
                request.attachments = Vec::new();
                if let Err(err) = handle.doc.resolve_input(request_id, answers) {
                    tracing::warn!(thread = %thread_id, request = %request_id, error = %err,
                        "orphaned input resolve failed");
                }
                let harness = self.harness_for_request(thread_id, &request);
                self.dispatch_with_source_context(sessions, thread_id, harness, request, None)
                    .await?;
                Ok((
                    SessionCommandStatus::Applied,
                    Some("answered as new turn".into()),
                ))
            }
        }
    }

    fn live_turn_sent_earlier(
        &self,
        handle: &Arc<ThreadDocHandle>,
        entry: &SessionCommandEntry,
        message_id: &str,
    ) -> bool {
        let Some(live) = handle.doc.read_entries_shared().ok().and_then(|entries| {
            entries
                .iter()
                .rev()
                .find(|e| e.role == MessageRole::User)
                .map(|e| e.id.clone())
        }) else {
            return false;
        };
        if live == message_id {
            return false;
        }
        handle.doc.read_commands().is_ok_and(|commands| {
            commands.iter().any(|c| {
                c.id != entry.id
                    && c.issued_at <= entry.issued_at
                    && matches!(&c.payload, SessionCommandPayload::Run { message_id, .. } if *message_id == live)
            })
        })
    }

    fn hold_until_turn_end(
        &self,
        handle: &Arc<ThreadDocHandle>,
        message_id: &str,
        prompt: &str,
        issued_at: i64,
        steer: bool,
        request: Option<&pacific_proto::RunRequest>,
    ) -> Result<(), EngineError> {
        let item = QueuedMessage {
            id: message_id.to_string(),
            text: prompt.to_string(),
            attachments: request.map(|r| r.attachments.clone()).unwrap_or_default(),
            hold_for_turn_end: false,
            issued_by: self.inner.config.device_id.clone(),
            issued_at: issued_at.min(now_ms()),
            edited_at: None,
            delivery_gate: None,
            config: None,
        };
        if handle.doc.read_queue()?.iter().any(|row| row.id == item.id) {
            return Ok(());
        }
        if let Some(request) = request {
            lock(&handle.held_sends).insert(item.id.clone(), request.clone());
        }
        if steer {
            handle
                .doc
                .insert_queued(handle.steer_slot(&item.id)?, &item)?;
        } else {
            handle.doc.push_queued(&item)?;
        }
        handle.queue_paused.store(false, Ordering::Release);
        handle.publish_queue();
        Ok(())
    }

    async fn deliver_prompt(
        &self,
        sessions: &SessionsEngine,
        handle: &Arc<ThreadDocHandle>,
        prompt: &str,
        message_id: Option<String>,
        issued_at: i64,
    ) -> Result<(SessionCommandStatus, Option<String>), EngineError> {
        let thread_id = &handle.thread_id;
        let prompt = self.resolve_prompt_attachments(prompt);
        let unsteerable_turn =
            sessions.turn_in_flight(thread_id) && !sessions.live_run_steerable(thread_id);
        if !prompt.trim().is_empty()
            && (unsteerable_turn || sessions.defers_to_turn_end(thread_id, None))
        {
            let id = message_id.unwrap_or_else(new_id);
            self.hold_until_turn_end(handle, &id, &prompt, issued_at, true, None)?;
            return Ok((
                SessionCommandStatus::Applied,
                Some("held until the turn ends".into()),
            ));
        }
        if !sessions.live_run_update_pending(thread_id)
            && let Some(message_id) = message_id.as_deref()
            && let Err(err) =
                handle.write_user_message(message_id, &prompt, issued_at.min(now_ms()))
        {
            tracing::warn!(thread = %thread_id, error = %err, "canonical user-message write failed");
        }
        match sessions
            .steer_now(thread_id, &prompt, Vec::new(), message_id.clone(), issued_at)
            .await?
        {
            SteerOutcome::Accepted => {
                handle.queue_paused.store(false, Ordering::Release);
                Ok((SessionCommandStatus::Applied, None))
            }
            SteerOutcome::NotSteerable => {
                if let Some(message_id) = message_id.as_deref() {
                    handle.write_user_message(message_id, &prompt, issued_at.min(now_ms()))?;
                }
                let request = sessions
                    .last_request(thread_id)
                    .or_else(|| self.request_from_thread_row(thread_id, &prompt));
                let Some(mut request) = request else {
                    return Ok((
                        SessionCommandStatus::Rejected,
                        Some("no live run and no prior run config".into()),
                    ));
                };
                request.prompt = prompt;
                request.resume = None;
                request.attachments = Vec::new();
                let harness = self.harness_for_request(thread_id, &request);
                self.dispatch_with_source_context(sessions, thread_id, harness, request, message_id)
                    .await?;
                handle.queue_paused.store(false, Ordering::Release);
                Ok((
                    SessionCommandStatus::Applied,
                    Some("queued as new turn".into()),
                ))
            }
            SteerOutcome::DeferredByUpdate => {
                let id = message_id.unwrap_or_else(new_id);
                self.hold_until_turn_end(handle, &id, &prompt, issued_at, true, None)?;
                self.drain_queue(handle).await;
                Ok((
                    SessionCommandStatus::Applied,
                    Some("held until the agent update finishes".into()),
                ))
            }
        }
    }

    async fn capture_source_context(&self, cwd: &str) -> Option<ConversationSourceContext> {
        let repos = self.inner.repos.get()?;
        let path = Path::new(cwd);
        let (identity, branch, head_sha) = tokio::join!(
            repos.checkout_identity(path),
            repos.current_branch(path),
            repos.head_sha(path),
        );
        let identity = identity.ok()?;
        let branch = branch.ok()?;
        let head_sha = head_sha.ok().flatten();
        Some(ConversationSourceContext {
            checkout_id: identity.id,
            repo_root: identity.root.to_string_lossy().into_owned(),
            cwd: cwd.to_string(),
            branch,
            head_sha,
            observed_at: chrono::Utc::now(),
        })
    }

    pub(crate) async fn dispatch_with_source_context(
        &self,
        sessions: &SessionsEngine,
        thread_id: &str,
        harness: HarnessId,
        request: pacific_proto::RunRequest,
        message_id: Option<String>,
    ) -> Result<String, EngineError> {
        if self.workspace().is_some() {
            let host = self.clone();
            let thread_id = thread_id.to_owned();
            let cwd = request.cwd.clone();
            self.spawn_worker(async move {
                if let Some(workspace) = host.workspace()
                    && let Some(context) = host.capture_source_context(&cwd).await
                    && let Err(err) = workspace.set_thread_source_context(&thread_id, &context)
                {
                    tracing::warn!(thread = %thread_id, error = %err, "conversation source stamp failed");
                }
                tracing::debug!(target: "first_word", thread = %thread_id, "source context: stamped");
            });
        }
        sessions
            .dispatch(thread_id, harness, request, message_id)
            .await
    }

    async fn materialize_worktree(
        &self,
        thread_id: &str,
        spec: &pacific_proto::WorktreeSpec,
    ) -> Result<(String, Option<pacific_proto::Worktree>), EngineError> {
        if let Some(ws) = self.workspace()
            && let Ok(Some(thread)) = ws.thread(thread_id)
            && let Some(cwd) = thread.cwd
            && crate::workspace_host::linked_worktree_root(std::path::Path::new(&cwd)).is_some_and(
                |root| same_file::is_same_file(&root, &spec.repo_path).unwrap_or(false),
            )
        {
            tracing::info!(thread = %thread_id, cwd = %cwd, "worktree spec: reusing the thread's existing worktree");
            return Ok((cwd, None));
        }
        let repos = self
            .inner
            .repos
            .get()
            .ok_or_else(|| EngineError::Other("repos engine not wired".into()))?;
        let worktree = repos
            .create_worktree_on(std::path::Path::new(&spec.repo_path), &spec.base, spec.branch.as_deref())
            .await?;
        tracing::info!(
            thread = %thread_id,
            path = %worktree.path,
            branch = %worktree.branch,
            "worktree materialized for run"
        );
        Ok((worktree.path.clone(), Some(worktree)))
    }

    /// Moves a thread marked for its own worktree out of its parent's folder, before its first turn.
    pub(crate) async fn give_worktree_if_isolated(&self, thread_id: &str) -> Result<(), EngineError> {
        let Some(ws) = self.workspace() else { return Ok(()) };
        let Some(thread) = ws.thread(thread_id)? else { return Ok(()) };
        if thread.isolation != Some(pacific_proto::ThreadIsolation::Worktree) {
            return Ok(());
        }
        let parent = match thread.parent_thread_id.as_deref() {
            Some(parent) => ws.thread(parent)?,
            None => None,
        };
        let cwd = thread
            .cwd
            .ok_or_else(|| EngineError::Other("a worktree needs a Git project folder".into()))?;
        let in_worktree = crate::workspace_host::linked_worktree_root(std::path::Path::new(&cwd)).is_some();
        if in_worktree && parent.and_then(|p| p.cwd).is_none_or(|shared| shared != cwd) {
            return Ok(());
        }
        let base = match thread.stacked_on.as_deref() {
            Some(on) => ws.thread(on)?.and_then(|t| t.branch).unwrap_or_else(|| on.to_owned()),
            None => "HEAD".to_owned(),
        };
        let repos = self
            .inner
            .repos
            .get()
            .ok_or_else(|| EngineError::Other("repos engine not wired".into()))?;
        let worktree = repos.create_worktree_on(std::path::Path::new(&cwd), &base, None).await?;
        ws.set_thread_cwd(thread_id, &worktree.path)?;
        ws.set_thread_branch(thread_id, &worktree.branch)?;
        Ok(())
    }

    fn complete_worktree_setup_handoff(
        &self,
        command_id: &str,
        thread_id: &str,
        spec: &pacific_proto::WorktreeSpec,
        fresh_worktree: Option<&pacific_proto::Worktree>,
    ) {
        let Some((project_actions, terminals)) = self.inner.project_action_runtime.get() else {
            return;
        };
        let outcome = match (spec.space_id.as_deref(), fresh_worktree) {
            (Some(space_id), Some(worktree)) => self
                .resolve_and_launch_worktree_setup(
                    project_actions,
                    terminals,
                    space_id,
                    spec,
                    worktree,
                )
                .unwrap_or_else(|err| ProjectActionSetupHandoff {
                    setup_action: None,
                    setup_error: Some(err.to_string()),
                }),
            _ => ProjectActionSetupHandoff {
                setup_action: None,
                setup_error: None,
            },
        };
        if let Some(run) = &outcome.setup_action {
            let _ = terminals.associate_thread(&run.terminal.id, thread_id);
        }
        project_actions.complete_setup_handoff(command_id, thread_id, outcome);
    }

    fn resolve_and_launch_worktree_setup(
        &self,
        project_actions: &ProjectActionsStore,
        terminals: &Terminals,
        space_id: &str,
        spec: &pacific_proto::WorktreeSpec,
        worktree: &pacific_proto::Worktree,
    ) -> Result<ProjectActionSetupHandoff, EngineError> {
        let workspace = self
            .workspace()
            .ok_or_else(|| EngineError::Other("workspace host not wired".into()))?;
        let space = workspace
            .space(space_id)?
            .ok_or_else(|| EngineError::Other("Project not found".into()))?;
        if space.device_id != self.inner.config.device_id {
            return Err(EngineError::Other(
                "Project belongs to another device".into(),
            ));
        }
        let project_root = std::fs::canonicalize(&space.path)?;
        let requested_root = std::fs::canonicalize(&spec.repo_path)?;
        if project_root != requested_root {
            return Err(EngineError::Other(
                "Project path does not match worktree repository".into(),
            ));
        }
        let setup_action = project_actions
            .setup_action(space_id, std::path::Path::new(&space.path))?
            .map(|action| {
                launch_project_setup_action(
                    terminals,
                    &action,
                    &project_root,
                    std::path::Path::new(&worktree.path),
                    120,
                    32,
                )
            })
            .transpose()?;
        Ok(ProjectActionSetupHandoff {
            setup_action,
            setup_error: None,
        })
    }

    pub(crate) fn request_from_thread_row(
        &self,
        thread_id: &str,
        prompt: &str,
    ) -> Option<pacific_proto::RunRequest> {
        let workspace = self.workspace()?;
        let thread = match workspace.thread(thread_id) {
            Ok(thread) => thread?,
            Err(err) => {
                tracing::warn!(thread = %thread_id, error = %err, "workspace thread read failed");
                return None;
            }
        };
        let config = thread.config;
        Some(pacific_proto::RunRequest {
            mcp: None,
            prompt: prompt.to_string(),
            harness: config.as_ref().map(|c| c.harness),
            model: config.as_ref().and_then(|c| c.model.clone()),
            reasoning: config.as_ref().and_then(|c| c.reasoning),
            model_options: config
                .as_ref()
                .map(|c| c.model_options.clone())
                .unwrap_or_default(),
            cwd: thread.cwd.unwrap_or_default(),
            sandbox: config
                .as_ref()
                .map(|c| c.sandbox)
                .unwrap_or(pacific_proto::SandboxLevel::WorkspaceWrite),
            auto_approve: false,
            access: config.as_ref().map(|c| c.access).unwrap_or_default(),
            plan: config.as_ref().is_some_and(|c| c.plan),
            code_mode: false,
            pacific_mcp_only: false,
            attachments: Vec::new(),
            resume: None,
            worktree: None,
            env: Default::default(),
            extra_mcp: Vec::new(),
            system_instructions: None,
            disable_native_subagents: false,
        })
    }

    fn save_snapshot(&self, handle: &ThreadDocHandle) {
        self.persist(handle, false);
    }

    fn save_snapshot_compacted(&self, handle: &ThreadDocHandle) {
        self.persist(handle, true);
    }

    fn persist(&self, handle: &ThreadDocHandle, compact: bool) {
        if handle.retired.load(Ordering::Relaxed) {
            let thin_on_disk = matches!(
                self.inner.store.snapshot_epoch(&handle.thread_id),
                Ok(epoch) if epoch >= crate::thread2_host::THREAD2_DOC_EPOCH
            );
            if thin_on_disk {
                return;
            }
        }
        if let Some(persistence) = &handle.persistence {
            if compact {
                persistence.compact_sync();
            } else {
                persistence.flush_sync();
            }
            return;
        }
        match handle.doc.export_snapshot() {
            Ok(bytes) => {
                handle.snapshot_bytes.store(bytes.len(), Ordering::Relaxed);
                if let Err(err) = self.inner.store.save_snapshot(&handle.thread_id, &bytes) {
                    tracing::warn!(thread = %handle.thread_id, error = %err, "snapshot save failed");
                }
            }
            Err(err) => {
                tracing::warn!(thread = %handle.thread_id, error = %err, "snapshot export failed");
            }
        }
    }

    pub(crate) fn persist_fork(&self, handle: &ThreadDocHandle) -> Result<(), EngineError> {
        let bytes = handle.doc.export_snapshot()?;
        self.inner.store.save_snapshot(&handle.thread_id, &bytes)?;
        handle.snapshot_bytes.store(bytes.len(), Ordering::Relaxed);
        Ok(())
    }

    pub fn checkpoint_store(&self) -> bool {
        self.inner.store.flush_for_sleep()
    }

    pub fn store(&self) -> &Arc<DocsStore> {
        &self.inner.store
    }

    pub fn prepare_for_version_change(&self) {
        self.inner.store.stop_snapshot_deltas();
        self.flush_all();
        self.checkpoint_store();
    }

    pub fn flush_all(&self) {
        let handles: Vec<_> = lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            self.save_snapshot_compacted(&handle);
        }
    }

    pub fn disconnect_edge(&self) {
        self.inner.edge_disconnected.store(true, Ordering::Release);
        let handles: Vec<_> = lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            lock(&handle.sync_cancel).cancel();
            lock(&handle.thread2).take();
            handle.sync_started.store(false, Ordering::Release);
            handle.sync_requested.store(true, Ordering::Release);
        }
    }

    pub fn reconnect_edge(&self) {
        self.inner.edge_disconnected.store(false, Ordering::Release);
        if self.inner.config.edge.is_none() {
            return;
        }
        let handles: Vec<_> = lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            if !handle.sync_started.load(Ordering::Acquire) {
                handle.sync_requested.store(true, Ordering::Release);
                handle.sync_last_started.store(0, Ordering::Release);
                let _ = handle.sync_wait_since.compare_exchange(
                    0,
                    now_ms(),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
        self.inner.sync_kick.notify_one();
        self.inner.remote_wake_kick.notify_one();
    }
}

fn threshold_checkpoint_due(row_bytes: u64, row_count: u64, snapshot_bytes: u64) -> bool {
    const BASE_ROW_BYTES: u64 = 512 * 1024;
    const BASE_ROWS: u64 = 200;
    const MAX_ROW_BYTES: u64 = 2 * 1024 * 1024;
    const MAX_ROWS: u64 = 2_000;
    let byte_bound = (snapshot_bytes / 16).clamp(BASE_ROW_BYTES, MAX_ROW_BYTES);
    let row_bound = (snapshot_bytes / (64 * 1024)).clamp(BASE_ROWS, MAX_ROWS);
    row_bytes > byte_bound || row_count > row_bound
}

#[cfg(test)]
mod threshold_checkpoint_tests {
    use super::threshold_checkpoint_due as due;
    const MB: u64 = 1024 * 1024;

    #[test]
    fn small_threads_keep_the_original_bound() {
        for snapshot in [0, 100 * 1024, 4 * MB, 8 * MB] {
            assert!(!due(512 * 1024, 200, snapshot));
            assert!(due(512 * 1024 + 1, 0, snapshot));
            assert!(due(0, 201, snapshot));
        }
    }

    #[test]
    fn a_big_thread_waits_for_rows_worth_its_upload() {
        let whale = 47 * MB;
        assert!(!due(100 * 1024, 201, whale));
        assert!(!due(2 * MB, 752, whale));
        assert!(due(0, 753, whale));
        assert!(due(2 * MB + 1, 0, whale));
    }

    #[test]
    fn bounds_never_pass_the_rooms_alert_line() {
        assert!(due(2 * MB + 1, 0, 4096 * MB));
        assert!(due(0, 2_001, 4096 * MB));
        assert!(!due(2 * MB, 2_000, 4096 * MB));
    }
}

pub fn respond_input_prompt(
    questions: &[UserInputQuestion],
    answers: &[UserInputAnswer],
) -> String {
    let mut lines = vec!["Answering your earlier question:".to_string()];
    for answer in answers {
        let picked = answer.labels.join(", ");
        let question = questions
            .iter()
            .find(|q| q.id == answer.question_id)
            .map(|q| q.question.trim())
            .filter(|q| !q.is_empty());
        match question {
            Some(question) => lines.push(format!("{question} — {picked}")),
            None => lines.push(picked),
        }
    }
    lines.join("\n")
}

fn encode_part_segment(part_id: &str) -> String {
    let mut out = String::with_capacity(part_id.len());
    for byte in part_id.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod transfer_progress_tests {
    use super::{DocHost, DocHostConfig, TransferProgressGuard};
    use std::sync::Arc;

    fn host() -> (tempfile::TempDir, DocHost) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(pacific_sync::DocsStore::open(dir.path()).expect("store opens"));
        let host = DocHost::new(
            store,
            DocHostConfig {
                device_id: "dev-test".into(),
                default_harness: pacific_proto::HarnessId::Mock,
                edge: None,
            },
        );
        (dir, host)
    }

    #[tokio::test]
    async fn a_commit_in_a_watched_whale_costs_what_it_changed() {
        let (_dir, host) = host();
        let source = pacific_doc::SessionDoc::init("watched-whale").unwrap();
        for i in 0..3000 {
            source
                .push_message(&pacific_doc::SessionMessageEntry {
                    id: format!("row-{i}"),
                    role: pacific_doc::MessageRole::User,
                    parts: vec![pacific_doc::MessagePart::Text {
                        id: "text".into(),
                        text: "x".repeat(2048),
                    }],
                    created_at: i,
                    device_id: "remote".into(),
                    status: None,
                    continuation_of: None,
                    duration_ms: None,
                    reactions: Vec::new(),
                })
                .unwrap();
        }
        host.inner
            .store
            .save_snapshot_with_cursor("watched-whale", &source.export_snapshot().unwrap(), 0, 2)
            .unwrap();
        drop(source);
        let handle = host.open("watched-whale").unwrap();
        let start = std::time::Instant::now();
        let rx = handle.watch_messages();
        let attach = start.elapsed();
        assert_eq!(rx.borrow().entries.len(), 3000);

        let mut writer = pacific_doc::SegmentWriter::begin(handle.doc(), "reply", "dev-test", 1).unwrap();
        let mut commits = std::time::Duration::ZERO;
        for n in 1..=5 {
            let words = "streamed ".repeat(n);
            writer
                .sync(&[pacific_doc::MessagePart::Text { id: "t".into(), text: words.clone() }])
                .unwrap();
            let start = std::time::Instant::now();
            handle.publish_messages_if_watched();
            commits += start.elapsed();
            let published = rx.borrow().entries.clone();
            assert_eq!(published.len(), 3001);
            assert_eq!(
                published.last().unwrap().parts,
                vec![pacific_doc::MessagePart::Text { id: "t".into(), text: words }],
            );
        }
        let commit = commits / 5;
        eprintln!("watched whale: attach {attach:?}, a commit {commit:?}");
        assert!(
            commit * 5 < attach,
            "a commit ({commit:?}) should cost far less than reading the whole thread ({attach:?})"
        );
        let published: Vec<_> = rx.borrow().entries.iter().map(|e| (**e).clone()).collect();
        assert_eq!(handle.doc().read_entries_whole().unwrap(), published);
    }

    #[tokio::test]
    async fn waiting_messages_in_a_whale_cost_what_waits() {
        let (_dir, host) = host();
        let source = pacific_doc::SessionDoc::init("waiting-whale").unwrap();
        for i in 0..3000 {
            source
                .push_message(&pacific_doc::SessionMessageEntry {
                    id: format!("row-{i}"),
                    role: pacific_doc::MessageRole::User,
                    parts: vec![pacific_doc::MessagePart::Text {
                        id: "text".into(),
                        text: "x".repeat(2048),
                    }],
                    created_at: i,
                    device_id: "remote".into(),
                    status: None,
                    continuation_of: None,
                    duration_ms: None,
                    reactions: Vec::new(),
                })
                .unwrap();
        }
        host.inner
            .store
            .save_snapshot_with_cursor("waiting-whale", &source.export_snapshot().unwrap(), 0, 2)
            .unwrap();
        drop(source);
        let handle = host.open("waiting-whale").unwrap();
        let start = std::time::Instant::now();
        let whole = handle.doc().read_entries_whole().unwrap();
        let read = start.elapsed();
        assert_eq!(whole.len(), 3000);
        assert!(host.waiting_messages("waiting-whale").unwrap().is_empty());
        let start = std::time::Instant::now();
        for _ in 0..5 {
            assert!(host.waiting_messages("waiting-whale").unwrap().is_empty());
        }
        let each = start.elapsed() / 5;
        eprintln!("waiting whale: whole read {read:?}, waiting_messages {each:?}");
        assert!(each * 5 < read, "waiting_messages ({each:?}) should cost far less than a whole read ({read:?})");
    }

    #[tokio::test]
    async fn whale_snapshot_opens_and_reopens_without_network() {
        let (_dir, host) = host();
        let source = pacific_doc::SessionDoc::init("persisted-whale").unwrap();
        for i in 0..2000 {
            source
                .push_message(&pacific_doc::SessionMessageEntry {
                    id: format!("row-{i}"),
                    role: pacific_doc::MessageRole::User,
                    parts: vec![pacific_doc::MessagePart::Text {
                        id: "text".into(),
                        text: "x".repeat(2048),
                    }],
                    created_at: i,
                    device_id: "remote".into(),
                    status: None,
                    continuation_of: None,
                    duration_ms: None,
                    reactions: Vec::new(),
                })
                .unwrap();
        }
        host.inner
            .store
            .save_snapshot_with_cursor("persisted-whale", &source.export_snapshot().unwrap(), 0, 2)
            .unwrap();
        drop(source);
        let start = std::time::Instant::now();
        let handle = host.open("persisted-whale").unwrap();
        let rx = handle.watch_messages();
        assert_eq!(rx.borrow().entries.len(), 2000);
        eprintln!("offline whale cold open: {:?}", start.elapsed());
        drop(rx);
        handle.publish_messages_if_watched();
        let start = std::time::Instant::now();
        assert_eq!(handle.watch_messages().borrow().entries.len(), 2000);
        eprintln!("offline whale rebuilt mirror: {:?}", start.elapsed());
    }

    #[tokio::test]
    async fn transcript_attach_and_unwatched_clear_share_a_critical_section() {
        let (_dir, host) = host();
        let handle = host.open("cached").unwrap();
        handle
            .write_user_message("row", "locally persisted transcript", 0)
            .unwrap();
        let rx = handle.watch_messages();
        assert_eq!(rx.borrow().entries.len(), 1);
        drop(rx);

        let guard = super::lock(&handle.transcript_import);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker_handle = handle.clone();
        let worker = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            worker_handle.publish_messages_if_watched();
            done_tx.send(()).unwrap();
        });
        started_rx.recv().unwrap();
        let result = done_rx.recv_timeout(std::time::Duration::from_millis(100));
        let rx = handle.messages_tx.subscribe();
        drop(guard);
        worker.join().unwrap();
        assert!(
            matches!(result, Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
            "unwatched clear escaped attach's critical section"
        );
        assert_eq!(rx.borrow().entries.len(), 1, "no empty reset after attach");
        drop(rx);
        handle.publish_messages_if_watched();
        assert!(handle.messages_tx.borrow().entries.is_empty());
        assert_eq!(
            handle.watch_messages().borrow().entries.len(),
            1,
            "offline reopen rebuilds from local content"
        );
    }

    #[test]
    fn set_upserts_by_upload_id_and_clear_retires_only_its_entry() {
        let (_dir, host) = host();
        let rx = host.watch_transfers();
        assert!(rx.borrow().is_empty());

        host.transfer_progress_set("u1", "a.png", 0, 1_000);
        host.transfer_progress_set("u2", "b.png", 0, 400);
        host.transfer_progress_set("u1", "a.png", 300, 1_000);
        let snapshot = rx.borrow().clone();
        assert_eq!(snapshot.len(), 2, "upsert must not duplicate u1");
        let u1 = snapshot.iter().find(|t| t.upload_id == "u1").unwrap();
        assert_eq!((u1.done, u1.total), (300, 1_000));

        host.transfer_progress_clear("u1");
        let snapshot = rx.borrow().clone();
        assert_eq!(snapshot.len(), 1, "u2 must survive u1's retirement");
        assert_eq!(snapshot[0].upload_id, "u2");
    }

    #[test]
    fn guard_retires_the_entry_on_every_exit_path() {
        let (_dir, host) = host();
        let rx = host.watch_transfers();
        host.transfer_progress_set("u1", "a.png", 0, 9);
        {
            let _guard = TransferProgressGuard {
                host: &host,
                upload_id: "u1",
            };
            assert_eq!(rx.borrow().len(), 1);
        }
        assert!(
            rx.borrow().is_empty(),
            "a failed attempt must not leave a phantom ring behind"
        );
    }

    #[test]
    fn late_subscriber_sees_current_set_first() {
        let (_dir, host) = host();
        host.transfer_progress_set("u1", "a.png", 750, 1_000);
        let rx = host.watch_transfers();
        assert_eq!(rx.borrow().len(), 1);
        assert_eq!(rx.borrow()[0].done, 750);
    }
}

#[cfg(test)]
mod source_context_tests {
    use super::{DocHost, DocHostConfig};
    use std::process::Command;
    use std::sync::Arc;

    fn git(repo: &std::path::Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(repo)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} failed");
    }

    #[tokio::test]
    async fn capture_source_context_reads_the_dispatch_checkout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-b", "feature/captured"]);
        git(&repo, &["config", "user.name", "Pacific Test"]);
        git(&repo, &["config", "user.email", "pacific@example.com"]);
        std::fs::write(repo.join("README.md"), "capture\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-m", "capture"]);

        let store =
            Arc::new(pacific_sync::DocsStore::open(dir.path().join("docs")).expect("store opens"));
        let host = DocHost::new(
            store,
            DocHostConfig {
                device_id: "device-a".into(),
                default_harness: pacific_proto::HarnessId::Mock,
                edge: None,
            },
        );
        host.set_repos(crate::repos::Repos::new(
            &dir.path().join("data"),
            "device-a",
        ));

        let context = host
            .capture_source_context(repo.to_str().unwrap())
            .await
            .expect("source context");
        assert_eq!(context.branch, "feature/captured");
        assert_eq!(context.cwd, repo.to_string_lossy());
        assert_eq!(
            context.repo_root,
            repo.canonicalize().unwrap().to_string_lossy()
        );
        assert!(context.head_sha.is_some());
        assert!(!context.checkout_id.is_empty());
    }
}

#[cfg(test)]
mod degrade_grace_tests {
    use super::{DEGRADE_GRACE, DegradeGrace, GraceKey};
    use std::time::{Duration, Instant};

    #[test]
    fn blips_shorter_than_the_grace_never_report() {
        let mut g = DegradeGrace::default();
        let t0 = Instant::now();
        assert!(!g.degraded(GraceKey::Thread("c1"), true, t0));
        assert!(!g.degraded(GraceKey::Thread("c1"), true, t0 + Duration::from_millis(300)));
        assert!(!g.degraded(GraceKey::Thread("c1"), false, t0 + Duration::from_millis(600)));
        assert!(!g.degraded(GraceKey::Thread("c1"), true, t0 + Duration::from_secs(10)));
    }

    #[test]
    fn persistent_degradation_reports_after_the_grace_and_clears_instantly() {
        let mut g = DegradeGrace::default();
        let t0 = Instant::now();
        assert!(!g.degraded(GraceKey::Registry, true, t0));
        assert!(!g.degraded(GraceKey::Registry, true, t0 + DEGRADE_GRACE / 2));
        assert!(g.degraded(GraceKey::Registry, true, t0 + DEGRADE_GRACE));
        assert!(g.degraded(GraceKey::Registry, true, t0 + DEGRADE_GRACE * 3));
        assert!(!g.degraded(GraceKey::Registry, false, t0 + DEGRADE_GRACE * 4));
    }

    #[test]
    fn sources_are_independent_and_closed_threads_are_dropped() {
        let mut g = DegradeGrace::default();
        let t0 = Instant::now();
        assert!(!g.degraded(GraceKey::Thread("gone"), true, t0));
        assert!(!g.degraded(GraceKey::OsPath, true, t0));
        g.retain_threads(|id| id != "gone");
        assert!(g.threads.is_empty());
        assert!(g.degraded(GraceKey::OsPath, true, t0 + DEGRADE_GRACE));
    }

    #[tokio::test]
    async fn dormant_thread_clears_old_degradation_before_reconnection() {
        use super::{DocHost, DocHostConfig, EdgeConfig, lock};
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use pacific_proto::{ThreadSyncState, HarnessId};

        let dir = tempfile::tempdir().unwrap();
        let host = DocHost::new(
            Arc::new(pacific_sync::DocsStore::open(dir.path()).unwrap()),
            DocHostConfig {
                device_id: "local".into(),
                default_harness: HarnessId::Mock,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        let handle = host.open_local("dormant").unwrap();
        lock(&host.inner.connectivity_grace)
            .threads
            .insert("dormant".into(), Instant::now() - DEGRADE_GRACE * 2);

        let dormant = host.compute_connectivity();
        assert_eq!(dormant.threads[0].sync_state, ThreadSyncState::Local);
        assert!(dormant.threads[0].connected);
        assert!(!dormant.threads[0].delivery_live);
        assert!(
            !lock(&host.inner.connectivity_grace)
                .threads
                .contains_key("dormant")
        );

        handle.sync_requested.store(true, Ordering::Release);
        let waking = host.compute_connectivity();
        assert_eq!(waking.threads[0].sync_state, ThreadSyncState::Waiting);
        assert!(waking.threads[0].connected);
        assert!(!waking.threads[0].delivery_live);

        lock(&host.inner.connectivity_grace)
            .threads
            .insert("dormant".into(), Instant::now() - DEGRADE_GRACE);
        assert!(!host.compute_connectivity().threads[0].connected);

        handle.sync_started.store(true, Ordering::Release);
        handle.sync_requested.store(false, Ordering::Release);
        let active = host.compute_connectivity();
        assert_eq!(active.threads[0].sync_state, ThreadSyncState::Connecting);
        assert!(!active.threads[0].connected);
        assert!(!active.threads[0].delivery_live);
        host.shutdown_workers().await;
    }
}

#[cfg(test)]
mod part_segment_tests {
    use super::encode_part_segment;

    #[test]
    fn hash_and_colon_are_escaped_unreserved_pass_through() {
        assert_eq!(encode_part_segment("m1#c1"), "m1%23c1");
        assert_eq!(encode_part_segment("tool:call_9"), "tool%3Acall_9");
        assert_eq!(encode_part_segment("plain-id_0.diff~"), "plain-id_0.diff~");
    }
}

#[cfg(test)]
mod queued_message_prompt_tests {
    use super::{ATTACHMENT_ONLY_PROMPT, ATTACHMENT_PROMPT_HEADER, queued_message_prompt};

    #[test]
    fn dispatch_adds_the_attachment_transport_to_visible_queue_text() {
        let paths = vec!["/tmp/image.png".to_string()];
        assert_eq!(
            queued_message_prompt("inspect this", &paths),
            format!("inspect this\n\n{ATTACHMENT_PROMPT_HEADER}\n- /tmp/image.png")
        );
    }

    #[test]
    fn legacy_expanded_rows_are_not_expanded_twice() {
        let paths = vec!["/tmp/image.png".to_string()];
        let legacy = format!("inspect this\n\n{ATTACHMENT_PROMPT_HEADER}\n- /tmp/image.png");
        assert_eq!(queued_message_prompt(&legacy, &paths), legacy);
    }

    #[test]
    fn attachment_only_rows_get_a_non_empty_prompt_body() {
        let paths = vec!["/tmp/image.png".to_string()];
        assert_eq!(
            queued_message_prompt("", &paths),
            format!("{ATTACHMENT_ONLY_PROMPT}\n\n{ATTACHMENT_PROMPT_HEADER}\n- /tmp/image.png")
        );
    }
}

const ROLLED_BACK_NOTE: &str =
    "The Cloud machine stopped during this turn and lost its place. Send a message to continue.";

async fn thread_task(host: DocHost, weak: Weak<ThreadDocHandle>, mut changed_rx: watch::Receiver<u64>) {
    let control_host = host.clone();
    let control_weak = weak.clone();
    let mut control_changes = changed_rx.clone();
    host.spawn_worker(async move {
        loop {
            let Some(handle) = control_weak.upgrade() else {
                break;
            };
            control_host.drain_command_kind(&handle, true).await;
            drop(handle);
            if control_changes.changed().await.is_err() {
                break;
            }
        }
    });
    if crate::runner::session().is_some() {
        let settling = host.clone();
        let settling_weak = weak.clone();
        host.spawn_worker(async move { settling.settle_rolled_back_turn(settling_weak).await });
    }
    {
        let Some(handle) = weak.upgrade() else { return };
        host.drain_commands(&handle).await;
        host.drain_queue(&handle).await;
    }
    let mut save_deadline: Option<tokio::time::Instant> = None;
    loop {
        let sleep_until = save_deadline.unwrap_or_else(tokio::time::Instant::now);
        tokio::select! {
            changed = changed_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let Some(handle) = weak.upgrade() else { break };
                let publishing = handle.clone();
                let published = tokio::task::spawn_blocking(move || {
                    publishing.publish_messages_if_watched();
                    publishing.publish_queue();
                });
                host.drain_commands(&handle).await;
                host.drain_queue(&handle).await;
                let _ = published.await;
                if save_deadline.is_none() {
                    save_deadline = Some(
                        tokio::time::Instant::now()
                            + std::time::Duration::from_millis(SNAPSHOT_DEBOUNCE_MS),
                    );
                }
            }
            _ = tokio::time::sleep_until(sleep_until), if save_deadline.is_some() => {
                save_deadline = None;
                let Some(handle) = weak.upgrade() else { break };
                if handle.persistence.is_none() { host.save_snapshot(&handle); }
                host.thread2_maintenance(&handle).await;
                host.evict_over_budget();
            }
        }
    }
}

#[cfg(test)]
mod publication_eviction_tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_clean_stop_leaves_zero_snapshot_deltas() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: None,
            },
        );
        let ids = ["one", "two", "three"];
        let handles: Vec<_> = ids.iter().map(|id| host.open_local(id).unwrap()).collect();
        let edit = |round: usize| {
            for handle in &handles {
                let text = handle.doc.doc().get_text("body");
                text.insert(text.len_unicode(), &format!("round {round} ")).unwrap();
                handle.doc.doc().commit();
                handle.persistence.as_ref().unwrap().flush_sync();
            }
        };
        let deltas = || ids.iter().map(|id| store.snapshot_delta_stats(id).unwrap().0).sum::<u64>();
        for round in 0..3 {
            edit(round);
        }
        assert!(deltas() > 0, "the fixture made no deltas");
        host.flush_all();
        assert_eq!(deltas(), 0, "a clean stop left deltas behind");
        for handle in &handles {
            let (bytes, _, _) = store.load_snapshot_with_cursor(&handle.thread_id).unwrap().unwrap();
            let loaded = loro::LoroDoc::new();
            loaded.import(&bytes).unwrap();
            assert_eq!(loaded.get_deep_value(), handle.doc.doc().get_deep_value());
        }
        edit(3);
        assert!(deltas() > 0, "deltas resume after a clean stop that didn't end the process");
        host.prepare_for_version_change();
        assert_eq!(deltas(), 0, "a restart into another version left deltas behind");
        edit(4);
        edit(5);
        assert_eq!(deltas(), 0);
        drop(handles);
        host.shutdown_workers().await;
    }

    #[tokio::test]
    async fn wakeup_handoff_waits_for_snapshot_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store,
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: None,
            },
        );
        let handle = host.open_local("receipt").unwrap();
        let db = rusqlite::Connection::open(dir.path().join("docs.sqlite3")).unwrap();
        db.execute_batch("CREATE TRIGGER no_snapshot BEFORE INSERT ON snapshots BEGIN SELECT RAISE(FAIL,'disk unavailable'); END;").unwrap();
        handle
            .doc
            .doc()
            .get_text("body")
            .insert(0, "received before crash")
            .unwrap();
        handle.doc.doc().commit();
        assert!(
            !host.wakeup_is_durable(&handle),
            "cannot retire receipt while snapshot is only in memory"
        );
        tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
        assert!(!host.wakeup_is_durable(&handle));
        db.execute_batch("DROP TRIGGER no_snapshot;").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !host.wakeup_is_durable(&handle) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("receipt retires once the snapshot is on disk");
        host.shutdown_workers().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_wake_check_never_saves_on_the_schedulers_thread() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store,
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: None,
            },
        );
        let handle = host.open_local("streaming").unwrap();
        let persistence = handle.persistence.clone().expect("chat2 persister");
        let text = handle.doc.doc().get_text("body");
        text.insert(0, "streamed after catch-up").unwrap();
        handle.doc.doc().commit();
        let before = persistence.saves();
        for _ in 0..3 {
            let _ = host.wakeup_is_durable(&handle);
            assert_eq!(persistence.saves(), before, "the check saved on the caller's thread");
        }
        text.insert(text.len_unicode(), " more").unwrap();
        handle.doc.doc().commit();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !host.wakeup_is_durable(&handle) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a streaming thread's wake still retires");
        assert!(persistence.saves() - before <= 2);
        host.shutdown_workers().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_disk_writes_pin_edits_and_resume_admission_after_recovery() {
        let _budget_guard = SYNC_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        let handle = host.open_local("failed").unwrap();
        let db = rusqlite::Connection::open(dir.path().join("docs.sqlite3")).unwrap();
        db.execute_batch("CREATE TRIGGER injected_disk_failure BEFORE INSERT ON chat_outbox WHEN NEW.doc_id='failed' BEGIN SELECT RAISE(FAIL,'injected disk failure'); END;").unwrap();
        handle
            .doc
            .doc()
            .get_text("body")
            .insert(0, "must survive a failed write")
            .unwrap();
        handle.doc.doc().commit();
        let other = host.open("waiting-for-storage").unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        assert_eq!(
            host.thread_sync_state("failed"),
            pacific_proto::ThreadSyncState::StorageError
        );
        assert!(!other.sync_started.load(Ordering::Acquire));
        assert!(host.pinned(&handle));
        db.execute_batch("DROP TRIGGER injected_disk_failure;")
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while handle.publication_failed.load(Ordering::Acquire)
                || !other.sync_started.load(Ordering::Acquire)
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert!(lock(&handle.thread2_pending_local).is_empty());
        host.shutdown_workers().await;
        let reopened = DocHost::new(
            store,
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: None,
            },
        );
        assert_eq!(
            reopened
                .open_local("failed")
                .unwrap()
                .doc
                .doc()
                .get_text("body")
                .to_string(),
            "must survive a failed write"
        );
        reopened.shutdown_workers().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_checkpoint_obligation_write_is_retried_into_rejected_outbox() {
        let _budget_guard = SYNC_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        let handle = host.open_local("failed-big").unwrap();
        let ordinary_before = store
            .pending_non_rejected_thread_updates("failed-big")
            .unwrap()
            .len();
        let db = rusqlite::Connection::open(dir.path().join("docs.sqlite3")).unwrap();
        db.execute_batch("CREATE TRIGGER injected_checkpoint_failure BEFORE INSERT ON chat_outbox WHEN NEW.doc_id='failed-big' BEGIN SELECT RAISE(FAIL,'injected checkpoint failure'); END;").unwrap();

        let mut seed = 0x1234_5678_9abc_def0u64;
        let payload: String = (0..1_500_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (33 + (seed % 90) as u8) as char
            })
            .collect();
        handle
            .doc
            .doc()
            .get_map("large")
            .insert("value", payload)
            .unwrap();
        handle.doc.doc().commit();

        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(handle.publication_failed.load(Ordering::Acquire));
        assert!(
            lock(&handle.thread2_pending_local)
                .iter()
                .any(|entry| entry.kind == PendingLocalKind::Checkpoint),
            "failed checkpoint obligation must be retained for scheduler retry"
        );
        assert!(store.rejected_thread_updates("failed-big").unwrap().is_empty());

        db.execute_batch("DROP TRIGGER injected_checkpoint_failure;")
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while handle.publication_failed.load(Ordering::Acquire) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        assert!(lock(&handle.thread2_pending_local).is_empty());
        assert_eq!(
            store
                .pending_non_rejected_thread_updates("failed-big")
                .unwrap()
                .len(),
            ordinary_before,
            "checkpoint obligation must never be retried as an ordinary row"
        );
        assert_eq!(store.rejected_thread_updates("failed-big").unwrap().len(), 1);
        host.shutdown_workers().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_relay_import_checkpoint_obligation_is_retried_by_scheduler() {
        let _budget_guard = SYNC_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        let handle = host.open_local("failed-relay").unwrap();
        let ordinary_before = store
            .pending_non_rejected_thread_updates("failed-relay")
            .unwrap()
            .len();
        let db = rusqlite::Connection::open(dir.path().join("docs.sqlite3")).unwrap();
        db.execute_batch("CREATE TRIGGER injected_relay_checkpoint_failure BEFORE INSERT ON chat_outbox WHEN NEW.doc_id='failed-relay' BEGIN SELECT RAISE(FAIL,'injected relay checkpoint failure'); END;").unwrap();

        let source = loro::LoroDoc::new();
        source.get_map("large").insert("value", "payload").unwrap();
        source.commit();
        let blob = source.export(loro::ExportMode::all_updates()).unwrap();
        handle.enqueue_checkpoint_obligation(&store, blob);

        assert!(handle.publication_failed.load(Ordering::Acquire));
        assert!(
            lock(&handle.thread2_pending_local)
                .iter()
                .any(|entry| entry.kind == PendingLocalKind::Checkpoint)
        );
        assert!(store.rejected_thread_updates("failed-relay").unwrap().is_empty());

        db.execute_batch("DROP TRIGGER injected_relay_checkpoint_failure;")
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while handle.publication_failed.load(Ordering::Acquire) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        assert!(lock(&handle.thread2_pending_local).is_empty());
        assert_eq!(
            store
                .pending_non_rejected_thread_updates("failed-relay")
                .unwrap()
                .len(),
            ordinary_before
        );
        assert_eq!(
            store.rejected_thread_updates("failed-relay").unwrap().len(),
            1
        );
        host.shutdown_workers().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn multi_chunk_local_commit_persists_all_chunks_atomically_and_retries_complete_batch() {
        let _budget_guard = SYNC_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        let handle = host.open_local("atomic-split").unwrap();
        let baseline = store
            .pending_non_rejected_thread_updates("atomic-split")
            .unwrap()
            .len();

        let db = rusqlite::Connection::open(dir.path().join("docs.sqlite3")).unwrap();
        db.execute_batch(&format!(
            "CREATE TRIGGER fail_second_chunk BEFORE INSERT ON chat_outbox \
             WHEN NEW.doc_id='atomic-split' \
             AND (SELECT COUNT(*) FROM chat_outbox WHERE doc_id='atomic-split') >= {} \
             BEGIN SELECT RAISE(FAIL,'fail second chunk'); END;",
            baseline + 1
        ))
        .unwrap();

        let make_blob = |mut seed: u64| -> String {
            (0..450_000)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (33 + (seed % 90) as u8) as char
                })
                .collect()
        };
        let first_val = make_blob(0x1111_2222_3333_4444);
        let second_val = make_blob(0x5555_6666_7777_8888);
        let third_val = make_blob(0x9999_aaaa_bbbb_cccc);
        let map = handle.doc.doc().get_map("parts");
        map.insert("a", first_val.as_str()).unwrap();
        map.insert("b", second_val.as_str()).unwrap();
        map.insert("c", third_val.as_str()).unwrap();
        handle.doc.doc().commit();

        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert!(handle.publication_failed.load(Ordering::Acquire));
        assert_eq!(
            store
                .pending_non_rejected_thread_updates("atomic-split")
                .unwrap()
                .len(),
            baseline,
            "failed multi-chunk commit must not leave a partial subset in chat_outbox"
        );
        assert!(
            lock(&handle.thread2_pending_local).len() >= 2,
            "all chunks of the failed commit must be retained for retry"
        );

        db.execute_batch("DROP TRIGGER fail_second_chunk;").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while handle.publication_failed.load(Ordering::Acquire) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        assert!(lock(&handle.thread2_pending_local).is_empty());
        let rows = store
            .pending_non_rejected_thread_updates("atomic-split")
            .unwrap();
        assert!(rows.len() >= baseline + 2);
        let restored = loro::LoroDoc::new();
        for (_, bytes) in rows {
            assert!(bytes.len() <= pacific_sync::thread_client::MAX_PUSH_BYTES);
            restored.import(&bytes).unwrap();
        }
        let restored_map = restored.get_map("parts");
        assert_eq!(
            restored_map
                .get("a")
                .unwrap()
                .into_value()
                .unwrap()
                .into_string()
                .unwrap()
                .as_ref(),
            first_val.as_str()
        );
        assert_eq!(
            restored_map
                .get("b")
                .unwrap()
                .into_value()
                .unwrap()
                .into_string()
                .unwrap()
                .as_ref(),
            second_val.as_str()
        );
        assert_eq!(
            restored_map
                .get("c")
                .unwrap()
                .into_value()
                .unwrap()
                .into_string()
                .unwrap()
                .as_ref(),
            third_val.as_str()
        );
        host.shutdown_workers().await;
    }

    #[tokio::test]
    async fn publication_failed_stays_set_while_pending_local_is_nonempty_under_frontier_retirement() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        let handle = host.open_local("flag-sync").unwrap();

        let cp_doc = loro::LoroDoc::new();
        cp_doc.get_text("t").insert(0, "covered-obligation").unwrap();
        cp_doc.commit();
        let cp_bytes = cp_doc.export(loro::ExportMode::all_updates()).unwrap();
        let cp_vv = cp_doc.oplog_vv();

        let db = rusqlite::Connection::open(dir.path().join("docs.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail_flag_sync BEFORE INSERT ON chat_outbox \
             WHEN NEW.doc_id='flag-sync' \
             BEGIN SELECT RAISE(FAIL, 'simulated disk error'); END;",
        )
        .unwrap();

        handle.enqueue_checkpoint_obligation(&store, cp_bytes);
        handle
            .doc
            .doc()
            .get_text("body")
            .insert(0, "failed local behind obligation")
            .unwrap();
        handle.doc.doc().commit();

        assert!(handle.publication_failed.load(Ordering::Acquire));
        assert_eq!(lock(&handle.thread2_pending_local).len(), 2);

        handle.retire_covered_rejections(&store, &cp_vv);
        assert!(
            handle.publication_failed.load(Ordering::Acquire),
            "retiring covered checkpoint must keep publication_failed set while failed local entry remains"
        );
        assert_eq!(lock(&handle.thread2_pending_local).len(), 1);

        db.execute_batch("DROP TRIGGER fail_flag_sync;").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while handle.publication_failed.load(Ordering::Acquire) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("remaining failed local entry should flush once SQLite recovers");
        assert!(lock(&handle.thread2_pending_local).is_empty());
        assert!(!store.pending_non_rejected_thread_updates("flag-sync").unwrap().is_empty());

        host.shutdown_workers().await;
    }

    #[tokio::test]
    async fn caller_and_watch_protect_the_open_to_attach_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let host = DocHost::new(
            Arc::new(DocsStore::open(dir.path()).unwrap()),
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: None,
            },
        );
        let held = host.open_local("held").unwrap();
        for i in 0..30 {
            host.open_local(&format!("other-{i}")).unwrap();
        }
        assert!(lock(&host.inner.handles).contains_key("held"));
        let watch = held.watch_messages();
        drop(held);
        for i in 30..60 {
            host.open_local(&format!("other-{i}")).unwrap();
        }
        assert!(lock(&host.inner.handles).contains_key("held"));
        drop(watch);
        host.open_local("overflow").unwrap();
        assert!(!lock(&host.inner.handles).contains_key("held"));
        host.shutdown_workers().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opening_many_threads_bounds_active_clients() {
        let _budget_guard = SYNC_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store,
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        for i in 0..300 {
            host.open(&format!("thread-{i}")).unwrap();
        }
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let running = lock(&host.inner.handles)
            .values()
            .filter(|h| h.sync_started.load(Ordering::Acquire))
            .count();
        assert!(
            running > 0 && running <= ACTIVE_SYNC_CAP,
            "active clients: {running}"
        );
        host.shutdown_workers().await;
    }

    #[tokio::test]
    async fn local_open_journals_without_starting_sync_and_reuses_the_document() {
        let _budget_guard = SYNC_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "writer".into(),
                default_harness: HarnessId::Mock,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        let handle = host.open_local("local").unwrap();
        handle
            .doc
            .doc()
            .get_text("body")
            .insert(0, "offline update")
            .unwrap();
        handle.doc.doc().commit();
        assert!(!handle.sync_started.load(Ordering::Acquire));
        assert!(lock(&handle.thread2).is_none());
        assert!(!store.pending_thread_updates("local").unwrap().is_empty());
        assert!(lock(&handle.thread2_pending_local).is_empty());
        let same = host.open("local").unwrap();
        assert!(Arc::ptr_eq(&handle, &same));
        assert!(handle.sync_requested.load(Ordering::Acquire));
        host.shutdown_workers().await;
    }

    #[tokio::test]
    async fn local_updates_during_relay_import_wait_behind_registered_checkpoint_obligation() {
        let _budget_guard = SYNC_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "writer".into(),
                default_harness: HarnessId::Mock,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        let handle = host.open_local("relay-import-defer").unwrap();
        for (id, _) in store.pending_thread_updates("relay-import-defer").unwrap() {
            store.acknowledge_thread_update("relay-import-defer", &id).unwrap();
        }
        assert!(store.pending_thread_updates("relay-import-defer").unwrap().is_empty());

        let guard = handle.begin_relay_import_publish(store.clone());

        let remote = loro::LoroDoc::new();
        remote.set_peer_id(777).unwrap();
        remote.get_text("body").insert(0, "oversized-prerequisite").unwrap();
        remote.commit();
        let remote_bytes = remote.export(loro::ExportMode::all_updates()).unwrap();
        handle.doc.import_with(&remote_bytes, "").unwrap();

        handle
            .doc
            .doc()
            .get_text("body")
            .insert(22, "-dependent-local")
            .unwrap();
        handle.doc.doc().commit();

        assert!(
            store.pending_thread_updates("relay-import-defer").unwrap().is_empty(),
            "dependent local row must wait until relay import registers recovery"
        );

        handle.enqueue_checkpoint_obligation(&store, remote_bytes);
        drop(guard);

        assert!(handle.has_checkpoint_barrier());
        assert!(
            store
                .pending_uploadable_thread_updates("relay-import-defer")
                .unwrap()
                .is_empty(),
            "rejected obligation must precede dependent local row in outbox"
        );
        assert_eq!(
            store.rejected_thread_updates("relay-import-defer").unwrap().len(),
            1
        );
        assert_eq!(
            store
                .pending_non_rejected_thread_updates("relay-import-defer")
                .unwrap()
                .len(),
            1
        );
        host.shutdown_workers().await;
    }

    #[tokio::test]
    async fn a_thread_without_an_id_is_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "writer".into(),
                default_harness: HarnessId::Mock,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        assert!(host.open("").is_err());
        assert!(host.open_local("").is_err());
        let steer = SessionCommandPayload::Steer { prompt: "hi".into(), message_id: None };
        assert!(host.queue_command_with_transfers("", steer, Vec::new()).is_err());
        assert!(lock(&host.inner.handles).is_empty());
        host.shutdown_workers().await;
    }

    #[tokio::test]
    async fn salvage_inspection_does_not_open_healthy_or_unrecoverable_threads() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Mock,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        for n in 0..300 {
            let id = format!("healthy-{n}");
            let doc = SessionDoc::init(&id).unwrap();
            let entry: SessionMessageEntry = serde_json::from_value(serde_json::json!({
                "id": "message", "role": "user", "parts": [], "createdAt": 1, "deviceId": "host"
            }))
            .unwrap();
            doc.push_message(&entry).unwrap();
            store
                .save_snapshot_with_cursor(&id, &doc.export_snapshot().unwrap(), 0, 2)
                .unwrap();
            host.salvage_thread_transcript(&id).await.unwrap();
        }
        host.salvage_thread_transcript("no-recovery-source")
            .await
            .unwrap();
        assert!(lock(&host.inner.handles).is_empty());
        host.shutdown_workers().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_a_watched_thread_keeps_its_read_cache() {
        let _budget_guard = SYNC_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store,
            DocHostConfig { device_id: "here".into(), default_harness: HarnessId::Mock, edge: None },
        );
        let handles: Vec<_> = (0..12).map(|i| host.open(&format!("thread-{i}")).unwrap()).collect();
        for handle in &handles {
            for m in 0..100 {
                handle.write_user_message(&format!("m{m}"), &"words ".repeat(40), m).unwrap();
            }
        }
        let watch = handles[0].watch_messages();
        for handle in &handles {
            assert_eq!(handle.doc().read_entries().unwrap().len(), 100);
            handle.write_user_message("later", "a change", 500).unwrap();
            handle.publish_messages_if_watched();
            assert_eq!(handle.doc().read_entries().unwrap().len(), 101);
        }
        assert_eq!(handles[0].doc().entries_cached(), 101, "the watched thread keeps its entries");
        let watched = handles[0].doc().cached_bytes();
        assert!(watched > 100 * 240, "its entries' bytes are counted: {watched}");
        for handle in &handles[1..] {
            assert_eq!(handle.doc().entries_cached(), 0, "an unwatched thread keeps no entries");
        }
        let floor = handles[1].resident_estimate();
        assert!(handles[0].resident_estimate() >= floor + watched, "the budget counts the watched thread's cache");
        drop(watch);
        handles[0].write_user_message("after", "a change", 600).unwrap();
        handles[0].publish_messages_if_watched();
        assert_eq!(handles[0].doc().entries_cached(), 0);
        drop(handles);
        host.shutdown_workers().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_evicted_thread_frees_its_doc_and_read_cache() {
        let _budget_guard = SYNC_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store,
            DocHostConfig { device_id: "here".into(), default_harness: HarnessId::Mock, edge: None },
        );
        let handle = host.open("big").unwrap();
        for i in 0..200 {
            handle.write_user_message(&format!("m{i}"), "words", i).unwrap();
        }
        let watch = handle.watch_messages();
        assert_eq!(handle.doc().read_entries().unwrap().len(), 200);
        assert_eq!(handle.doc().entries_cached(), 200);
        drop(watch);
        handle.write_user_message("unwatched", "words", 999).unwrap();
        handle.publish_messages_if_watched();
        assert_eq!(handle.doc().entries_cached(), 0, "an unwatched thread keeps no second copy");
        let doc = Arc::downgrade(&handle.doc_arc());
        drop(handle);
        for i in 0..WARM_DOC_CAP {
            host.open(&format!("other-{i}")).unwrap();
        }
        host.open("overflow").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                host.evict_over_budget();
                if !lock(&host.inner.handles).contains_key("big") && doc.upgrade().is_none() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the evicted thread's doc (and its read cache) is freed");
        host.shutdown_workers().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn lru_eviction_replays_unacknowledged_updates_after_reopen() {
        let _budget_guard = SYNC_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "writer".into(),
                default_harness: HarnessId::Codex,
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:1", "test")),
            },
        );
        let handle = host.open("evicted").unwrap();
        handle
            .doc
            .doc()
            .get_text("body")
            .insert(0, "unacknowledged cleanup")
            .unwrap();
        handle.doc.doc().commit();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while lock(&handle.thread2).is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(lock(&handle.thread2).as_ref().unwrap().stats().pending_pushes > 0);
        for i in 0..WARM_DOC_CAP {
            host.open(&format!("other-{i}")).unwrap();
        }

        host.stop_sync(&handle).await;
        assert!(
            !host.pinned(&handle),
            "durably queued ops need not retain the whole doc in memory"
        );
        drop(handle);
        host.open("overflow").unwrap();
        host.evict_over_budget();
        assert!(!lock(&host.inner.handles).contains_key("evicted"));
        let before = store.pending_thread_updates("evicted").unwrap();
        let reopened = host.open("evicted").unwrap();
        assert_eq!(
            reopened.doc.doc().get_text("body").to_string(),
            "unacknowledged cleanup"
        );
        assert_eq!(store.pending_thread_updates("evicted").unwrap(), before);
        drop(reopened);
        host.shutdown_workers().await;
    }

    #[tokio::test]
    async fn sidecar_privacy_correction_serializes_monotonically_retries_and_survives_restart() {
        use std::time::Duration;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        #[derive(Default)]
        struct ServerState {
            puts: Vec<(u64, String)>,
            fail_next_revs: std::collections::VecDeque<u64>,
            delay_first_rev: bool,
        }
        let state = Arc::new(Mutex::new(ServerState {
            puts: Vec::new(),
            fail_next_revs: std::collections::VecDeque::from([2, 3]),
            delay_first_rev: true,
        }));
        let rev1_in_flight = Arc::new(tokio::sync::Notify::new());
        let rev1_in_flight_srv = rev1_in_flight.clone();
        let srv_state = state.clone();
        let srv_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let srv_state = srv_state.clone();
                let rev1_in_flight_srv = rev1_in_flight_srv.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let header_text = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                    let mut content_len = 0usize;
                    let mut rev = 0u64;
                    for line in header_text.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            } else if k.eq_ignore_ascii_case("x-pacific-blob-rev") {
                                rev = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    while buf.len() < header_end + content_len {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body =
                        String::from_utf8_lossy(&buf[header_end..header_end + content_len])
                            .into_owned();
                    let (delay, fail) = {
                        let mut st = lock(&srv_state);
                        let delay = st.delay_first_rev && rev == 1;
                        if delay {
                            st.delay_first_rev = false;
                        }
                        let fail = st.fail_next_revs.front() == Some(&rev);
                        if fail {
                            st.fail_next_revs.pop_front();
                        }
                        (delay, fail)
                    };
                    if delay {
                        rev1_in_flight_srv.notify_one();
                        tokio::time::sleep(Duration::from_millis(80)).await;
                    }
                    if fail {
                        let _ = stream
                            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                    lock(&srv_state).puts.push((rev, body));
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                        .await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let cfg = DocHostConfig {
            device_id: "host".into(),
            default_harness: HarnessId::Codex,
            edge: Some(EdgeConfig::with_static_token(
                format!("http://{addr}"),
                "test-token",
            )),
        };
        let host = DocHost::new(store.clone(), cfg.clone());

        host.upload_tool_sidecar(
            "c1",
            pacific_doc::SidecarPayload {
                part_id: "c1--sub--t1".into(),
                output: Some("initial-withheld".into()),
                diff: None,
            },
        );
        tokio::time::timeout(Duration::from_secs(5), rev1_in_flight.notified())
            .await
            .unwrap();
        host.upload_tool_sidecar_durable(
            "c1",
            pacific_doc::SidecarPayload {
                part_id: "c1--sub--t1".into(),
                output: Some("redacted-v2".into()),
                diff: None,
            },
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if lock(&state).puts.len() >= 2
                    && store.list_pending_sidecar_corrections().unwrap().is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            lock(&state).puts,
            vec![
                (1, "initial-withheld".to_owned()),
                (2, "redacted-v2".to_owned()),
            ],
            "initial PUT must complete before durable correction PUT, never overwriting it"
        );

        host.shutdown_workers().await;
        let rev3 = store
            .next_sidecar_rev(
                "c1/c1--sub--t1",
                "c1",
                "c1--sub--t1",
                "text/plain; charset=utf-8",
                Some(b"redacted-v3-after-restart"),
            )
            .unwrap();
        assert_eq!(rev3, 3);
        let restarted = DocHost::new(store.clone(), cfg);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if lock(&state).puts.len() >= 3
                    && store.list_pending_sidecar_corrections().unwrap().is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            lock(&state).puts.last(),
            Some(&(3, "redacted-v3-after-restart".to_owned()))
        );
        restarted.shutdown_workers().await;
        srv_task.abort();
    }

    #[tokio::test]
    async fn sidecar_privacy_correction_verifies_409_supersession_and_bounds_oversized_uploads() {
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Default)]
        struct ServerState {
            attempts: Vec<(String, u64, usize, String)>,
            responses: std::collections::VecDeque<(u16, String)>,
        }

        let state = Arc::new(std::sync::Mutex::new(ServerState {
            attempts: Vec::new(),
            responses: std::collections::VecDeque::from([
                (409, r#"{"error":"concurrent_conflict"}"#.into()),
                (409, r#"{"ok":false,"stale":true,"currentRev":"1"}"#.into()),
                (200, r#"{"ok":true}"#.into()),
                (400, r#"{"error":"bad blob revision"}"#.into()),
            ]),
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_state = state.clone();
        let srv_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let srv_state = srv_state.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end = loop {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                    let path = head
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_owned();
                    let content_len = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    let rev = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("x-pacific-blob-rev")
                                .then(|| v.trim().parse::<u64>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body =
                        String::from_utf8_lossy(&buf[header_end..header_end + content_len])
                            .into_owned();
                    let (status, resp_body) = {
                        let mut st = lock(&srv_state);
                        st.attempts.push((path, rev, content_len, body));
                        st.responses
                            .pop_front()
                            .unwrap_or((200, r#"{"ok":true}"#.into()))
                    };
                    let reason = match status {
                        200 => "OK",
                        400 => "Bad Request",
                        409 => "Conflict",
                        _ => "Error",
                    };
                    let raw = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(raw.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Codex,
                edge: Some(EdgeConfig::with_static_token(
                    format!("http://{addr}"),
                    "test-token",
                )),
            },
        );

        host.upload_tool_sidecar_durable(
            "c1",
            pacific_doc::SidecarPayload {
                part_id: "p-conflict".into(),
                output: Some("redacted".into()),
                diff: None,
            },
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if lock(&state).attempts.len() >= 2
                    && store.list_pending_sidecar_corrections().unwrap().is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(lock(&state).attempts.len(), 2);
        assert_eq!(lock(&state).attempts[0].1, 1);
        assert_eq!(lock(&state).attempts[1].1, 1);

        let huge = "x".repeat(MAX_TOOL_SIDECAR_BYTES + 128);
        host.upload_tool_sidecar(
            "c1",
            pacific_doc::SidecarPayload {
                part_id: "c1--sub--routine-huge".into(),
                output: Some(huge.clone()),
                diff: None,
            },
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            lock(&state).attempts.len(),
            2,
            "oversized routine upload must be skipped before network/SQLite"
        );

        host.upload_tool_sidecar_durable(
            "c1",
            pacific_doc::SidecarPayload {
                part_id: "c1--sub--durable-huge".into(),
                output: Some(huge),
                diff: None,
            },
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if lock(&state).attempts.len() >= 3
                    && store.list_pending_sidecar_corrections().unwrap().is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let (_, _, tombstone_len, tombstone_body) = lock(&state).attempts[2].clone();
        assert!(tombstone_len <= 1024, "tombstone must be small: {tombstone_len}");
        let parsed: Vec<pacific_doc::SessionMessageEntry> =
            serde_json::from_str(&tombstone_body).expect("subagent tombstone must be valid entries JSON");
        assert_eq!(parsed.len(), 1);

        host.upload_tool_sidecar_durable(
            "c1",
            pacific_doc::SidecarPayload {
                part_id: "p-terminal".into(),
                output: Some("bad".into()),
                diff: None,
            },
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if lock(&state).attempts.len() >= 4
                    && store.list_pending_sidecar_corrections().unwrap().is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            lock(&state).attempts.len(),
            4,
            "terminal 400 must NOT retry after clearing outbox"
        );

        host.shutdown_workers().await;
        srv_task.abort();
    }

    #[tokio::test]
    async fn sidecar_privacy_correction_upgrades_prior_v13_store_and_delivers_reconciled_body() {
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().unwrap();
        {
            let _seed = DocsStore::open(dir.path()).unwrap();
        }
        {
            let conn = rusqlite::Connection::open(dir.path().join("docs.sqlite3")).unwrap();
            conn.execute_batch(
                "DROP TABLE sidecar_blobs;
                 CREATE TABLE sidecar_blobs (
                     blob_key     TEXT PRIMARY KEY,
                     chat_id      TEXT NOT NULL,
                     part_id      TEXT NOT NULL,
                     content_type TEXT NOT NULL,
                     rev          INTEGER NOT NULL,
                     pending_body BLOB
                 ) STRICT;
                 DELETE FROM schema_migrations WHERE version > 13;",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sidecar_blobs (blob_key, chat_id, part_id, content_type, rev, pending_body)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    "c1/c1--sub--legacy",
                    "c1",
                    "c1--sub--legacy",
                    "text/plain; charset=utf-8",
                    3i64,
                    &b"legacy-v13-redacted"[..],
                ],
            )
            .unwrap();
        }

        let puts = Arc::new(std::sync::Mutex::new(Vec::<(u64, String)>::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_puts = puts.clone();
        let srv_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let srv_puts = srv_puts.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end = loop {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                    let content_len = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    let rev = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("x-pacific-blob-rev")
                                .then(|| v.trim().parse::<u64>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body =
                        String::from_utf8_lossy(&buf[header_end..header_end + content_len])
                            .into_owned();
                    lock(&srv_puts).push((rev, body));
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                        .await;
                });
            }
        });

        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "host".into(),
                default_harness: HarnessId::Codex,
                edge: Some(EdgeConfig::with_static_token(
                    format!("http://{addr}"),
                    "test-token",
                )),
            },
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if !lock(&puts).is_empty()
                    && store.list_pending_sidecar_corrections().unwrap().is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            *lock(&puts),
            vec![(4, "legacy-v13-redacted".to_owned())],
            "upgraded legacy pending body must deliver at fresh authoritative rev 4"
        );

        host.upload_tool_sidecar_durable(
            "c1",
            pacific_doc::SidecarPayload {
                part_id: "c1--sub--legacy".into(),
                output: Some("fresh-v5-after-upgrade".into()),
                diff: None,
            },
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if lock(&puts).len() >= 2
                    && store.list_pending_sidecar_corrections().unwrap().is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            *lock(&puts),
            vec![
                (4, "legacy-v13-redacted".to_owned()),
                (5, "fresh-v5-after-upgrade".to_owned()),
            ]
        );

        host.shutdown_workers().await;
        srv_task.abort();
    }
}

#[cfg(test)]
#[path = "doc_host_sync_tests.rs"]
mod sync_lifecycle_tests;

#[path = "doc_host_delivery.rs"]
mod remote_delivery;

#[path = "doc_host_attachments.rs"]
mod attachment_store;

#[cfg(test)]
mod park_wake_tests {
    use super::*;

    #[tokio::test]
    async fn park_quiesce_sets_parked_and_wake_from_park_clears_and_lifts() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(&dir.path().join("docs.sqlite")).unwrap());
        let host = DocHost::new(
            store,
            DocHostConfig {
                device_id: "cloud-1".into(),
                default_harness: HarnessId::Mock,
                edge: None,
            },
        );
        assert!(!host.is_parked());
        assert!(!host.is_quiesced());
        assert_eq!(host.wake_epoch(), 0);

        host.quiesce_for_sleep_opts(true, false).await.unwrap();
        assert!(host.is_parked());
        assert!(host.is_quiesced());

        assert_eq!(host.next_wake_epoch(), 1);
        assert_eq!(host.wake_epoch(), 1);

        assert!(host.wake_from_park());
        assert!(!host.is_parked());
        assert!(!host.is_quiesced());

        // Second wake reports it was not parked.
        assert!(!host.wake_from_park());

        // Force-checkpoint park works even if waiting commands exist.
        host.quiesce_for_sleep_opts(true, true).await.unwrap();
        assert!(host.is_parked());
        assert!(host.is_quiesced());
        assert!(host.wake_from_park());

        host.shutdown_workers().await;
    }

    #[tokio::test]
    async fn per_chat_quiesce_lift_and_machine_switch_preserve_latest_switch() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(&dir.path().join("docs.sqlite")).unwrap());
        let host = DocHost::new(
            store,
            DocHostConfig {
                device_id: "mac-1".into(),
                default_harness: HarnessId::Mock,
                edge: None,
            },
        );
        assert!(!host.is_chat_quiesced("chat-1"));
        host.quiesce_chat("chat-1").unwrap();
        assert!(host.is_chat_quiesced("chat-1"));
        assert!(!host.is_chat_quiesced("chat-2"));
        host.lift_chat_quiesce("chat-1");
        assert!(!host.is_chat_quiesced("chat-1"));

        let handle = host.open("chat-1").unwrap();
        handle
            .doc()
            .push_message(&SessionMessageEntry {
                id: "u1".into(),
                role: MessageRole::User,
                parts: vec![MessagePart::Text {
                    id: "t1".into(),
                    text: "hello".into(),
                }],
                created_at: 1,
                device_id: "mac-1".into(),
                status: Some(MessageStatus::Complete),
                continuation_of: None,
                duration_ms: None,
                reactions: Vec::new(),
            })
            .unwrap();
        assert!(
            handle
                .write_provider_switch((HarnessId::Codex, "Codex"), (HarnessId::ClaudeCode, "Claude"), 2, None)
                .unwrap()
        );
        let meta = pacific_doc::HostHandoffMeta {
            from_device_id: "mac-1".into(),
            to_device_id: "cloud-1".into(),
            host_epoch: 1,
            branch: Some("feat/move".into()),
            cwd: Some("/workspace/repo".into()),
            unpushed_commits: 2,
            changed_files: 1,
            skipped_files: Vec::new(),
            native_session_transferred: false,
        };
        assert!(handle.write_machine_switch("Mac", "Cloud", &meta, 3).unwrap());
        // Duplicate epoch write is a no-op.
        assert!(!handle.write_machine_switch("Mac", "Cloud", &meta, 4).unwrap());
        assert_eq!(handle.doc().host_moved(), Some(meta));
        let entries = handle.doc().read_entries().unwrap();
        assert_eq!(latest_switch(&entries), Some(Some(HarnessId::ClaudeCode)));

        host.shutdown_workers().await;
    }

    #[tokio::test]
    async fn host_epoch_fences_stale_or_moved_chats() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(&dir.path().join("docs.sqlite")).unwrap());
        let ws = crate::workspace_host::WorkspaceHost::open(
            store.clone(),
            crate::workspace_host::WorkspaceHostConfig {
                device_id: "mac-1".into(),
                device_name: "Mac".into(),
                platform: "macos".into(),
                org_id: "org-1".into(),
                user_id: "user-1".into(),
                edge: None,
                local_only: true,
            },
        )
        .unwrap();
        ws.create_thread_hosted("c1", None, Some("mac-1"), None, None, None, None, None)
            .unwrap();
        let host = DocHost::new(
            store,
            DocHostConfig {
                device_id: "mac-1".into(),
                default_harness: HarnessId::Mock,
                edge: None,
            },
        );
        host.set_workspace(ws.clone());
        assert!(host.is_host("c1"));

        // Move chat to cloud at epoch 1 -> mac-1 must be fenced immediately.
        ws.set_chat_host_moved("c1", "cloud-1", Some("/work"), Some("main"), 1, None)
            .unwrap();
        assert!(!host.is_host("c1"));

        // Stale regression back to mac-1 at epoch 0 -> still fenced!
        ws.set_chat_host_moved("c1", "mac-1", Some("/local"), Some("main"), 0, None)
            .unwrap();
        assert!(!host.is_host("c1"));

        // Legitimate move back to mac-1 at epoch 2 -> mac-1 hosts again!
        ws.set_chat_host_moved("c1", "mac-1", Some("/local"), Some("main"), 2, Some("cloud-1"))
            .unwrap();
        assert!(host.is_host("c1"));

        host.shutdown_workers().await;
    }
}
