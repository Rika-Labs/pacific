use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use tokio_util::sync::CancellationToken;
use pacific_doc::RegistryDoc;
use pacific_proto::{Thread, ThreadConfig, SidebarPinChange, SidebarSectionChange};

use crate::attachments::{self, AttachmentCache};
use crate::auth::TokenProvider;
use crate::catalog::{self, HarnessInfo, ModelInfo};
use crate::config::{AuthTokens, ClientConfig, Credentials};
use crate::connectivity::{
    Connectivity, ConnectivityState, ConnectivityTracker, RawConnectivity, SendState,
};
use crate::demo::DemoHost;
use crate::error::{ClientError, Result};
use crate::events::{ClientEvent, ClientListener, EventPump};
use crate::live::LiveBackend;
use crate::rpc::{FolderListing, ProgressFn, QUEUED_ATTACHMENTS_MIN, RepoRef, capability};
use crate::session::{HostCapabilities, OutgoingAttachment, RoomState, SessionCore, SessionHandle};
use crate::workspace::{SearchHit, WorkspaceSnapshot, WorkspaceStore};
use crate::{lock, now_ms, read, write};

// The mobile FFI exposes synchronous creation. Never nest block_on inside
// a caller's Tokio runtime, including the client's shared worker pool.
fn wait_for_cloud<T: Send>(work: impl std::future::Future<Output = Result<T>> + Send) -> Result<T> {
    std::thread::scope(|scope| {
        scope.spawn(|| crate::runtime::shared().block_on(work)).join()
            .map_err(|_| ClientError::Internal("Cloud session request failed".into()))?
    })
}

const ATTACHMENT_CACHE_BYTES: usize = 48 * 1024 * 1024;
const TICK: Duration = Duration::from_secs(1);
pub const WARM_SESSION_CAP: usize = 6;
const SUSPENSION_CUTS_SOCKETS: std::time::Duration = std::time::Duration::from_secs(8);
pub const PRELOAD_CAP: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionTarget {
    Project { space_id: String },
    Projectless { device_id: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewSession {
    pub target: SessionTarget,
    pub config: Option<ThreadConfig>,
    pub branch: Option<String>,
    pub cwd: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewSpace {
    pub target: SessionTarget,
    pub title: String,
    pub goal: Option<String>,
    pub config: Option<ThreadConfig>,
}

pub(crate) enum Backend {
    Demo(Arc<DemoHost>),
    Live(Box<LiveBackend>),
}

pub(crate) struct ClientInner {
    pub(crate) config: ClientConfig,
    pub(crate) credentials: Credentials,
    pub(crate) events: Arc<EventPump>,
    pub(crate) workspace: WorkspaceStore,
    pub(crate) tokens: TokenProvider,
    pub(crate) attachment_cache: AttachmentCache,
    backend: OnceLock<Backend>,
    sessions: Mutex<HashMap<String, Arc<SessionCore>>>,
    pub(crate) cancel: CancellationToken,
    connectivity_tracker: Mutex<ConnectivityTracker>,
    connectivity: RwLock<Connectivity>,
    path_online: AtomicBool,
    path_report: tokio::sync::watch::Sender<Option<bool>>,
    started_at: tokio::time::Instant,
    foreground: AtomicBool,
    synced: AtomicBool,
    pub(crate) harness_catalogs: Mutex<HashMap<String, Vec<HarnessInfo>>>,
    pub(crate) cloud_repos: Mutex<HashMap<String, crate::cloud::CloudRepoRef>>,
    pub(crate) cloud_stages: Mutex<crate::cloud_stage::CloudStages>,
    pub(crate) remote_terminals: pacific_term_link::remote::RemoteTerminals,
    pub(crate) terminals_wake: Arc<tokio::sync::Notify>,
    backgrounded_at: Mutex<Option<std::time::Instant>>,
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl ClientInner {
    pub(crate) fn backend(&self) -> &Backend {
        self.backend.get().expect("backend initialized")
    }

    pub(crate) fn demo(&self) -> Option<&Arc<DemoHost>> {
        match self.backend() {
            Backend::Demo(demo) => Some(demo),
            Backend::Live(_) => None,
        }
    }

    pub(crate) fn is_demo(&self) -> bool {
        self.demo().is_some()
    }

    pub(crate) fn live(&self) -> Option<&LiveBackend> {
        match self.backend.get()? {
            Backend::Live(live) => Some(live),
            Backend::Demo(_) => None,
        }
    }

    pub(crate) fn session_core(&self, thread_id: &str) -> Option<Arc<SessionCore>> {
        lock(&self.sessions).get(thread_id).cloned()
    }

    pub(crate) fn cores(&self) -> Vec<Arc<SessionCore>> {
        lock(&self.sessions).values().cloned().collect()
    }

    pub(crate) fn network_online(&self) -> bool {
        self.path_online.load(Ordering::Acquire)
    }

    pub(crate) fn is_foreground(&self) -> bool {
        self.foreground.load(Ordering::Acquire)
    }

    pub(crate) fn recompute_workspace(self: &Arc<Self>) {
        let send_states: HashMap<String, SendState> = self
            .cores()
            .iter()
            .filter_map(|core| core.composer().send_state.map(|s| (core.thread_id.clone(), s)))
            .collect();
        let synced = self.synced.load(Ordering::Acquire);
        if let Some(revision) =
            self.workspace
                .recompute(&self.config.device_id, &send_states, synced)
        {
            self.events.workspace(revision);
            for core in self.cores() {
                core.refresh();
            }
        }
    }

    pub(crate) fn after_registry_write(self: &Arc<Self>) {
        if let Backend::Live(live) = self.backend() {
            live.registry_written();
        }
        self.recompute_workspace();
    }

    pub(crate) fn registry_changed(self: &Arc<Self>) {
        let Some(live) = self.live() else { return };
        let posture = live.registry_posture();
        if posture.synced {
            self.synced.store(true, Ordering::Release);
            match self
                .workspace
                .mutate(|doc| doc.reconcile_sidebar_pins(true))
            {
                Ok(true) => live.registry_written(),
                Ok(false) => {}
                Err(err) => tracing::warn!(error = %err, "sidebar pin reconcile failed"),
            }
        }
        live.mark_registry_dirty();
        if let Some(presence) = live.presence() {
            self.adopt_presence(live, presence);
        }
        self.recompute_connectivity();
        self.recompute_workspace();
        self.reconcile_change_request_watches();
        for core in self.cores() {
            core.ensure_room(self);
            core.refresh_relay(self);
        }
    }

    pub(crate) fn path_gate(&self) -> crate::live::path_gate::PathGate {
        crate::live::path_gate::PathGate::new(self.path_report.subscribe(), self.started_at)
    }

    pub(crate) fn presence_fresh(&self, device: &str) -> bool {
        self.workspace
            .presence()
            .get(device)
            .is_some_and(|at| now_ms() - at < crate::connectivity::PRESENCE_FRESH_MS)
    }

    pub(crate) fn presence_changed(self: &Arc<Self>) {
        let Some(live) = self.live() else { return };
        if let Some(presence) = live.presence() {
            self.adopt_presence(live, presence);
        }
        self.recompute_workspace();
    }

    fn adopt_presence(&self, live: &LiveBackend, presence: HashMap<String, i64>) {
        let back = newly_fresh(&self.workspace.presence(), &presence, now_ms());
        self.workspace.replace_presence(presence);
        for device in &back {
            live.relay.peer_alive(device);
        }
    }

    pub(crate) fn connectivity_changed(self: &Arc<Self>) {
        self.recompute_connectivity();
    }

    pub(crate) fn reconcile_change_request_watches(self: &Arc<Self>) {
        let Some(live) = self.live() else { return };
        if !self.foreground.load(Ordering::Acquire) {
            live.relay.stop_watches();
            return;
        }
        let (state, _) = self.workspace.state();
        let targets = state
            .threads
            .iter()
            .filter(|c| !c.archived && c.parent_thread_id.is_none())
            .filter_map(|c| {
                let source = c.source_context.as_ref()?;
                let branch = source.branch.trim();
                (!branch.is_empty() && !source.repo_root.is_empty()).then(|| {
                    crate::live::relay::WatchKey {
                        device_id: c.device_id.clone(),
                        cwd: source.repo_root.clone(),
                        branch: branch.to_owned(),
                    }
                })
            })
            .collect();
        live.relay.reconcile_watches(self, targets);
    }

    pub(crate) fn nudge_host(self: &Arc<Self>, thread_id: &str) {
        let Some(live) = self.live() else { return };
        if let Err(err) = live
            .store
            .schedule_sync_job(thread_id, crate::live::delivery::JOB)
        {
            tracing::warn!(thread = %thread_id, error = %err, "host wake persistence failed");
        }
        live.delivery_wake.notify_one();
    }

    pub(crate) fn resume_delivery(self: &Arc<Self>, thread_id: &str) -> Result<SessionHandle> {
        Client {
            inner: self.clone(),
        }
        .open_session(thread_id)
    }

    pub(crate) fn registry_write<R>(
        self: &Arc<Self>,
        f: impl FnOnce(&mut RegistryDoc) -> std::result::Result<R, pacific_doc::DocError>,
    ) -> Result<R> {
        let result = self.workspace.mutate(f)?;
        self.after_registry_write();
        Ok(result)
    }

    pub(crate) fn mark_seen(self: &Arc<Self>, thread_id: &str) {
        let _ = self.registry_write(|doc| doc.set_thread_seen(thread_id, Utc::now()));
    }

    pub(crate) fn recompute_connectivity(self: &Arc<Self>) {
        let raw = match self.live() {
            None => RawConnectivity {
                path_offline: !self.network_online(),
                registry_connected: true,
                registry_retry_at_ms: None,
                last_failure: None,
                thread_rooms: Vec::new(),
            },
            Some(live) => {
                let posture = live.registry_posture();
                RawConnectivity {
                    path_offline: !self.network_online(),
                    registry_connected: posture.connected,
                    registry_retry_at_ms: posture.retry_at_ms,
                    last_failure: posture.last_failure,
                    thread_rooms: self
                        .cores()
                        .iter()
                        .filter_map(|core| {
                            let room = core.room()?;
                            Some((core.thread_id.clone(), room.connected(), room.retry_at_ms()))
                        })
                        .collect(),
                }
            }
        };
        let next = lock(&self.connectivity_tracker).compute(&raw, now_ms());
        let changed = {
            let mut current = write(&self.connectivity);
            if *current == next {
                false
            } else {
                *current = next.clone();
                true
            }
        };
        if changed {
            self.events.ordered(ClientEvent::ConnectivityChanged(next));
            for core in self.cores() {
                core.refresh();
            }
            if let Some(demo) = self.demo()
                && self.network_online()
            {
                demo.network_recovered();
            }
        }
    }

    pub(crate) fn connectivity(&self) -> Connectivity {
        read(&self.connectivity).clone()
    }

    pub(crate) fn thread_delivery_degraded(&self, thread_id: &str) -> bool {
        let connectivity = self.connectivity();
        if connectivity.state == ConnectivityState::Offline {
            return true;
        }
        if connectivity.degraded_threads.iter().any(|c| c == thread_id) {
            return true;
        }
        if !matches!(
            connectivity.state,
            ConnectivityState::Connected | ConnectivityState::Disabled
        ) {
            return true;
        }
        self.workspace
            .snapshot()
            .session(thread_id)
            .is_some_and(|row| !row.device_online)
    }

    pub(crate) fn room_state(&self, thread_id: &str) -> RoomState {
        let connectivity = self.connectivity();
        let degraded = connectivity.degraded_threads.iter().any(|c| c == thread_id);
        match self.session_core(thread_id).and_then(|core| core.room()) {
            Some(room) => RoomState {
                connected: room.connected(),
                retry_at_ms: room.retry_at_ms().or(connectivity.retry_at_ms),
                degraded,
            },
            None => RoomState {
                connected: connectivity.state != ConnectivityState::Offline,
                retry_at_ms: connectivity.retry_at_ms,
                degraded,
            },
        }
    }

    pub(crate) fn host_capabilities(
        &self,
        device_id: &str,
        harness: Option<&str>,
    ) -> HostCapabilities {
        let workspace = self.workspace.snapshot();
        let Some(device) = workspace.device(device_id) else {
            return HostCapabilities::default();
        };
        let has = |cap: &str| device.capabilities.iter().any(|c| c == cap);
        let mid_turn_steering = harness.and_then(|harness| {
            lock(&self.harness_catalogs)
                .get(device_id)
                .and_then(|list| list.iter().find(|h| h.id == harness))
                .and_then(HarnessInfo::mid_turn_steering)
        });
        HostCapabilities {
            message_queue: has(capability::MESSAGE_QUEUE_V1),
            queue_actions: has(capability::MESSAGE_QUEUE_ACTIONS_V1),
            queue_attachments: has(capability::MESSAGE_QUEUE_ATTACHMENTS_V1),
            clean_attachment_text: has(capability::MESSAGE_QUEUE_CLEAN_ATTACHMENT_TEXT_V1),
            queue_edit_lease: has(capability::MESSAGE_QUEUE_EDIT_LEASE_V1),
            queued_attachments: device
                .version
                .as_deref()
                .and_then(pacific_proto::version_triple)
                .is_some_and(|v| v >= QUEUED_ATTACHMENTS_MIN),
            mid_turn_steering,
            provider_switch: has(capability::PROVIDER_SWITCH_V1),
            attachment_store: has(capability::ATTACHMENT_STORE_V1),
        }
    }

    pub(crate) fn stage_attachments(
        &self,
        thread_id: &str,
        device_id: &str,
        attachments: &[OutgoingAttachment],
        via_store: bool,
    ) -> Result<Vec<String>> {
        if let Some(too_big) = attachments
            .iter()
            .find(|a| a.data.len() > attachments::MAX_ATTACHMENT_BYTES)
        {
            return Err(ClientError::InvalidArgument(format!(
                "{} is larger than 24 MB",
                too_big.name
            )));
        }
        attachments
            .iter()
            .map(|attachment| {
                let upload_id = crate::new_id();
                let name = attachments::upload_file_name(&attachment.name);
                let reference = attachments::pending_ref(&upload_id, &name);
                if let Some(live) = self.live() {
                    let meta = crate::live::escort::StashMeta {
                        upload_id: upload_id.clone(),
                        thread_id: thread_id.to_owned(),
                        host_device_id: device_id.to_owned(),
                        name: name.clone(),
                        created_at_ms: now_ms(),
                        message_id: None,
                        via_store,
                    };
                    live.escorts
                        .stash(&meta, &attachment.data)
                        .map_err(|e| ClientError::Storage(e.to_string()))?;
                }
                self.attachment_cache
                    .put(device_id, &reference, Arc::new(attachment.data.clone()));
                Ok(reference)
            })
            .collect()
    }

    pub(crate) fn after_command(self: &Arc<Self>, core: &Arc<SessionCore>, has_attachments: bool) {
        match self.backend() {
            Backend::Demo(demo) => demo.on_command(&core.thread_id),
            Backend::Live(live) => {
                if has_attachments {
                    live.escorts.respawn_thread(self, &core.thread_id);
                }
                live.delivery_wake.notify_one();
            }
        }
    }

    pub(crate) async fn host_rpc(
        self: &Arc<Self>,
        device_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        match self.backend() {
            Backend::Demo(demo) => demo.host_rpc(device_id, method, params).await,
            Backend::Live(live) => live.relay.call(device_id, method, params).await,
        }
    }

    pub(crate) async fn host_subscribe(
        self: &Arc<Self>,
        device_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<crate::host_stream::HostStream> {
        match self.backend() {
            Backend::Demo(demo) => demo.host_subscribe(device_id, method, params).await,
            Backend::Live(live) => live
                .relay
                .subscribe(device_id, method, params)
                .await
                .map(crate::host_stream::HostStream::Live),
        }
    }

    pub(crate) fn kick_room(&self, thread_id: &str) {
        if let Some(room) = self.session_core(thread_id).and_then(|c| c.room()) {
            room.redial();
        }
        if let Some(live) = self.live() {
            live.kick();
        }
    }

    pub(crate) fn evict_sessions(&self) {
        let mut sessions = lock(&self.sessions);
        let mut idle: Vec<(i64, String)> = sessions
            .values()
            .filter(|core| {
                !core.view_attached() && !core.has_pending_sends() && !core.snapshot().streaming
            })
            .map(|core| (core.touched_ms(), core.thread_id.clone()))
            .collect();
        if idle.len() <= WARM_SESSION_CAP {
            return;
        }
        idle.sort();
        let excess = idle.len() - WARM_SESSION_CAP;
        for (_, thread_id) in idle.into_iter().take(excess) {
            tracing::debug!(thread = %thread_id, "evicting warm session");
            sessions.remove(&thread_id);
        }
    }

    fn tick(self: &Arc<Self>) {
        if let Some(live) = self.live() {
            if let Some(presence) = live.presence() {
                self.adopt_presence(live, presence);
            }
            let peers_known = self
                .workspace
                .snapshot()
                .devices
                .iter()
                .any(|d| d.is_execution_host);
            live.check_registry_liveness(peers_known);
        }
        self.recompute_connectivity();
        self.recompute_workspace();
        for core in self.cores() {
            if core.has_pending_sends() {
                core.refresh();
            }
            core.refresh_relay(self);
            if core.view_attached() {
                core.recompute_composer(self);
            }
        }
        self.follow_cloud_stages();
    }

    pub(crate) fn cloud_machine_updating(&self, device_id: &str) -> bool {
        lock(&self.cloud_stages).updating(device_id)
    }

    pub(crate) fn cloud_machine_slow(&self, device_id: &str) -> bool {
        lock(&self.cloud_stages).slow(device_id)
    }

    pub(crate) fn cloud_store_restored(&self, device_id: &str, now: i64) -> Option<i64> {
        lock(&self.cloud_stages).restored(device_id, now)
    }

    fn restored_dismissed_path(&self) -> std::path::PathBuf {
        self.config.data_dir.join("cloud-restored-dismissed.json")
    }

    fn load_restored_dismissed(&self) {
        let Ok(bytes) = std::fs::read(self.restored_dismissed_path()) else {
            return;
        };
        if let Ok(dismissed) = serde_json::from_slice(&bytes) {
            lock(&self.cloud_stages).load_dismissed(dismissed);
        }
    }

    pub(crate) fn dismiss_cloud_store_restored(&self, device_id: &str) {
        let Some(kept) = lock(&self.cloud_stages).dismiss_restored(device_id) else {
            return;
        };
        if let Ok(json) = serde_json::to_vec(&kept)
            && let Err(error) = std::fs::write(self.restored_dismissed_path(), json)
        {
            tracing::debug!(%error, "dismissed restore note not kept");
        }
        let workspace = self.workspace.snapshot();
        for core in self.cores() {
            if workspace
                .session(&core.thread_id)
                .is_some_and(|row| row.device_id == device_id)
            {
                core.schedule_refresh();
            }
        }
    }

    pub(crate) fn glance_cloud_sessions(self: &Arc<Self>) {
        if self.live().is_none() || !lock(&self.cloud_stages).wants_glance(crate::now_ms()) {
            return;
        }
        let client = Client {
            inner: self.clone(),
        };
        crate::runtime::shared().spawn(async move {
            let read = client.cloud_sessions().await;
            lock(&client.inner.cloud_stages).read_done(None);
            if let Err(err) = read {
                tracing::debug!(error = %err, "Cloud session list not read");
            }
        });
    }

    fn follow_cloud_stages(self: &Arc<Self>) {
        if self.live().is_none() {
            return;
        }
        let workspace = self.workspace.snapshot();
        let waits: Vec<crate::cloud_stage::MachineWait> = self
            .cores()
            .iter()
            .filter_map(|core| {
                let sent_at_ms = core.oldest_pending_send_ms()?;
                let row = workspace.session(&core.thread_id)?;
                pacific_proto::is_cloud_device(&row.device_id, "").then(|| {
                    crate::cloud_stage::MachineWait {
                        thread_id: core.thread_id.clone(),
                        device_id: row.device_id.clone(),
                        sent_at_ms,
                        booting: !workspace.device(&row.device_id).is_some_and(|d| d.online),
                    }
                })
            })
            .collect();
        drop(workspace);
        if !lock(&self.cloud_stages).wants_read(&waits, crate::now_ms()) {
            return;
        }
        let client = Client {
            inner: self.clone(),
        };
        crate::runtime::shared().spawn(async move {
            let read = client.cloud_sessions().await;
            lock(&client.inner.cloud_stages).read_done(None);
            if let Err(err) = read {
                tracing::debug!(error = %err, "Cloud session list not read");
            }
        });
    }

    pub(crate) fn note_cloud_sessions(&self, sessions: &pacific_proto::CloudSessions) {
        if !lock(&self.cloud_stages).record(Some(sessions)) {
            return;
        }
        let workspace = self.workspace.snapshot();
        for core in self.cores() {
            let on_cloud = workspace
                .session(&core.thread_id)
                .is_some_and(|row| pacific_proto::is_cloud_device(&row.device_id, ""));
            if on_cloud {
                core.schedule_refresh();
            }
        }
    }
}

#[derive(Clone)]
pub struct Client {
    pub(crate) inner: Arc<ClientInner>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("device_id", &self.inner.config.device_id)
            .field("demo", &self.inner.is_demo())
            .finish()
    }
}

impl Client {
    pub async fn voice_transport(
        &self,
        device_id: &str,
    ) -> Result<Arc<pacific_voice_session::RpcTransport>> {
        let live = self.inner.live().ok_or_else(|| {
            ClientError::Unsupported("remote voice requires a connected account".into())
        })?;
        live.relay.voice_transport(device_id).await
    }
    pub fn voice_cancellation(&self) -> CancellationToken {
        self.inner.cancel.child_token()
    }

    pub fn new(
        config: ClientConfig,
        credentials: Credentials,
        listener: Arc<dyn ClientListener>,
    ) -> Result<Self> {
        if config.device_id.trim().is_empty() {
            return Err(ClientError::InvalidArgument("device_id is required".into()));
        }
        let events = EventPump::new(listener);
        let tokens = TokenProvider::new(&credentials, config.edge_base(), events.clone());
        let (registry, store) = if credentials.is_demo() {
            let mut registry = RegistryDoc::new(config.device_id.clone());
            registry.set_local_only(true);
            (registry, None)
        } else {
            let (store, registry) = LiveBackend::open(&config.data_dir, &config.device_id)?;
            (registry, Some(store))
        };
        let inner = Arc::new(ClientInner {
            workspace: WorkspaceStore::new(registry),
            events: events.clone(),
            tokens,
            attachment_cache: AttachmentCache::new(ATTACHMENT_CACHE_BYTES),
            backend: OnceLock::new(),
            sessions: Mutex::new(HashMap::new()),
            cancel: CancellationToken::new(),
            connectivity_tracker: Mutex::new(ConnectivityTracker::default()),
            connectivity: RwLock::new(Connectivity {
                state: if credentials.is_demo() {
                    ConnectivityState::Connected
                } else {
                    ConnectivityState::Reconnecting
                },
                ..Default::default()
            }),
            path_online: AtomicBool::new(true),
            path_report: tokio::sync::watch::Sender::new(None),
            started_at: tokio::time::Instant::now(),
            foreground: AtomicBool::new(true),
            synced: AtomicBool::new(false),
            harness_catalogs: Mutex::new(HashMap::new()),
            cloud_repos: Mutex::new(HashMap::new()),
            cloud_stages: Mutex::new(Default::default()),
            remote_terminals: Default::default(),
            terminals_wake: Arc::new(tokio::sync::Notify::new()),
            backgrounded_at: Mutex::new(None),
            credentials: credentials.clone(),
            config,
        });
        let backend = match &credentials {
            Credentials::Demo(options) => {
                let demo = DemoHost::new(&inner, options.clone());
                demo.seed(&inner)?;
                inner.synced.store(true, Ordering::Release);
                Backend::Demo(demo)
            }
            _ => Backend::Live(Box::new({
                crate::crash::install_panic_hook(&inner.config.data_dir, &inner.config.device_id);
                let initial_bearer = match &credentials {
                    Credentials::WorkOs { tokens, .. } => Some(tokens.access_token.clone()),
                    Credentials::Dev { user_id, org_id } => Some(if org_id.is_empty() {
                        user_id.clone()
                    } else {
                        format!("{user_id}@{org_id}")
                    }),
                    Credentials::Demo(_) => None,
                };
                crate::crash::maybe_spawn_startup_upload(
                    inner.config.data_dir.clone(),
                    inner.config.edge_base().to_owned(),
                    initial_bearer,
                );
                catalog::DiskCatalog::new(&inner.config.data_dir).warm_labels();
                inner.load_restored_dismissed();
                LiveBackend::new(
                    &inner,
                    store.ok_or_else(|| ClientError::Internal("docs store missing".into()))?,
                )
            })),
        };
        let _ = inner.backend.set(backend);
        events.start(inner.cancel.clone());
        inner.recompute_workspace();
        match inner.backend() {
            Backend::Demo(demo) => demo.start(&inner, inner.cancel.clone()),
            Backend::Live(live) => {
                live.start(&inner);
                inner.recompute_connectivity();
            }
        }
        if !inner.is_demo() {
            pacific_sync::wake::set_resting(false);
        }
        let ticker = Arc::downgrade(&inner);
        let cancel = inner.cancel.clone();
        crate::runtime::shared().spawn(async move {
            let mut interval = tokio::time::interval(TICK);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = interval.tick() => {}
                }
                let Some(inner) = ticker.upgrade() else {
                    return;
                };
                if inner.foreground.load(Ordering::Acquire) {
                    inner.tick();
                }
            }
        });
        Ok(Self { inner })
    }

    pub fn config(&self) -> &ClientConfig {
        &self.inner.config
    }

    pub fn is_demo(&self) -> bool {
        self.inner.is_demo()
    }

    pub fn device_id(&self) -> &str {
        &self.inner.config.device_id
    }

    pub fn user_id(&self) -> &str {
        self.inner.credentials.user_id()
    }

    pub fn org_id(&self) -> &str {
        self.inner.credentials.org_id()
    }

    pub fn shutdown(&self) {
        match self.inner.backend() {
            Backend::Demo(demo) => demo.stop(),
            Backend::Live(live) => {
                live.flush_registry(&self.inner);
                live.stop();
            }
        }
        self.inner.cancel.cancel();
        lock(&self.inner.sessions).clear();
        self.inner.attachment_cache.clear();
    }

    pub fn update_tokens(&self, tokens: AuthTokens) {
        self.inner.tokens.update_tokens(tokens);
    }

    pub fn workspace(&self) -> Arc<WorkspaceSnapshot> {
        self.inner.workspace.snapshot()
    }

    pub fn connectivity(&self) -> Connectivity {
        self.inner.connectivity()
    }

    pub fn session_config(&self, thread_id: &str) -> Option<ThreadConfig> {
        self.inner.workspace.thread(thread_id).and_then(|c| c.config)
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        self.workspace().search(query, limit)
    }

    fn cloud_target(&self, target: &SessionTarget) -> Option<Option<String>> {
        match target {
            SessionTarget::Project { space_id } => self.inner.workspace.state().0.spaces.iter()
                .find(|p| &p.id == space_id && pacific_proto::is_cloud_device(&p.device_id, ""))
                .map(|_| Some(space_id.clone())),
            SessionTarget::Projectless { device_id } =>
                (device_id == "cloud" || pacific_proto::is_cloud_device(device_id, "")).then_some(None),
        }
    }

    /// Create on the chosen project's device or projectless host. Cloud targets
    /// perform a network request, so call from a background thread.
    pub fn create_session(&self, new: NewSession) -> Result<String> {
        if let Some(project) = self.cloud_target(&new.target) {
            return wait_for_cloud(self.create_cloud_thread(
                project.as_deref(), new.config, new.branch, new.title, None, false,
            ));
        }
        let (state, _) = self.inner.workspace.state();
        let id = crate::new_id();
        let now = Utc::now();
        let (device_id, space_id, cwd) = match &new.target {
            SessionTarget::Project { space_id } => {
                let space = state
                    .spaces
                    .iter()
                    .find(|s| &s.id == space_id)
                    .ok_or_else(|| ClientError::NotFound(space_id.clone()))?;
                (
                    space.device_id.clone(),
                    Some(space.id.clone()),
                    new.cwd.clone().unwrap_or_else(|| space.path.clone()),
                )
            }
            SessionTarget::Projectless { device_id } => {
                let host = state
                    .devices
                    .iter()
                    .find(|d| &d.id == device_id)
                    .ok_or_else(|| ClientError::NotFound(device_id.clone()))?;
                if matches!(host.platform.as_str(), "ios" | "android" | "ipados") {
                    return Err(ClientError::InvalidArgument(
                        "that device can't host sessions".into(),
                    ));
                }
                let cwd = if host
                    .capabilities
                    .iter()
                    .any(|c| c == crate::rpc::capability::PROJECTLESS_SCRATCH_V1)
                {
                    pacific_proto::projectless::scratch_cwd(&id, now)
                } else {
                    "~".to_owned()
                };
                (device_id.clone(), None, cwd)
            }
        };
        let thread = Thread {
            id,
            device_id,
            title: new.title.filter(|t| !t.trim().is_empty()),
            archived: false,
            cwd: Some(cwd),
            branch: new.branch,
            checkout_id: None,
            source_context: None,
            config: new.config,
            last_message_preview: None,
            last_message_at: None,
            created_at: now,
            harness_session_id: None,
            harness_session_cwd: None,
            harness_session_harness: None,
            space_id,
            last_seen_at: None,
            room_gen: Some(2),
            parent_thread_id: None,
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
            labels: Vec::new(),
        };
        let id = thread.id.clone();
        self.inner.registry_write(|doc| doc.upsert_thread(&thread))?;
        Ok(id)
    }

    /// Create a coordinator on its target machine. For Cloud targets this waits
    /// for a dedicated allocation. Async clients can use `create_cloud_space`.
    pub fn create_space(&self, new: NewSpace) -> Result<String> {
        if let Some(project) = self.cloud_target(&new.target) {
            return wait_for_cloud(self.create_cloud_space(
                project.as_deref(), new.config, &new.title, new.goal,
            ));
        }
        let title: String = new.title.trim().chars().take(200).collect();
        if title.is_empty() {
            return Err(ClientError::InvalidArgument("a space needs a name".into()));
        }
        let (state, _) = self.inner.workspace.state();
        let id = crate::new_id();
        let now = Utc::now();
        let (device_id, space_id, cwd) = match &new.target {
            SessionTarget::Project { space_id } => {
                let space = state
                    .spaces
                    .iter()
                    .find(|s| &s.id == space_id)
                    .ok_or_else(|| ClientError::NotFound(space_id.clone()))?;
                (
                    space.device_id.clone(),
                    Some(space.id.clone()),
                    space.path.clone(),
                )
            }
            SessionTarget::Projectless { device_id } => {
                let host = state
                    .devices
                    .iter()
                    .find(|d| &d.id == device_id)
                    .ok_or_else(|| ClientError::NotFound(device_id.clone()))?;
                if matches!(host.platform.as_str(), "ios" | "android" | "ipados") {
                    return Err(ClientError::InvalidArgument(
                        "that device can't host spaces".into(),
                    ));
                }
                let cwd = if host
                    .capabilities
                    .iter()
                    .any(|c| c == crate::rpc::capability::PROJECTLESS_SCRATCH_V1)
                {
                    pacific_proto::projectless::scratch_cwd(&id, now)
                } else {
                    "~".to_owned()
                };
                (device_id.clone(), None, cwd)
            }
        };
        let goal = new
            .goal
            .map(|g| {
                g.trim()
                    .chars()
                    .take(pacific_proto::THREAD_GOAL_MAX_CHARS)
                    .collect::<String>()
            })
            .filter(|g| !g.is_empty());
        let thread = Thread {
            id,
            device_id,
            title: Some(title),
            archived: false,
            cwd: Some(cwd),
            branch: None,
            checkout_id: None,
            source_context: None,
            config: new.config,
            last_message_preview: None,
            last_message_at: None,
            created_at: now,
            harness_session_id: None,
            harness_session_cwd: None,
            harness_session_harness: None,
            space_id,
            last_seen_at: None,
            room_gen: Some(2),
            parent_thread_id: None,
            child_kind: None,
            sleep: None,
            host_epoch: 0,
            dormant_cloud_device_id: None,
            role: Some(pacific_proto::ThreadRole::Coordinator),
            goal,
            coordinator_id: None,
            archived_at: None,
            artifacts: Vec::new(),
            opening: true,
            root_chat_id: None,
            depth: 0,
            tree_path: None,
            isolation: None,
            stacked_on: None,
            labels: Vec::new(),
        };
        let id = thread.id.clone();
        self.inner.registry_write(|doc| doc.upsert_thread(&thread))?;
        Ok(id)
    }

    pub fn create_side_thread(&self, parent_id: &str) -> Result<String> {
        let parent = self
            .inner
            .workspace
            .thread(parent_id)
            .ok_or_else(|| ClientError::NotFound(parent_id.to_owned()))?;
        let root = parent.parent_thread_id.clone().unwrap_or_else(|| parent.id.clone());
        let mut thread = parent;
        thread.id = crate::new_id();
        if pacific_proto::is_cloud_device(&thread.device_id, "") {
            let mut body = serde_json::json!({
                "chatId": thread.id, "parentChatId": root, "childKind": "side", "placement": "fresh",
            });
            if let Some(config) = &thread.config {
                body["config"] = serde_json::json!(config);
            }
            let session = wait_for_cloud(self.start_cloud_machine(body))?;
            if session.device_id == thread.device_id {
                return Err(ClientError::HostError("Cloud did not allocate a dedicated machine.".into()));
            }
            thread.device_id = session.device_id;
            thread.cwd = session.path;
            thread.checkout_id = None;
            thread.source_context = None;
            thread.isolation = Some(pacific_proto::ThreadIsolation::Cloud);
            let owner = self.inner.workspace.thread(&root);
            thread.depth = owner.as_ref().map_or(1, |p| p.depth.saturating_add(1));
            thread.root_chat_id = Some(owner.and_then(|p| p.root_chat_id).unwrap_or_else(|| root.clone()));
        }
        thread.parent_thread_id = Some(root);
        thread.child_kind = Some(pacific_proto::ChildKind::Side);
        thread.role = None;
        thread.goal = None;
        thread.coordinator_id = None;
        thread.opening = false;
        thread.artifacts.clear();
        thread.host_epoch = 0;
        thread.dormant_cloud_device_id = None;
        thread.sleep = None;
        thread.archived_at = None;
        thread.tree_path = None;
        thread.stacked_on = None;
        thread.labels.clear();
        thread.title = None;
        thread.archived = false;
        thread.created_at = Utc::now();
        thread.last_message_at = None;
        thread.last_message_preview = None;
        thread.last_seen_at = None;
        thread.harness_session_id = None;
        thread.harness_session_cwd = None;
        thread.harness_session_harness = None;
        thread.room_gen = Some(2);
        let id = thread.id.clone();
        self.inner.registry_write(|doc| doc.upsert_thread(&thread))?;
        Ok(id)
    }

    pub async fn fork_side_thread(&self, source_id: &str) -> Result<String> {
        let source = self
            .inner
            .workspace
            .thread(source_id)
            .ok_or_else(|| ClientError::NotFound(source_id.to_owned()))?;
        let parent = source.parent_thread_id.clone().unwrap_or_else(|| source.id.clone());
        let thread_id = crate::new_id();
        let reply = self
            .inner
            .host_rpc(
                &source.device_id,
                pacific_rpc::methods::FORK_SIDE_THREAD,
                serde_json::json!({
                    "chatId": thread_id,
                    "sourceChatId": source.id,
                    "parentChatId": parent,
                }),
            )
            .await?;
        match serde_json::from_value::<Thread>(reply) {
            Ok(thread) => {
                if self.inner.workspace.thread(&thread.id).is_none() {
                    self.inner.registry_write(|doc| doc.upsert_thread(&thread))?;
                }
                Ok(thread.id)
            }
            Err(_) => Ok(thread_id),
        }
    }

    fn thread_write(
        &self,
        thread_id: &str,
        f: impl FnOnce(&mut RegistryDoc) -> std::result::Result<bool, pacific_doc::DocError>,
    ) -> Result<()> {
        if self.inner.registry_write(f)? {
            Ok(())
        } else {
            Err(ClientError::NotFound(thread_id.to_owned()))
        }
    }

    pub fn archive_session(&self, thread_id: &str) -> Result<()> {
        self.thread_write(thread_id, |doc| doc.set_thread_archived(thread_id, true))
    }

    pub fn unarchive_session(&self, thread_id: &str) -> Result<()> {
        self.thread_write(thread_id, |doc| doc.set_thread_archived(thread_id, false))
    }

    pub fn sleep_session(&self, thread_id: &str, until_ms: Option<i64>) -> Result<()> {
        let until = match until_ms {
            Some(at) => Some(
                Utc.timestamp_millis_opt(at)
                    .single()
                    .ok_or_else(|| ClientError::InvalidArgument("sleep: no such time".into()))?,
            ),
            None => None,
        };
        self.thread_write(thread_id, |doc| doc.set_thread_sleep(thread_id, until, Utc::now()))
    }

    pub async fn stop_waiting(&self, thread_id: &str) -> Result<bool> {
        let thread = self
            .inner
            .workspace
            .thread(thread_id)
            .ok_or_else(|| ClientError::NotFound(thread_id.to_owned()))?;
        let reply = self
            .inner
            .host_rpc(
                &thread.device_id,
                pacific_rpc::methods::STOP_WAITING,
                serde_json::json!({ "chatId": thread_id }),
            )
            .await?;
        Ok(reply["stopped"].as_bool().unwrap_or(false))
    }

    pub fn rename_session(&self, thread_id: &str, title: &str) -> Result<()> {
        self.thread_write(thread_id, |doc| doc.rename_thread(thread_id, title.trim()))
    }

    pub fn mark_seen(&self, thread_id: &str) {
        self.inner.mark_seen(thread_id);
    }

    pub fn set_session_config(&self, thread_id: &str, config: &ThreadConfig) -> Result<()> {
        if let Some(thread) = self.inner.workspace.thread(thread_id)
            && thread
                .config
                .as_ref()
                .is_some_and(|current| current.harness != config.harness)
            && !self
                .inner
                .host_capabilities(&thread.device_id, None)
                .provider_switch
        {
            return Err(ClientError::Unsupported(
                "This thread's computer needs a newer Pacific to switch provider.".into(),
            ));
        }
        self.thread_write(thread_id, |doc| doc.set_thread_config(thread_id, config))
    }

    pub fn delete_session(&self, thread_id: &str) -> Result<()> {
        let on_cloud = self
            .inner
            .workspace
            .thread(thread_id)
            .is_some_and(|thread| pacific_proto::is_cloud_device(&thread.device_id, ""));
        let children: Vec<String> = if on_cloud {
            let (state, _) = self.inner.workspace.state();
            state
                .threads
                .iter()
                .filter(|thread| {
                    thread.parent_thread_id.as_deref() == Some(thread_id)
                        && pacific_proto::is_cloud_device(&thread.device_id, "")
                })
                .map(|thread| thread.id.clone())
                .collect()
        } else {
            Vec::new()
        };
        self.thread_write(thread_id, |doc| doc.delete_thread(thread_id))?;
        for child in &children {
            if let Err(err) = self.thread_write(child, |doc| doc.delete_thread(child)) {
                tracing::warn!(thread = %child, error = %err, "deleting a Cloud thread's child failed");
            }
            self.forget_local_session(child);
        }
        if on_cloud {
            self.delete_cloud_machines(std::iter::once(thread_id.to_owned()).chain(children).collect());
        }
        self.forget_local_session(thread_id);
        Ok(())
    }

    fn forget_local_session(&self, thread_id: &str) {
        let core = lock(&self.inner.sessions).remove(thread_id);
        if let Some(core) = &core {
            core.close_room();
        }
        drop(core);
        if let Some(live) = self.inner.live()
            && let Err(err) = live.store.delete_snapshot(thread_id)
        {
            tracing::debug!(error = %err, "local thread snapshot delete failed");
        }
    }

    pub async fn switch_session_ref(&self, thread_id: &str, reference: RepoRef) -> Result<()> {
        let thread = self
            .inner
            .workspace
            .thread(thread_id)
            .ok_or_else(|| ClientError::NotFound(thread_id.to_owned()))?;
        let cwd = thread
            .cwd
            .clone()
            .ok_or_else(|| ClientError::InvalidArgument("session has no working folder".into()))?;
        if let Some(worktree) = reference.worktree_path.clone() {
            if worktree != cwd {
                self.inner.registry_write(|doc| {
                    doc.set_thread_cwd(thread_id, &worktree)?;
                    doc.set_thread_branch(thread_id, &reference.name)
                })?;
            }
            return Ok(());
        }
        self.switch_ref(&thread.device_id, &cwd, &reference.name)
            .await?;
        self.inner
            .registry_write(|doc| doc.set_thread_branch(thread_id, &reference.name))?;
        Ok(())
    }

    fn pin_change(&self, change: SidebarPinChange) -> Result<()> {
        if !self.workspace().pins_ready {
            return Err(ClientError::Unsupported("pins are not synced yet".into()));
        }
        self.inner
            .registry_write(|doc| doc.change_sidebar_pin(&change))
    }

    pub fn pin_session(&self, thread_id: &str) -> Result<()> {
        let after = self
            .inner
            .workspace
            .state()
            .1
            .and_then(|p| p.pinned_session_ids.last().cloned())
            .filter(|last| last != thread_id);
        self.pin_change(SidebarPinChange::Pin {
            session_id: thread_id.to_owned(),
            after,
            before: None,
        })
    }

    pub fn pin_session_at(
        &self,
        thread_id: &str,
        after: Option<String>,
        before: Option<String>,
    ) -> Result<()> {
        self.pin_change(SidebarPinChange::Pin {
            session_id: thread_id.to_owned(),
            after,
            before,
        })
    }

    pub fn unpin_session(&self, thread_id: &str) -> Result<()> {
        self.pin_change(SidebarPinChange::Unpin {
            session_id: thread_id.to_owned(),
        })
    }

    pub fn move_pin(
        &self,
        thread_id: &str,
        after: Option<String>,
        before: Option<String>,
    ) -> Result<()> {
        self.pin_change(SidebarPinChange::Move {
            session_id: thread_id.to_owned(),
            after,
            before,
        })
    }

    fn section_change(&self, change: SidebarSectionChange) -> Result<()> {
        self.pin_change(SidebarPinChange::Section { change })
    }

    pub fn create_section(&self, name: &str) -> Result<String> {
        let id = crate::new_id();
        self.section_change(SidebarSectionChange::Create {
            id: id.clone(),
            name: name.trim().to_owned(),
        })?;
        Ok(id)
    }

    pub fn rename_section(&self, section_id: &str, name: &str) -> Result<()> {
        self.section_change(SidebarSectionChange::Rename {
            id: section_id.to_owned(),
            name: name.trim().to_owned(),
        })
    }

    pub fn delete_section(&self, section_id: &str) -> Result<()> {
        self.section_change(SidebarSectionChange::Delete {
            id: section_id.to_owned(),
        })
    }

    pub fn set_section_collapsed(&self, section_id: &str, collapsed: bool) -> Result<()> {
        self.section_change(SidebarSectionChange::Collapse {
            id: section_id.to_owned(),
            collapsed,
        })
    }

    pub fn assign_section(&self, thread_id: &str, section_id: Option<String>) -> Result<()> {
        self.place_session(thread_id, section_id, None, None)
    }

    pub fn place_session(
        &self,
        thread_id: &str,
        section_id: Option<String>,
        after: Option<String>,
        before: Option<String>,
    ) -> Result<()> {
        self.section_change(SidebarSectionChange::Assign {
            session_id: thread_id.to_owned(),
            section_id,
            after,
            before,
        })
    }

    pub async fn create_project(
        &self,
        device_id: &str,
        path: &str,
        git_detected: bool,
    ) -> Result<String> {
        let (state, _) = self.inner.workspace.state();
        if let Some(existing) = state
            .spaces
            .iter()
            .find(|s| s.device_id == device_id && s.path == path)
        {
            return Ok(existing.id.clone());
        }
        let space = pacific_proto::Space {
            id: crate::new_id(),
            device_id: device_id.to_owned(),
            path: path.to_owned(),
            name: None,
            git_detected,
            git_checked_at: None,
            checkout_id: None,
            repository_id: None,
            github_repo: None,
            icon: None,
            created_at: Utc::now(),
        };
        let id = space.id.clone();
        if let Some(live) = self.inner.live() {
            let asked = live
                .relay
                .call(
                    device_id,
                    pacific_rpc::methods::MUTATE,
                    serde_json::json!({
                        "op": "createSpace",
                        "spaceId": id,
                        "deviceId": device_id,
                        "path": path,
                        "gitDetected": git_detected,
                    }),
                )
                .await;
            match asked {
                Ok(_) => {
                    for _ in 0..50 {
                        if self
                            .inner
                            .workspace
                            .state()
                            .0
                            .spaces
                            .iter()
                            .any(|s| s.id == id)
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    return Ok(id);
                }
                Err(err) => {
                    tracing::info!(error = %err, "createSpace via host failed; writing locally")
                }
            }
        }
        self.inner.registry_write(|doc| doc.upsert_space(&space))?;
        Ok(id)
    }

    pub fn rename_project(&self, space_id: &str, name: Option<&str>) -> Result<()> {
        let name = name.map(str::trim).filter(|n| !n.is_empty());
        if self
            .inner
            .registry_write(|doc| doc.rename_space(space_id, name))?
        {
            Ok(())
        } else {
            Err(ClientError::NotFound(space_id.to_owned()))
        }
    }

    pub fn delete_project(&self, space_id: &str) -> Result<()> {
        let mut cloud_threads = Vec::new();
        let deleted = self.inner.registry_write(|doc| {
            cloud_threads = doc
                .read_threads()?
                .into_iter()
                .filter(|thread| {
                    thread.space_id.as_deref() == Some(space_id)
                        && pacific_proto::is_cloud_device(&thread.device_id, "")
                })
                .map(|thread| thread.id)
                .collect();
            doc.delete_space(space_id)
        })?;
        self.delete_cloud_machines(cloud_threads);
        let mut sessions = lock(&self.inner.sessions);
        for thread_id in deleted.thread_ids {
            sessions.remove(&thread_id);
        }
        Ok(())
    }

    pub fn open_session(&self, thread_id: &str) -> Result<SessionHandle> {
        if let Some(core) = self.inner.session_core(thread_id) {
            return Ok(SessionHandle { core });
        }
        if self.inner.workspace.thread(thread_id).is_none() {
            return Err(ClientError::NotFound(thread_id.to_owned()));
        }
        let mut journaled = 0;
        let (doc, cursor, hydrated) = match self.inner.backend() {
            Backend::Demo(demo) => (demo.session_doc(thread_id)?, 0, true),
            Backend::Live(live) => {
                let local = crate::live::room::load_local(&live.store, thread_id);
                journaled = local.journaled;
                (local.doc, local.cursor, local.had_content)
            }
        };
        let core = SessionCore::new(thread_id, &self.inner, doc, cursor);
        core.set_journaled(journaled);
        let core = {
            let mut sessions = lock(&self.inner.sessions);
            sessions
                .entry(thread_id.to_owned())
                .or_insert_with(|| core.clone())
                .clone()
        };
        if hydrated {
            core.set_hydrated();
        }
        core.ensure_room(&self.inner);
        core.touch();
        core.refresh();
        let on_cloud = self
            .inner
            .workspace
            .snapshot()
            .session(thread_id)
            .is_some_and(|row| pacific_proto::is_cloud_device(&row.device_id, ""));
        if on_cloud {
            self.inner.glance_cloud_sessions();
        }
        if let Some(live) = self.inner.live()
            && core.send_state().is_some()
            && live
                .store
                .sync_job_version(thread_id, crate::live::delivery::JOB)
                .ok()
                == Some(None)
        {
            self.inner.nudge_host(thread_id);
        }
        if let Some(demo) = self.inner.demo() {
            demo.session_opened(&core);
        }
        self.inner.evict_sessions();
        Ok(SessionHandle { core })
    }

    pub fn session(&self, thread_id: &str) -> Option<SessionHandle> {
        self.inner
            .session_core(thread_id)
            .map(|core| SessionHandle { core })
    }

    pub fn close_session(&self, thread_id: &str) {
        if let Some(handle) = self.session(thread_id) {
            handle.set_view_attached(false);
        }
        self.inner.evict_sessions();
    }

    pub async fn list_harnesses(&self, device_id: &str) -> Vec<HarnessInfo> {
        if let Some(list) = catalog::harnesses_without_asking(device_id) {
            return list;
        }
        let list = match self.inner.backend() {
            Backend::Demo(demo) => {
                crate::providers::with_demo_toggles(true, demo.list_harnesses(device_id).await)
            }
            Backend::Live(live) => {
                let cache = catalog::DiskCatalog::new(&self.inner.config.data_dir);
                let reply = live
                    .relay
                    .call(
                        device_id,
                        pacific_rpc::methods::LIST_HARNESSES,
                        serde_json::json!({}),
                    )
                    .await
                    .and_then(|v| {
                        serde_json::from_value::<Vec<HarnessInfo>>(v)
                            .map_err(|e| ClientError::HostError(e.to_string()))
                    });
                match reply {
                    Ok(list) => {
                        let list: Vec<HarnessInfo> =
                            list.into_iter().filter(|h| h.id != "mock").collect();
                        cache.put_harnesses(device_id, &list);
                        list
                    }
                    Err(err) => {
                        tracing::debug!(device = %device_id, error = %err, "ListHarnesses failed; using cache");
                        cache
                            .harnesses(device_id)
                            .unwrap_or_else(catalog::fallback_harnesses)
                    }
                }
            }
        };
        lock(&self.inner.harness_catalogs).insert(device_id.to_owned(), list.clone());
        self.inner.recompute_workspace();
        for core in self.inner.cores() {
            core.recompute_composer(&self.inner);
        }
        list
    }

    pub async fn list_models(&self, device_id: &str, harness: &str) -> Vec<ModelInfo> {
        match self.inner.backend() {
            Backend::Demo(demo) => demo.list_models(harness).await,
            Backend::Live(_) if pacific_proto::is_cloud_device(device_id, "") => {
                self.cloud_models(harness).await
            }
            Backend::Live(live) => {
                let cache = catalog::DiskCatalog::new(&self.inner.config.data_dir);
                let reply = live
                    .relay
                    .call(
                        device_id,
                        pacific_rpc::methods::LIST_MODELS,
                        serde_json::json!({ "harness": harness }),
                    )
                    .await
                    .and_then(|v| {
                        serde_json::from_value::<Vec<ModelInfo>>(v)
                            .map_err(|e| ClientError::HostError(e.to_string()))
                    });
                match reply {
                    Ok(list) if !list.is_empty() => {
                        let list = catalog::normalize_models(harness, list);
                        cache.put_models(device_id, harness, &list);
                        self.inner.recompute_workspace();
                        list
                    }
                    _ => match cache.models(device_id, harness) {
                        Some(list) => {
                            catalog::learn_labels(harness, &list);
                            list
                        }
                        None => catalog::fallback_models(harness),
                    },
                }
            }
        }
    }

    pub async fn register_push_target(
        &self,
        token: &str,
        environment: &str,
        prefs: PushPrefs,
    ) -> Result<()> {
        let Some(live) = self.inner.live() else {
            return Ok(());
        };
        let url = crate::live::urls::registry_push_target(
            &live.edge,
            self.inner.credentials.org_id(),
            &self.inner.config.device_id,
        );
        let token_value = self.inner.tokens.bearer().await?;
        let body = serde_json::json!({
            "token": token,
            "environment": environment,
            "prefs": { "done": prefs.done, "input": prefs.input, "failed": prefs.failed },
        });
        let response = crate::auth::http()
            .post(url)
            .bearer_auth(token_value)
            .json(&body)
            .send()
            .await
            .map_err(|e| ClientError::Network(e.to_string()))?;
        if !response.status().is_success() {
            return Err(ClientError::HostError(format!(
                "push registration http {}",
                response.status()
            )));
        }
        Ok(())
    }

    pub async fn unregister_push_target(&self) -> Result<()> {
        let Some(live) = self.inner.live() else {
            return Ok(());
        };
        let url = crate::live::urls::registry_push_target(
            &live.edge,
            self.inner.credentials.org_id(),
            &self.inner.config.device_id,
        );
        let token_value = self.inner.tokens.bearer().await?;
        let response = crate::auth::http()
            .delete(url)
            .bearer_auth(token_value)
            .send()
            .await
            .map_err(|e| ClientError::Network(e.to_string()))?;
        if !response.status().is_success() {
            return Err(ClientError::HostError(format!(
                "push removal http {}",
                response.status()
            )));
        }
        Ok(())
    }

    pub async fn list_refs(&self, device_id: &str, repo_path: &str) -> Result<Vec<RepoRef>> {
        match self.inner.backend() {
            Backend::Demo(demo) => demo.list_refs(repo_path).await,
            Backend::Live(live) => {
                let value = live
                    .relay
                    .call(
                        device_id,
                        pacific_rpc::methods::LIST_REFS,
                        serde_json::json!({ "repoPath": repo_path }),
                    )
                    .await?;
                serde_json::from_value(value).map_err(|e| ClientError::HostError(e.to_string()))
            }
        }
    }

    pub async fn search_files(
        &self,
        device_id: &str,
        thread_id: Option<String>,
        space_id: Option<String>,
        query: &str,
    ) -> Result<Vec<pacific_proto::FileSearchMatch>> {
        match self.inner.backend() {
            Backend::Demo(_) => {
                const FILES: &[&str] = &[
                    "crates/mobile/src/layout/mod.rs",
                    "crates/mobile/src/layout/markdown.rs",
                    "crates/mobile/src/layout/rows.rs",
                    "crates/text/src/layout.rs",
                    "crates/text/src/prepare.rs",
                    "crates/markdown/src/parser.rs",
                    "apps/ios/Pacific/Transcript/TranscriptListView.swift",
                    "apps/ios/Pacific/Composer/ComposerBar.swift",
                    "docs/mobile-rewrite.md",
                    "README.md",
                ];
                let q = query.to_lowercase();
                Ok(FILES
                    .iter()
                    .filter(|p| q.is_empty() || p.to_lowercase().contains(&q))
                    .map(|p| pacific_proto::FileSearchMatch {
                        path: (*p).to_owned(),
                        is_dir: false,
                    })
                    .collect())
            }
            Backend::Live(live) => {
                let value = live
                    .relay
                    .call(
                        device_id,
                        pacific_rpc::methods::SEARCH_FILES,
                        serde_json::json!({ "query": query, "chatId": thread_id, "spaceId": space_id }),
                    )
                    .await?;
                serde_json::from_value(value).map_err(|e| ClientError::HostError(e.to_string()))
            }
        }
    }

    pub async fn list_folders(
        &self,
        device_id: &str,
        path: Option<String>,
    ) -> Result<FolderListing> {
        match self.inner.backend() {
            Backend::Demo(demo) => demo.list_folders(device_id, path).await,
            Backend::Live(live) => {
                let params = match path.filter(|p| !p.is_empty()) {
                    Some(path) => serde_json::json!({ "path": path }),
                    None => serde_json::json!({}),
                };
                let value = live
                    .relay
                    .call(device_id, pacific_rpc::methods::LIST_FOLDERS, params)
                    .await?;
                serde_json::from_value(value).map_err(|e| ClientError::HostError(e.to_string()))
            }
        }
    }

    pub async fn switch_ref(&self, device_id: &str, repo_path: &str, ref_name: &str) -> Result<()> {
        match self.inner.backend() {
            Backend::Demo(demo) => demo.switch_ref(repo_path, ref_name).await,
            Backend::Live(live) => live
                .relay
                .call(
                    device_id,
                    pacific_rpc::methods::SWITCH_REF,
                    serde_json::json!({ "repoPath": repo_path, "refName": ref_name }),
                )
                .await
                .map(|_| ()),
        }
    }

    pub async fn create_worktree(
        &self,
        device_id: &str,
        space_id: &str,
        repo_path: &str,
        branch: &str,
    ) -> Result<String> {
        match self.inner.backend() {
            Backend::Demo(demo) => demo.create_worktree(repo_path, branch).await,
            Backend::Live(live) => {
                let mut params = serde_json::json!({ "repoPath": repo_path, "branch": branch });
                if !space_id.is_empty() {
                    params["spaceId"] = serde_json::Value::String(space_id.to_owned());
                }
                let value = live
                    .relay
                    .call(device_id, pacific_rpc::methods::CREATE_WORKTREE, params)
                    .await?;
                value
                    .get("path")
                    .and_then(|p| p.as_str())
                    .map(str::to_owned)
                    .ok_or_else(|| ClientError::HostError("CreateWorktree returned no path".into()))
            }
        }
    }

    pub async fn upload_attachment(
        &self,
        device_id: &str,
        name: &str,
        data: Vec<u8>,
        progress: Option<ProgressFn>,
    ) -> Result<String> {
        if data.len() > attachments::MAX_ATTACHMENT_BYTES {
            return Err(ClientError::InvalidArgument(format!(
                "{name} is larger than 24 MB"
            )));
        }
        match self.inner.backend() {
            Backend::Demo(demo) => {
                demo.upload(&self.inner, device_id, name, data, progress)
                    .await
            }
            Backend::Live(live) => {
                let upload_id = crate::new_id();
                let file_name = attachments::upload_file_name(name);
                let path = live
                    .relay
                    .upload(device_id, &upload_id, &file_name, &data, progress)
                    .await?;
                self.inner
                    .attachment_cache
                    .put(device_id, &path, Arc::new(data));
                Ok(path)
            }
        }
    }

    pub async fn read_attachment(&self, device_id: &str, path: &str) -> Result<Arc<Vec<u8>>> {
        if let Some(hit) = self.inner.attachment_cache.get(device_id, path) {
            return Ok(hit);
        }
        let bytes = match self.inner.backend() {
            Backend::Demo(demo) => demo.read_attachment(path)?,
            Backend::Live(live) => Arc::new(live.relay.read_attachment(device_id, path).await?),
        };
        self.inner
            .attachment_cache
            .put(device_id, path, bytes.clone());
        Ok(bytes)
    }

    pub fn set_network_online(&self, online: bool) {
        let was = self.inner.path_online.swap(online, Ordering::AcqRel);
        self.inner.path_report.send_if_modified(|path| {
            let changed = *path != Some(online);
            *path = Some(online);
            changed
        });
        if !self.inner.is_demo() {
            pacific_sync::wake::set_path_online(online);
        }
        if was != online {
            self.inner.recompute_connectivity();
            if online && let Some(live) = self.inner.live() {
                live.kick();
                self.kick_rooms();
            }
            if online {
                self.network_path_changed();
            }
        }
    }

    pub fn network_path_changed(&self) {
        if let Some(live) = self.inner.live() {
            if let Some(direct) = live.direct() {
                direct.network_changed();
            }
            live.kick();
            self.kick_rooms();
        }
        self.inner.terminals_wake.notify_waiters();
    }

    pub fn warm_direct(&self, thread_id: &str) {
        if let (Some(direct), Ok(device)) = (
            self.inner.live().and_then(|live| live.direct()),
            self.thread_host(thread_id),
        ) {
            direct.warm(&device);
        }
    }

    pub fn on_foreground(&self) {
        self.inner.foreground.store(true, Ordering::Release);
        if !self.inner.is_demo() {
            pacific_sync::wake::set_resting(false);
        }
        if let Some(direct) = self.inner.live().and_then(|live| live.direct()) {
            direct.rest(false);
        }
        let away = lock(&self.inner.backgrounded_at)
            .take()
            .map(|at| at.elapsed())
            .unwrap_or_default();
        if let Some(direct) = self.inner.live().and_then(|live| live.direct()) {
            direct.foreground(away);
        }
        self.inner.terminals_wake.notify_waiters();
        if let Some(live) = self.inner.live() {
            live.kick();
            live.probe_health();
            self.kick_rooms();
            if away >= SUSPENSION_CUTS_SOCKETS {
                for core in self.inner.cores() {
                    if core.view_attached()
                        && let Some(room) = core.room()
                    {
                        room.redial();
                    }
                }
            }
            live.relay.clear_unsupported();
            self.inner.reconcile_change_request_watches();
        }
        self.inner.tick();
    }

    pub fn on_background(&self) {
        self.inner.foreground.store(false, Ordering::Release);
        *lock(&self.inner.backgrounded_at) = Some(std::time::Instant::now());
        if let Some(live) = self.inner.live() {
            live.relay.stop_watches();
            live.flush_registry(&self.inner);
            for core in self.inner.cores() {
                core.flush();
                core.refresh_relay(&self.inner);
            }
        }
    }

    pub fn on_background_idle(&self) {
        if self.inner.is_demo() || self.inner.foreground.load(Ordering::Acquire) {
            return;
        }
        pacific_sync::wake::set_resting(true);
        if let Some(live) = self.inner.live() {
            live.relay.release();
            if let Some(direct) = live.direct() {
                direct.rest(true);
            }
        }
    }

    fn kick_rooms(&self) {
        for core in self.inner.cores() {
            if let Some(room) = core.room() {
                room.kick();
            }
        }
    }

    pub fn preload_sessions(&self) {
        let workspace = self.workspace();
        let front = &workspace.front;
        let candidates = front
            .pinned
            .iter()
            .chain(front.sections.iter().flat_map(|s| s.sessions.iter()))
            .chain(front.spaces.iter())
            .chain(front.recent.iter())
            .filter(|row| row.room_gen >= 2);
        for row in candidates.take(PRELOAD_CAP) {
            if self.inner.session_core(&row.id).is_none() {
                let _ = self.open_session(&row.id);
            }
        }
    }

    pub fn open_session_ids(&self) -> Vec<String> {
        let mut cores = self.inner.cores();
        cores.sort_by_key(|c| std::cmp::Reverse(c.touched_ms()));
        cores.iter().map(|c| c.thread_id.clone()).collect()
    }
}

pub(crate) fn ms(at: i64) -> chrono::DateTime<Utc> {
    Utc.timestamp_millis_opt(at)
        .single()
        .unwrap_or_else(Utc::now)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushPrefs {
    pub done: bool,
    pub input: bool,
    pub failed: bool,
}

fn newly_fresh(before: &HashMap<String, i64>, after: &HashMap<String, i64>, now: i64) -> Vec<String> {
    let fresh = |at: i64| now - at < crate::connectivity::PRESENCE_FRESH_MS;
    after
        .iter()
        .filter(|(device, at)| fresh(**at) && !before.get(*device).is_some_and(|b| fresh(*b)))
        .map(|(device, _)| device.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_counts_as_back_only_when_it_turns_fresh() {
        let fresh = crate::connectivity::PRESENCE_FRESH_MS;
        let now = 10 * fresh;
        let before = HashMap::from([("stale".to_string(), now - 2 * fresh), ("up".to_string(), now - 1)]);
        let after = HashMap::from([
            ("stale".to_string(), now),
            ("up".to_string(), now),
            ("new".to_string(), now),
            ("old".to_string(), now - 2 * fresh),
        ]);
        let mut back = newly_fresh(&before, &after, now);
        back.sort();
        assert_eq!(back, vec!["new".to_string(), "stale".to_string()]);
    }

    #[test]
    fn demo_replica_is_local_only_and_never_queues() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClientConfig::new("https://edge.invalid", dir.path());
        config.device_id = "ios-test".into();
        let client = Client::new(
            config,
            Credentials::Demo(Default::default()),
            Arc::new(crate::events::NullListener),
        )
        .unwrap();
        let thread_id = client
            .inner
            .workspace
            .mutate(|doc| doc.read_threads())
            .unwrap()
            .into_iter()
            .find(|c| c.parent_thread_id.is_none())
            .expect("seeded thread")
            .id;
        for i in 0..20 {
            client
                .rename_session(&thread_id, &format!("title {i}"))
                .unwrap();
        }
        let (pending, title) = client.inner.workspace.mutate(|doc| {
            (
                doc.pending_len(),
                doc.thread(&thread_id).unwrap().unwrap().title,
            )
        });
        assert_eq!(pending, 0);
        assert_eq!(title.as_deref(), Some("title 19"));
    }

    #[tokio::test]
    async fn cloud_spaces_and_side_threads_have_private_machines() {
        let dir = tempfile::tempdir().unwrap();
        let client = Client::new(
            ClientConfig::new("https://edge.invalid", dir.path()),
            Credentials::Demo(Default::default()),
            Arc::new(crate::events::NullListener),
        ).unwrap();
        let project = client.create_cloud_project(&client.github_repos(None).await.unwrap()[0].full_name).await.unwrap();
        for target in [SessionTarget::Project { space_id: project }, SessionTarget::Projectless { device_id: "cloud".into() }] {
            let id = client.create_space(NewSpace {
                title: " Test ".into(), target, goal: Some(" Ship ".into()), config: None,
            }).unwrap();
            let space = client.inner.workspace.thread(&id).unwrap();
            assert!(space.is_coordinator() && space.opening);
            assert_eq!(space.goal.as_deref(), Some("Ship"));
            assert!(client.workspace().front.spaces.iter().any(|s| s.id == id));
            let side = client.create_side_thread(&id).unwrap();
            let side = client.inner.workspace.thread(&side).unwrap();
            assert_ne!(side.device_id, space.device_id);
            assert!(side.role.is_none() && !side.opening && side.coordinator_id.is_none());
            assert_eq!(side.parent_thread_id.as_deref(), Some(id.as_str()));
            assert_eq!(side.depth, 1);
            assert_eq!(side.root_chat_id.as_deref(), Some(id.as_str()));
            assert_eq!(side.isolation, Some(pacific_proto::ThreadIsolation::Cloud));
        }
    }

    #[test]
    fn create_space_writes_an_opening_coordinator_in_spaces_list() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClientConfig::new("https://edge.invalid", dir.path());
        config.device_id = "ios-test".into();
        let client = Client::new(
            config,
            Credentials::Demo(Default::default()),
            Arc::new(crate::events::NullListener),
        )
        .unwrap();
        let project = client
            .workspace()
            .projects
            .iter()
            .find(|p| !p.is_cloud)
            .expect("local project")
            .id
            .clone();
        let id = client
            .create_space(NewSpace {
                target: SessionTarget::Project { space_id: project },
                title: "Mobile Polish".into(),
                goal: Some("Keep iOS and Android calm".into()),
                config: None,
            })
            .unwrap();
        let ws = client.workspace();
        let space = ws.front.spaces.iter().find(|r| r.id == id).expect("in spaces");
        assert!(space.is_space);
        assert_eq!(space.title, "Mobile Polish");
        assert_eq!(space.goal.as_deref(), Some("Keep iOS and Android calm"));
        assert!(!ws.front.recent.iter().any(|r| r.id == id), "never mixed into threads");
        let stored = client.inner.workspace.thread(&id).unwrap();
        assert!(stored.opening, "host engine sees opening=true and greets first");
        assert!(stored.is_coordinator());
    }
}
