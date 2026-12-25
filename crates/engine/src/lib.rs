use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
pub use pacific_proto::{EngineInfo, HarnessId, WorkspaceScope};
use pacific_rpc::{RpcError, RpcReply, RpcService, methods};

use pacific_sync::DocsStore;

pub mod acp_registry;
pub mod agent_accounts;

pub fn build_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let built = std::env::current_exe()
            .and_then(std::fs::metadata)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        format!("{}.{built}", env!("PACIFIC_GIT_COMMIT"))
    })
}

/// Canonical SHA-256 digest of the built-in plugins and SDK inventory embedded
/// into this engine binary at compile time (`crates/engine/build.rs`).
pub fn builtin_plugins_digest() -> &'static str {
    plugins::EMBEDDED_BUILTIN_PLUGINS_DIGEST
}
pub mod auth;
mod change_request_store;
pub mod change_requests;
mod thread2_checkpoint;
pub mod thread2_host;
mod thread_persistence;
mod cloud_accounts;
pub mod cloud_client;
pub mod cloud_disk;
pub mod cloud_hooks;
pub mod commands;
pub mod commit_credit;
pub mod coordination;
pub mod delegation;
pub mod credentials;
pub mod deferred;
pub mod desktop_notify;
pub mod device_stats;
pub mod diff_sync;
pub mod doc_host;
mod fs_watch;
mod git_tree;
pub mod handoff;
pub mod harness_updates;
pub(crate) mod home_index;
mod http_error;
pub mod instance_lock;
pub mod local_import;
pub mod keep_running;
pub mod heap;
pub mod managed;
pub mod mcp_servers;
mod hosted_models;
mod model_catalogs;
pub mod model_publish;
pub mod opening;
mod plugin_agents;
pub mod plugins;
pub mod profile;
pub mod project_actions;
pub mod registry;
pub mod remote_terminals;
pub mod repos;
pub mod rpc;
pub mod run_journal;
pub mod runner;
pub mod wake_trace;
pub mod wake_update;
pub mod self_schedule;
pub mod sign_in_catalog;
pub mod sessions;
pub mod source_control;
mod space_turn;
pub mod spaces;
pub mod terminals;
pub mod titles;
pub mod tool_output;
mod transcript_history;
mod update_trial;
pub mod uploads;
pub mod voice;
pub mod workspace_files;
pub mod workspace_host;
pub mod workspace_search;
mod worktree_settings;
pub mod search_index;
pub mod thread_reader;
pub mod tree_governance;
pub mod worktree_isolation;
pub mod artifacts;
pub mod tree_board;
pub mod telemetry;
pub mod memory;
pub mod coordinators;
pub mod verifier;
pub mod meta_harness_rpc;

pub use agent_accounts::{AgentAccounts, AgentAccountsConfig};
pub use auth::{
    Auth, AuthConfig, AuthState, AuthUser, OrgMembership, ScreenHint, SignInOptions,
};
pub use change_requests::{ChangeRequestCacheKey, CheckoutChangeRequests};
pub use diff_sync::{
    CheckoutDiffSync, DiffFileTextPair, DiffSidecar, DiffSnapshot, TreeSnapshot, TurnSnapshot,
    capture_commit_diff, capture_diff, capture_diff_against, capture_turn_diff,
    discard_working_tree, merge_base, read_diff_file_text, snapshot_tree, working_diff_base,
};
pub use doc_host::{ThreadDocHandle, DocHost, DocHostConfig, EdgeConfig};
pub use instance_lock::InstanceLock;
pub use mcp_servers::McpServers;
pub use meta_harness_rpc::MetaHarnessServices;
pub use profile::EngineProfile;
pub use project_actions::ProjectActionsStore;
pub use registry::{HarnessDescriptor, HarnessRegistry, default_registry};
pub use repos::{CheckoutIdentity, Repos, worktree_branch_from_title};
pub use rpc::EngineRpc;
pub use run_journal::{JournalError, RunJournal};
pub use sessions::{JournaledEvent, SessionsEngine, SteerOutcome};
pub use source_control::{
    BranchHeadContext, ChangeRequestError, ChangeRequestProvider, ChangeRequestResolution,
    ChangeRequestResolver, CheckoutChangeRequestLookup, CheckoutSourceContext, GitHubCli,
    GitRemote, parse_git_remote,
};
pub use spaces::SpacesSync;
pub use terminals::Terminals;
pub use titles::TitleGenerator;
pub use uploads::{AttachmentChunk, Uploads};
pub use workspace_files::WorkspaceFiles;
pub use workspace_host::{
    DEFAULT_ORG_ID, DEFAULT_USER_ID, WORKSPACE_DOC_ID, WorkspaceHost, WorkspaceHostConfig,
};
pub use workspace_search::WorkspaceSearch;
pub use pacific_preview::Scope as PreviewScope;

pub(crate) const LEGACY_UNKNOWN_DEVICE_NAME: &str = "unknown-device";

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Token(#[from] pacific_rpc::TokenError),
    #[error("doc: {0}")]
    Doc(#[from] pacific_doc::DocError),
    #[error("journal: {0}")]
    Journal(#[from] run_journal::JournalError),
    #[error("store: {0}")]
    Store(#[from] pacific_sync::StoreError),
    #[error("harness: {0}")]
    Harness(#[from] pacific_harness::HarnessError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub data_dir: PathBuf,
    pub edge_url: String,
    pub edge_token: Option<String>,
    pub ipc_port: u16,
    pub default_harness: HarnessId,
    pub org_id: Option<String>,
    pub workos_client_id: Option<String>,
}

pub struct EngineCore {
    pub sessions: SessionsEngine,
    pub doc_host: DocHost,
    pub workspace: WorkspaceHost,
    pub registry: Arc<HarnessRegistry>,
    pub repos: Repos,
    pub workspace_files: WorkspaceFiles,
    pub terminals: Terminals,
    pub commands: commands::Commands,
    pub remote_terminals: remote_terminals::RemoteTerminals,
    pub project_actions: ProjectActionsStore,
    pub previews: pacific_preview::PreviewService,
    pub change_requests: CheckoutChangeRequests,
    pub diff_sync: CheckoutDiffSync,
    pub spaces_sync: SpacesSync,
    pub uploads: Uploads,
    pub agent_accounts: AgentAccounts,
    pub harness_updates: harness_updates::HarnessUpdateCoordinator,
    pub device_id: String,
    pub viewport_focus: desktop_notify::ViewportFocus,
    pub local_import: Option<local_import::LocalImporter>,
    pub plugins: plugins::Plugins,
    pub mcp_servers: Arc<mcp_servers::McpServers>,
    pub meta_harness: MetaHarnessServices,
    workspace_scope: WorkspaceScope,
    auth: std::sync::Mutex<Option<Auth>>,
    links: std::sync::Mutex<Option<Arc<pacific_rpc::LinkCache>>>,
    updater: std::sync::Mutex<Option<pacific_update::Updater>>,
    updater_wake: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    cloud: std::sync::Mutex<Option<runner::CloudRunner>>,
    cloud_preview_cancel: std::sync::Mutex<Option<tokio_util::sync::CancellationToken>>,
    cloud_preview_paused: Arc<std::sync::atomic::AtomicBool>,
    cloud_preview_resume: Arc<tokio::sync::Notify>,
    _agent_ledger: pacific_harness::process::registry::Attachment,
    _instance_lock: InstanceLock,
}

impl EngineCore {
    pub fn assemble(
        data_dir: &Path,
        registry: Arc<HarnessRegistry>,
        default_harness: HarnessId,
        edge: Option<EdgeConfig>,
    ) -> Result<Self, EngineError> {
        let org_id = env_or("PACIFIC_ORG_ID", DEFAULT_ORG_ID);
        let user_id = env_or("PACIFIC_USER_ID", DEFAULT_USER_ID);
        let profile = EngineProfile::development(data_dir, &org_id, &user_id);
        Self::assemble_with_profile(profile, registry, default_harness, edge)
    }

    pub fn assemble_with_identity(
        data_dir: &Path,
        registry: Arc<HarnessRegistry>,
        default_harness: HarnessId,
        edge: Option<EdgeConfig>,
        org_id: &str,
        user_id: &str,
    ) -> Result<Self, EngineError> {
        let profile = EngineProfile::synced(data_dir, org_id, user_id);
        Self::assemble_with_profile(profile, registry, default_harness, edge)
    }

    pub fn assemble_with_profile(
        profile: EngineProfile,
        registry: Arc<HarnessRegistry>,
        default_harness: HarnessId,
        edge: Option<EdgeConfig>,
    ) -> Result<Self, EngineError> {
        let data_dir = profile.device_root();
        std::fs::create_dir_all(data_dir)?;
        let lock = InstanceLock::acquire(data_dir)?;
        Self::assemble_with_profile_locked(profile, registry, default_harness, edge, lock)
    }

    pub fn assemble_with_profile_locked(
        profile: EngineProfile,
        registry: Arc<HarnessRegistry>,
        default_harness: HarnessId,
        edge: Option<EdgeConfig>,
        lock: InstanceLock,
    ) -> Result<Self, EngineError> {
        let data_dir = profile.device_root();
        std::fs::create_dir_all(data_dir)?;
        update_trial::refuse_mid_update(data_dir)?;
        let agent_ledger = pacific_harness::process::registry::attach(data_dir);
        pacific_harness::process::registry::sweep_in_background(data_dir);
        let legacy_uploads_root = profile.claim_legacy_uploads_root()?;
        let device_id = load_or_create_device_id(data_dir)?;
        registry.load_prefs(data_dir);
        let store = Arc::new(DocsStore::open(profile.store_root())?);
        if store.recovery().is_some() {
            runner::note_store_recovered(chrono::Utc::now().timestamp_millis());
        }
        let store_for_import = store.clone();
        let journal = Arc::new(RunJournal::open(profile.store_root().join("journals"))?);
        let sessions = SessionsEngine::new(device_id.clone(), journal, registry.clone());
        sessions.set_delegations(delegation::Delegations::open(profile.store_root()));
        let meta_harness = MetaHarnessServices::open(profile.store_root())?;
        sessions.set_meta_harness(meta_harness.clone());
        let doc_host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: device_id.clone(),
                default_harness,
                edge: edge.clone(),
            },
        );
        let holds_work = pacific_update::transaction::in_trial() || wake_update::armed();
        if holds_work {
            doc_host.hold_work();
        }
        let workspace = WorkspaceHost::open(
            store,
            WorkspaceHostConfig {
                device_id: device_id.clone(),
                device_name: local_device_name(&device_id),
                platform: runner::device_platform(),
                org_id: profile.org_id().to_string(),
                user_id: profile.user_id().to_string(),
                edge: edge.clone(),
                local_only: matches!(profile.scope(), WorkspaceScope::Local),
            },
        )?;
        doc_host.set_workspace(workspace.clone());
        if runner::is_cloud_platform() {
            let workspace = workspace.clone();
            registry.follow_cloud_choices(move |harness| workspace.cloud_agent_choices(harness));
        }
        doc_host.set_sessions(sessions.clone());
        sessions.follow_thread_deletions(workspace.watch_threads());
        let plugins = plugins::Plugins::new(data_dir, &device_id);
        plugins.set_workspace(workspace.clone());
        {
            let (workspace, device_id) = (workspace.clone(), device_id.clone());
            plugins.set_folders(move || {
                let threads = workspace.read_threads().unwrap_or_default();
                let spaces = workspace.read_spaces().unwrap_or_default();
                let mut folders: Vec<String> = threads
                    .into_iter()
                    .filter(|c| c.device_id == device_id)
                    .filter_map(|c| c.cwd)
                    .chain(spaces.into_iter().filter(|s| s.device_id == device_id).map(|s| s.path))
                    .filter(|f| !f.is_empty())
                    .collect();
                folders.sort();
                folders.dedup();
                folders
            });
        }
        let viewport_focus = desktop_notify::ViewportFocus::default();
        {
            let (data_dir, focus) = (data_dir.to_path_buf(), viewport_focus.clone());
            plugins.set_notifier(move |source, title, body, session| {
                let title: String = title.lines().next().unwrap_or_default().trim().chars().take(120).collect();
                desktop_notify::post_for(&data_dir, &focus, source, &title, body, session).to_owned()
            });
        }
        if let Some(edge) = edge.as_ref().filter(|_| !runner::is_cloud_platform()) {
            plugins.set_directory(Arc::new(plugins::keys::EdgeDirectory::new(
                &edge.url,
                edge.token.clone(),
            )));
        }
        sessions.set_plugins(plugins.clone());
        let mcp_servers = mcp_servers::McpServers::new(&profile, data_dir, &device_id, edge.as_ref());
        sessions.set_mcp_servers(mcp_servers.clone());
        if let Some(bin_dir) = managed::ensure_cli_shim(data_dir) {
            pacific_harness::set_pacific_cli_bin_dir(bin_dir);
            sessions.set_cli_shim_ready(true);
        } else {
            sessions.set_cli_shim_ready(false);
        }
        sessions.set_doc_host(doc_host.clone());
        if !holds_work {
            match sessions.recover_stale() {
                Ok(0) => {}
                Ok(recovered) => tracing::info!(recovered, "stale sessions recovered on boot"),
                Err(err) => tracing::error!(error = %err, "stale-session recovery failed"),
            }
            doc_host.boot_recovery_finished();
        }
        doc_host.spawn_transcript_salvage(profile.store_root().join("journals"));
        let repos = Repos::new(data_dir, &device_id);
        sessions.set_scratch_root(repos.scratch_root());
        doc_host.set_repos(repos.clone());
        let change_requests = CheckoutChangeRequests::start(repos.clone(), &device_id);
        let workspace_files = WorkspaceFiles::with_cloud_checkout(
            repos.clone(),
            workspace.clone(),
            device_id.clone(),
            runner::session().and_then(|session| {
                Some(workspace_files::CloudCheckout {
                    path: std::path::PathBuf::from(session.path.clone()?),
                    thread_id: session.thread_id.clone(),
                })
            }),
        );
        let terminals = Terminals::new();
        sessions.track_terminal_activity(terminals.clone(), workspace.clone());
        delegation::Supervisor {
            tasks: sessions.delegations(),
            sessions: sessions.clone(),
            doc_host: doc_host.clone(),
            workspace: workspace.clone(),
        }
        .spawn();
        opening::Opener {
            sessions: sessions.clone(),
            doc_host: doc_host.clone(),
            workspace: workspace.clone(),
        }
        .spawn();
        let commands = commands::Commands::default();
        commands.follow_threads(workspace.watch_threads());
        let project_actions = ProjectActionsStore::open(profile.store_root())?;
        doc_host.set_project_action_runtime(project_actions.clone(), terminals.clone());
        let previews = pacific_preview::PreviewService::new(
            profile.store_root().join("previews.json"),
            device_id.clone(),
            local_device_name(&device_id),
        )
        .map_err(|e| EngineError::Other(e.to_string()))?;
        previews.serve_streams(
            terminals::link::SERVICE_PREFIX,
            Arc::new(terminals::link::Service::new(terminals.clone())),
        );
        let uploads = Uploads::from_root_with_fallback(
            profile.uploads_root(),
            legacy_uploads_root.as_deref(),
        );
        if profile.scope() != WorkspaceScope::Local
            && let Some(root) =
                local_import::marker_grants_read_root(data_dir, profile.org_id(), profile.user_id())
        {
            uploads.add_read_only_root(&root);
        }
        doc_host.set_uploads(uploads.clone());
        let agent_accounts_config = AgentAccountsConfig::detect(data_dir);
        let codex_home = if runner::is_cloud_platform() {
            credentials::managed_codex_home(data_dir)
        } else {
            agent_accounts_config.codex_home.clone()
        };
        sessions.set_generated_images(uploads.clone(), codex_home.join("generated_images"));
        let local_import = (profile.scope() == WorkspaceScope::Synced).then(|| {
            local_import::LocalImporter::new(
                data_dir,
                &device_id,
                profile.org_id(),
                profile.user_id(),
                store_for_import.clone(),
                profile.store_root().join("journals"),
                workspace.clone(),
                uploads.clone(),
            )
        });
        let agent_accounts =
            AgentAccounts::with_callback_routes(agent_accounts_config, previews.callback_routes());
        registry.set_account_environment(Arc::new(agent_accounts::PinRunEnvironment(
            agent_accounts.clone(),
        )));
        {
            let agents = plugins.agents().clone();
            agent_accounts.set_pin_hook(Arc::new(move |harness, thread| {
                let agents = agents.clone();
                Box::pin(async move { agents.preparing(harness, &thread).await })
            }));
        }
        plugins.agents().set_host(Arc::new(plugin_agents::EngineAgentHost {
            accounts: agent_accounts.clone(),
            registry: registry.clone(),
            data_dir: repos.data_dir().to_path_buf(),
            workspace: workspace.clone(),
            sessions: sessions.clone(),
            doc_host: doc_host.clone(),
            default_harness,
        }));
        plugins.follow_agents(
            agent_accounts.watch_snapshots(),
            sessions.watch_sessions(),
            workspace.watch_threads(),
        );
        acp_registry::start(data_dir, &registry);
        let harness_updates =
            harness_updates::HarnessUpdateCoordinator::new(data_dir, registry.clone());
        harness_updates.start();
        sessions.set_titles(TitleGenerator::new(
            workspace.clone(),
            registry.clone(),
            repos.clone(),
        ));
        let diff_sync = CheckoutDiffSync::start(repos.clone(), workspace.clone(), &device_id, edge);
        let turn_diff = diff_sync.clone();
        sessions.set_turn_listener(Arc::new(move |thread_id, cwd| {
            turn_diff.note_turn_start(thread_id, cwd);
        }));
        let spaces_sync = SpacesSync::start(repos.clone(), workspace.clone(), &device_id);
        plugins.start();
        Ok(Self {
            sessions,
            doc_host,
            workspace,
            registry,
            repos,
            workspace_files,
            terminals,
            commands,
            remote_terminals: Default::default(),
            project_actions,
            previews,
            change_requests,
            diff_sync,
            spaces_sync,
            uploads,
            agent_accounts,
            harness_updates,
            device_id,
            local_import,
            plugins,
            mcp_servers,
            meta_harness,
            workspace_scope: profile.scope(),
            auth: std::sync::Mutex::new(None),
            links: std::sync::Mutex::new(None),
            updater: std::sync::Mutex::new(None),
            updater_wake: std::sync::Mutex::new(None),
            cloud: std::sync::Mutex::new(None),
            cloud_preview_cancel: std::sync::Mutex::new(None),
            cloud_preview_paused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cloud_preview_resume: Arc::new(tokio::sync::Notify::new()),
            viewport_focus,
            _agent_ledger: agent_ledger,
            _instance_lock: lock,
        })
    }

    pub fn workspace_scope(&self) -> WorkspaceScope {
        self.workspace_scope
    }

    pub fn meta_harness(&self) -> &MetaHarnessServices {
        &self.meta_harness
    }

    pub fn update_quiescence(&self, cloud: bool) -> pacific_update::QuiescentCheck {
        let sessions = self.sessions.clone();
        let terminals = self.terminals.clone();
        let commands = self.commands.clone();
        let doc_host = cloud.then(|| self.doc_host.clone());
        Arc::new(move || {
            !sessions.any_active()
                && !terminals.any_open()
                && commands.running() == 0
                && !doc_host.as_ref().is_some_and(DocHost::has_waiting_commands)
        })
    }

    pub fn set_auth(&self, auth: Auth) {
        self.plugins.attach_auth(auth.clone());
        self.mcp_servers.attach_auth(auth.clone());
        *self
            .auth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(auth);
    }

    pub fn auth(&self) -> Auth {
        let mut slot = self
            .auth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.get_or_insert_with(|| {
            let dev_user = std::env::var("PACIFIC_EDGE_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "dev-user".into());
            let mut config = AuthConfig::new("http://localhost:27640", std::env::temp_dir());
            config.dev_user_id = dev_user;
            Auth::new(config)
        })
        .clone()
    }

    pub fn set_links(&self, links: Arc<pacific_rpc::LinkCache>) {
        self.doc_host.set_links(links.clone());
        self.plugins.set_links(links.clone());
        *self
            .links
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(links);
    }

    pub fn links(&self) -> Option<Arc<pacific_rpc::LinkCache>> {
        self.links
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_updater_wake(&self, handle: tokio::task::JoinHandle<()>) {
        *self
            .updater_wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
    }

    pub fn set_updater(&self, updater: pacific_update::Updater) {
        *self
            .updater
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(updater);
    }

    pub fn updater(&self) -> Option<pacific_update::Updater> {
        self.updater
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub async fn dial_device(
        &self,
        device_id: &str,
    ) -> Result<Arc<pacific_rpc::RpcClient>, EngineError> {
        let links = self
            .links()
            .ok_or_else(|| EngineError::Other("peer links unavailable (offline)".into()))?;
        links
            .client(device_id)
            .await
            .map_err(|e| EngineError::Other(e.to_string()))
    }

    pub fn start_host_relay(&self, edge_url: &str) -> pacific_rpc::HostRelay {
        let auth = self.auth();
        let mut config =
            pacific_rpc::HostRelayConfig::new(edge_url, self.device_id.clone(), Arc::new(auth));
        if runner::is_cloud_platform() {
            config.max_jitter = std::time::Duration::from_millis(100);
            config.on_connected = Some(Arc::new(|| wake_trace::mark(wake_trace::Stage::Relay)));
        }
        let doc_host = self.doc_host.clone();
        let on_nudge: pacific_rpc::NudgeHandler = Arc::new(move |thread_id: String| {
            wake_trace::mark(wake_trace::Stage::Nudge);
            match doc_host.enqueue_wakeup(&thread_id) {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!(thread = %thread_id, %err, "nudge: durable admission failed; withholding ACK");
                    false
                }
            }
        });
        let mut service: Arc<dyn RpcService> = self.rpc_service();
        if let Some(activity) = self.relay_activity() {
            service = activity.wrap(service);
        }
        pacific_rpc::HostRelay::spawn(config, service, on_nudge)
    }

    pub fn rpc_service(&self) -> Arc<EngineRpc> {
        let mut rpc = EngineRpc::new(
            self.sessions.clone(),
            self.doc_host.clone(),
            self.workspace.clone(),
            self.registry.clone(),
            self.repos.clone(),
            self.workspace_files.clone(),
            self.terminals.clone(),
            self.project_actions.clone(),
            self.change_requests.clone(),
            self.diff_sync.clone(),
            self.uploads.clone(),
            self.agent_accounts.clone(),
            self.workspace_scope,
        )
        .with_auth(self.auth())
        .with_previews(self.previews.clone())
        .with_remote_terminals(self.remote_terminals.clone())
        .with_commands(self.commands.clone())
        .with_harness_updates(self.harness_updates.clone())
        .with_viewport_focus(self.viewport_focus.clone())
        .with_plugins(self.plugins.clone())
        .with_mcp_servers(self.mcp_servers.clone())
        .with_meta_harness(self.meta_harness.clone());
        if let Some(links) = self.links() {
            rpc = rpc.with_links(links);
        }
        if let Some(updater) = self.updater() {
            rpc = rpc.with_updater(updater);
        }
        if let Some(importer) = self.local_import.clone() {
            rpc = rpc.with_local_import(importer);
        }
        if let Some(broker) = self.credentials() {
            rpc = rpc.with_credentials(broker);
        }
        Arc::new(rpc)
    }

    pub fn park_edge(&self) {
        self.cloud_preview_paused
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(links) = self.links() {
            links.disconnect_all();
        }
        self.doc_host.disconnect_edge();
        self.workspace.disconnect_edge();
    }

    pub fn reconnect_edge(&self) {
        self.cloud_preview_paused
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.cloud_preview_resume.notify_waiters();
        self.workspace.reconnect_edge();
        self.doc_host.reconnect_edge();
    }

    pub fn disconnect_edge(&self) {
        self.previews.stop();
        self.park_edge();
    }

    pub fn set_cloud(&self, cloud: runner::CloudRunner) {
        *self
            .cloud
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cloud);
    }

    pub fn relay_activity(&self) -> Option<runner::RelayActivity> {
        self.cloud
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|cloud| cloud.activity().clone())
    }

    pub fn credentials(&self) -> Option<credentials::CredentialBroker> {
        self.cloud
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|cloud| cloud.broker().clone())
    }

    pub async fn shutdown(&self) {
        if let Some(cancel) = self
            .cloud_preview_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            cancel.cancel();
        }
        self.cloud
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.plugins.shutdown().await;
        self.mcp_servers.shutdown();
        self.previews.shutdown().await;
        self.harness_updates.shutdown().await;
        self.doc_host.pause_all_queues();
        let auth = self
            .auth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if auth.is_some_and(|auth| forgoes_revival(self.workspace_scope, &auth.state())) {
            self.sessions.forgo_revival();
        }
        self.sessions.shutdown().await;
        self.terminals.shutdown();
        self.commands.shutdown().await;
        self.sessions.stop_activity_projection().await;
        self.agent_accounts.shutdown();
        self.change_requests.shutdown();
        let wake = self
            .updater_wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(wake) = wake {
            wake.abort();
            let _ = wake.await;
        }
        let updater = self
            .updater
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(updater) = updater {
            updater.shutdown().await;
        }
        self.diff_sync.shutdown().await;
        self.workspace_files.shutdown().await;
        self.spaces_sync.shutdown().await;
        self.doc_host.shutdown_workers().await;
        self.doc_host.flush_all();
        self.workspace.shutdown();
        self.doc_host.checkpoint_store();
        self.sessions.clear_doc_host();
    }
}

pub struct Engine {
    pub config: EngineConfig,
}

pub struct EngineRuntime {
    core: Arc<EngineCore>,
    host_relay: Arc<std::sync::Mutex<Option<pacific_rpc::HostRelay>>>,
    edge_url: Option<String>,
    notifier: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

struct HeadlessRpc {
    inner: Arc<dyn RpcService>,
    core: Arc<EngineCore>,
    doc_host: DocHost,
    host_relay: Arc<std::sync::Mutex<Option<pacific_rpc::HostRelay>>>,
    edge_url: Option<String>,
    stop_tx: tokio::sync::mpsc::UnboundedSender<()>,
    data_dir: PathBuf,
    sleep_op_lock: Arc<tokio::sync::Mutex<()>>,
    park_watchdog: Arc<std::sync::Mutex<Option<tokio_util::sync::CancellationToken>>>,
}

#[async_trait]
impl RpcService for HeadlessRpc {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
        if method == methods::QUIESCE_FOR_SLEEP {
            let _sleep_guard = self.sleep_op_lock.lock().await;
            let park = params
                .get("park")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let force_checkpoint = params
                .get("forceCheckpoint")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if self.doc_host.is_parked() && park {
                return RpcReply::value(&serde_json::json!({
                    "quiesced": true,
                    "parked": true,
                    "checkpointed": true
                }));
            }
            let was_parked = self.doc_host.is_parked();
            return RpcReply::value(
                &match self
                    .doc_host
                    .quiesce_for_sleep_managed(park, force_checkpoint, !park)
                    .await
                {
                    Ok(()) if park => {
                        if let Some(prev) = self
                            .park_watchdog
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take()
                        {
                            prev.cancel();
                        }
                        // Drop Edge WebSockets and HostRelay BEFORE flushing and WAL-checkpointing
                        // SQLite so zero sync writes can land after the snapshot checkpoint.
                        self.host_relay
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take();
                        self.core.park_edge();
                        let doc_host = self.doc_host.clone();
                        let workspace = self.core.workspace.clone();
                        let checkpointed = tokio::task::spawn_blocking(move || {
                            doc_host.flush_all();
                            workspace.flush();
                            doc_host.checkpoint_store()
                        })
                        .await
                        .unwrap_or(false);
                        // Spawn a cancellable park watchdog that restores Edge, HostRelay,
                        // and DocHost cleanly if neither VM stop nor WAKE_FROM_SLEEP occurs.
                        let cancel = tokio_util::sync::CancellationToken::new();
                        let watchdog_gen = self.doc_host.quiesce_generation();
                        *self
                            .park_watchdog
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(cancel.clone());
                        let w_cancel = cancel;
                        let w_lock = self.sleep_op_lock.clone();
                        let w_doc_host = self.doc_host.clone();
                        let w_core = self.core.clone();
                        let w_relay = self.host_relay.clone();
                        let w_edge_url = self.edge_url.clone();
                        let w_slot = self.park_watchdog.clone();
                        tokio::spawn(async move {
                            tokio::select! {
                                _ = w_cancel.cancelled() => return,
                                _ = tokio::time::sleep(doc_host::PARK_WATCHDOG_LEASE) => {}
                            }
                            let _guard = w_lock.lock().await;
                            if w_cancel.is_cancelled()
                                || w_doc_host.quiesce_generation() != watchdog_gen
                                || !w_doc_host.is_parked()
                            {
                                return;
                            }
                            tracing::warn!(
                                "park watchdog lease expired after {}s without wake; reconnecting edge and unparking",
                                doc_host::PARK_WATCHDOG_LEASE.as_secs()
                            );
                            if let Err(err) = w_core.auth().refresh_runner_after_wake().await {
                                tracing::warn!(
                                    error = %err,
                                    "park watchdog: runner token refresh failed; will retry"
                                );
                            }
                            pacific_sync::wake::notify_wake();
                            pacific_sync::wake::notify_online();
                            w_core.reconnect_edge();
                            if let Some(edge_url) = w_edge_url.as_deref() {
                                let mut relay = w_relay
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                if relay.is_none() {
                                    *relay = Some(w_core.start_host_relay(edge_url));
                                }
                            }
                            w_doc_host.wake_from_park();
                            let mut slot = w_slot
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if slot.as_ref().is_some_and(|t| t.is_cancelled()) {
                                slot.take();
                            }
                        });
                        serde_json::json!({
                            "quiesced": true,
                            "parked": true,
                            "checkpointed": checkpointed
                        })
                    }
                    Ok(()) => {
                        if !was_parked
                            && let Some(prev) = self
                                .park_watchdog
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .take()
                        {
                            prev.cancel();
                        }
                        cloud_disk::pre_sleep_cleanup(&self.data_dir).await;
                        let doc_host = self.doc_host.clone();
                        let checkpointed = tokio::task::spawn_blocking(move || {
                            doc_host.flush_all();
                            doc_host.checkpoint_store()
                        })
                        .await
                        .unwrap_or(false);
                        if was_parked {
                            serde_json::json!({
                                "quiesced": true,
                                "parked": true,
                                "checkpointed": checkpointed
                            })
                        } else {
                            serde_json::json!({ "quiesced": true, "checkpointed": checkpointed })
                        }
                    }
                    Err(busy) => serde_json::json!({ "quiesced": false, "busy": busy }),
                },
            );
        }
        if method == methods::WAKE_FROM_SLEEP {
            let _sleep_guard = self.sleep_op_lock.lock().await;
            if let Some(watchdog) = self
                .park_watchdog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                watchdog.cancel();
            }
            let abort_sleep = params
                .get("abortSleep")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let was_parked = self.doc_host.is_parked();
            let wake_epoch = self.doc_host.next_wake_epoch();
            // Draw fresh entropy from the OS CSPRNG after VM restore.
            let mut entropy = [0u8; 8];
            let _ = ring::rand::SecureRandom::fill(
                &ring::rand::SystemRandom::new(),
                &mut entropy,
            );
            tracing::info!(
                was_parked,
                abort_sleep,
                wake_epoch,
                nonce = u64::from_le_bytes(entropy),
                "wake: resuming from sleep"
            );
            if let Err(err) = self.core.auth().refresh_runner_after_wake().await {
                tracing::warn!(error = %err, "wake: runner token refresh failed; will retry");
            }
            pacific_sync::wake::notify_wake();
            pacific_sync::wake::notify_online();
            self.core.reconnect_edge();
            if let Some(edge_url) = self.edge_url.as_deref() {
                let mut relay = self
                    .host_relay
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if relay.is_none() {
                    *relay = Some(self.core.start_host_relay(edge_url));
                }
            }
            if !abort_sleep
                && let Some(session) = runner::session()
                && let Some(repo_path) = session.path.as_deref()
            {
                let path = Path::new(repo_path);
                if path.join(".git").exists() {
                    let _ = cloud_hooks::run_resume(
                        path,
                        &self.data_dir,
                        cloud_hooks::ResumeOpts {
                            chat_id: Some(session.thread_id.clone()),
                            wake_kind: cloud_hooks::WakeKind::Warm,
                            ..cloud_hooks::ResumeOpts::default()
                        },
                    )
                    .await;
                }
            }
            self.doc_host.wake_from_park();
            return RpcReply::value(&serde_json::json!({
                "woke": true,
                "wasParked": was_parked
            }));
        }
        if method != methods::STOP_ENGINE {
            return self.inner.handle(method, params).await;
        }
        if let Some(watchdog) = self
            .park_watchdog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            watchdog.cancel();
        }

        let stop_tx = self.stop_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let _ = stop_tx.send(());
        });
        RpcReply::value(&serde_json::json!({ "ok": true }))
    }
}

impl EngineRuntime {
    pub fn core(&self) -> &EngineCore {
        &self.core
    }

    pub fn workspace_scope(&self) -> WorkspaceScope {
        self.core.workspace_scope()
    }

    pub fn park_edge(&self) {
        self.host_relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.core.park_edge();
    }

    pub fn reconnect_edge(&self) {
        self.core.reconnect_edge();
        if let Some(edge_url) = self.edge_url.as_deref() {
            let mut relay = self
                .host_relay
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if relay.is_none() {
                *relay = Some(self.core.start_host_relay(edge_url));
            }
        }
    }

    pub fn disconnect_edge(&self) {
        self.host_relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.core.disconnect_edge();
    }

    pub async fn shutdown(&self) {
        self.stop_notifier();
        self.core
            .doc_host
            .checkpoint_relayed_threads_before_stop(std::time::Duration::from_secs(5))
            .await;
        self.disconnect_edge();
        self.core.shutdown().await;
    }

    fn stop_notifier(&self) {
        if let Some(task) = self
            .notifier
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            task.abort();
        }
    }
}

impl Drop for EngineRuntime {
    fn drop(&mut self) {
        self.stop_notifier();
        self.host_relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
}

impl Engine {
    pub fn new(config: EngineConfig) -> Self {
        Self { config }
    }

    pub async fn build_auth(config: &EngineConfig) -> Auth {
        match runner::RunnerIdentity::load(&config.data_dir) {
            Ok(Some(identity)) => {
                let auth_config = AuthConfig::new(identity.edge_url(), config.data_dir.clone());
                return Auth::new_runner(auth_config, Arc::new(identity));
            }
            Ok(None) => {}
            Err(err) => tracing::error!(error = %err, "runner identity unusable; ignoring it"),
        }
        let mut auth_config = AuthConfig::new(config.edge_url.clone(), config.data_dir.clone());
        auth_config.workos_client_id = config.workos_client_id.clone();
        if let Ok(base) = std::env::var("PACIFIC_WORKOS_API_BASE")
            && !base.trim().is_empty()
        {
            auth_config.workos_api_base = base;
        }
        auth_config.callback_port = Some(
            std::env::var("PACIFIC_CALLBACK_PORT")
                .ok()
                .and_then(|p| p.parse().ok())
                .unwrap_or(27641),
        );
        if let Some(token) = &config.edge_token {
            auth_config.dev_user_id = token.clone();
        }
        Auth::new(auth_config)
    }

    pub fn initial_workspace_scope(auth: &Auth) -> WorkspaceScope {
        if auth.is_runner() {
            WorkspaceScope::Synced
        } else if !auth.workos_enabled() {
            WorkspaceScope::Development
        } else if auth.loaded_workos_session() && !auth.keeps_threads_local() {
            WorkspaceScope::Synced
        } else {
            WorkspaceScope::Local
        }
    }

    pub fn resolve_profile(
        config: &EngineConfig,
        auth: &Auth,
        scope: WorkspaceScope,
    ) -> Result<Option<EngineProfile>, EngineError> {
        match scope {
            WorkspaceScope::Local => EngineProfile::local(&config.data_dir).map(Some),
            WorkspaceScope::Development => {
                let dev_token_org = config
                    .edge_token
                    .as_deref()
                    .and_then(|token| token.split_once('@'))
                    .map(|(_, org)| org.to_string())
                    .filter(|org| !org.is_empty());
                let org_id = dev_token_org
                    .or(config.org_id.clone())
                    .unwrap_or_else(|| env_or("PACIFIC_ORG_ID", DEFAULT_ORG_ID));
                let user_id = auth
                    .user_id()
                    .unwrap_or_else(|| env_or("PACIFIC_USER_ID", DEFAULT_USER_ID));
                Ok(Some(EngineProfile::development(
                    &config.data_dir,
                    &org_id,
                    &user_id,
                )))
            }
            WorkspaceScope::Synced => {
                let state = auth.state();
                let Some(user) = state.user() else {
                    return Err(EngineError::Other(
                        "captured synced session no longer exposes its user identity".into(),
                    ));
                };
                let Some(org_id) = state.org_id() else {
                    return Ok(None);
                };
                Ok(Some(EngineProfile::synced(
                    &config.data_dir,
                    org_id,
                    &user.id,
                )))
            }
        }
    }

    pub fn engine_info(
        config: &EngineConfig,
        workspace_scope: WorkspaceScope,
    ) -> Result<EngineInfo, EngineError> {
        std::fs::create_dir_all(&config.data_dir)?;
        Ok(EngineInfo {
            device_id: load_or_create_device_id(&config.data_dir)?,
            workspace_scope,
            cursor_sdk_version: Some(pacific_harness::CursorHarness::sdk_version().into()),
            capabilities: {
                let mut capabilities = pacific_proto::capabilities::current();
                if desktop_notify::enabled() {
                    capabilities
                        .push(pacific_proto::capabilities::DESKTOP_NOTIFICATIONS_V1.to_string());
                }
                capabilities
            },
            build: Some(crate::build_id().to_owned()),
        })
    }

    pub async fn assemble_runtime(
        config: &EngineConfig,
        auth: Auth,
        profile: EngineProfile,
    ) -> anyhow::Result<EngineRuntime> {
        Self::assemble_runtime_inner(config, auth, profile, None).await
    }

    pub async fn assemble_runtime_with_lock(
        config: &EngineConfig,
        auth: Auth,
        profile: EngineProfile,
        lock: InstanceLock,
    ) -> anyhow::Result<EngineRuntime> {
        Self::assemble_runtime_inner(config, auth, profile, Some(lock)).await
    }

    async fn assemble_runtime_inner(
        config: &EngineConfig,
        auth: Auth,
        profile: EngineProfile,
        lock: Option<InstanceLock>,
    ) -> anyhow::Result<EngineRuntime> {
        let edge_enabled = match profile.scope() {
            WorkspaceScope::Local => false,
            WorkspaceScope::Synced => {
                let auth_probe = auth.clone();
                tokio::spawn(async move {
                    let _ = auth_probe.access_token().await;
                });
                true
            }
            WorkspaceScope::Development => config
                .edge_token
                .as_deref()
                .is_some_and(|token| !token.trim().is_empty()),
        };
        if edge_enabled {
            pacific_sync::net_path::spawn_path_monitor();
        }
        let device_id = load_or_create_device_id(profile.device_root())?;
        let edge = edge_enabled.then(|| {
            EdgeConfig::new(config.edge_url.clone(), Arc::new(auth.clone())).with_device(device_id)
        });

        let preview_org = profile.org_id().to_string();
        let commit_workspace = match profile.scope() {
            WorkspaceScope::Local => {
                let device = load_or_create_device_id(profile.device_root())?;
                pacific_notify::links::workspace_locator_of("Local", &format!("device:{device}"))
            }
            scope => pacific_notify::links::workspace_locator_of(
                if scope == WorkspaceScope::Synced { "Synced" } else { "Development" },
                &format!("user:{}:org:{}", profile.user_id(), profile.org_id()),
            ),
        };
        let device_root = profile.device_root().to_path_buf();
        let registry = Arc::new(default_registry());
        if auth.runner_identity().is_some() {
            registry.expect_run_environment();
        }
        let core = match lock {
            Some(lock) => EngineCore::assemble_with_profile_locked(
                profile,
                registry,
                config.default_harness,
                edge.clone(),
                lock,
            )?,
            None => EngineCore::assemble_with_profile(
                profile,
                registry,
                config.default_harness,
                edge.clone(),
            )?,
        };
        core.set_auth(auth.clone());
        core.registry
            .set_commit_credit(Arc::new(
                commit_credit::CommitCredit::open(&config.data_dir, runner::is_cloud_platform())
                    .linking(commit_workspace),
            ));
        if let Some(identity) = auth.runner_identity() {
            if runner::is_cloud_platform() {
                let cli_dirs = runner::prefer_system_cli_dirs();
                if !cli_dirs.is_empty() {
                    tracing::info!(dirs = ?cli_dirs, "runner: honoring pre-installed system CLIs");
                }
                if let Some((dir, (major, minor, patch))) = pacific_harness::newest_node_dir() {
                    tracing::info!(dir = %dir.display(), version = %format!("{major}.{minor}.{patch}"),
                        "agents run on the machine's newest Node");
                    pacific_harness::prefer_node_dir(dir);
                }
            }
            let tokens: Arc<dyn pacific_rpc::TokenSource> = Arc::new(auth.clone());
            wake_trace::report_to(identity.edge_url(), tokens.clone());
            let broker = credentials::CredentialBroker::new(
                credentials::BrokerConfig::detect(&device_root),
                identity.clone(),
                tokens.clone(),
            );
            core.registry.set_run_environment(Arc::new(broker.clone()));
            broker.start();
            let publisher = model_publish::ModelPublisher::new(
                &core.registry,
                Arc::new(model_publish::EdgeSink::new(
                    identity.edge_url(),
                    tokens.clone(),
                )),
            );
            core.registry
                .set_catalog_publisher(Arc::new(publisher.clone()));
            publisher.prime();
            let sessions = core.sessions.clone();
            let sessions_for_disk = core.sessions.clone();
            let disk_data_dir = config.data_dir.clone();
            let commands = core.commands.clone();
            let activity = runner::RelayActivity::default();
            let heartbeat = runner::spawn_heartbeat(
                identity.edge_url(),
                tokens.clone(),
                Arc::new(move || {
                    cloud_disk::maybe_idle_cleanup(&disk_data_dir, &sessions_for_disk);
                    let mut counts = sessions.run_counts();
                    counts.background += commands.running();
                    counts
                }),
                Arc::new(cloud_disk::machine_usage),
                activity.clone(),
                runner::HEARTBEAT_INTERVAL,
                runner::HEARTBEAT_BUSY_INTERVAL,
            );
            if runner::session().is_some()
                && let Err(err) = core.doc_host.enqueue_wakeup("*")
            {
                tracing::warn!(error = %err, "runner: couldn't schedule the hosted threads' reconcile");
            }
            if let Some(session) = runner::session()
                && session.repo.is_some()
            {
                runner::begin_setup();
                let broker = broker.clone();
                let data_dir = config.data_dir.clone();
                let worktrees_root =
                    PathBuf::from(core.repos.worktree_settings().effective_directory);
                let identity = identity.clone();
                let tokens = tokens.clone();
                tokio::spawn(async move {
                    if let Err(err) = runner::prepare_checkout_for_cloud(
                        session,
                        Some(&broker),
                        &data_dir,
                        Some(worktrees_root.as_path()),
                        Some((&identity, tokens)),
                    )
                    .await
                    {
                        tracing::error!(error = %err, "runner: session checkout failed");
                    }
                });
            } else {
                runner::mark_boot_resume_ready();
            }
            core.set_cloud(runner::CloudRunner::new(broker, activity, heartbeat));
        }
        let preview_threads = core.workspace.watch_threads();
        let preview_device = core.device_id.clone();
        let preview_terminals = core.terminals.clone();
        let preview_sessions = core.sessions.clone();
        let projects = Arc::new(move || pacific_preview::Scope {
            threads: preview_threads
                .borrow()
                .iter()
                .filter(|thread| thread.device_id == preview_device)
                .filter_map(|thread| Some((thread.id.clone(), std::path::PathBuf::from(thread.cwd.clone()?))))
                .collect(),
            terminals: preview_terminals.threads(),
            reserved_ports: pacific_harness::agent_ports::reserved(),
            live: preview_sessions.active_count() > 0 || preview_terminals.any_open(),
        });
        {
            let previews = core.previews.clone();
            let mut sessions = core.sessions.watch_sessions();
            let mut terminals = core.terminals.watch_opened();
            let mut threads = core.workspace.watch_threads();
            let device = core.device_id.clone();
            let folders = move |threads: &[pacific_proto::Thread]| -> Vec<(String, Option<String>)> {
                threads
                    .iter()
                    .filter(|thread| thread.device_id == device)
                    .map(|thread| (thread.id.clone(), thread.cwd.clone()))
                    .collect()
            };
            let mut served = folders(&threads.borrow_and_update());
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        changed = sessions.changed() => if changed.is_err() { break },
                        changed = terminals.changed() => if changed.is_err() { break },
                        changed = threads.changed() => {
                            if changed.is_err() { break }
                            let now = folders(&threads.borrow_and_update());
                            if now == served { continue }
                            served = now;
                        }
                    }
                    previews.rescan();
                }
            });
        }
        let preview_signaling = edge_enabled.then(|| pacific_preview::signaling::Config {
            edge_url: config.edge_url.clone(),
            org_id: preview_org,
            tokens: Arc::new(auth.clone()),
        });
        tokio::task::yield_now().await;
        core.previews.start(projects, preview_signaling).await?;
        if runner::is_cloud_platform()
            && let Some(cloud_session) = runner::session()
        {
            let catalog = core.previews.catalog().clone();
            let device_id = core.device_id.clone();
            let chat_id = cloud_session.thread_id.clone();
            let cloud_client = match auth.runner_identity() {
                Some(identity) => cloud_client::CloudClient::new(
                    identity.edge_url(),
                    identity.org_id(),
                    Arc::new(auth.clone()),
                ),
                None => cloud_client::CloudClient::unavailable(),
            };
            let preview_cancel = tokio_util::sync::CancellationToken::new();
            *core
                .cloud_preview_cancel
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(preview_cancel.clone());
            let preview_paused = core.cloud_preview_paused.clone();
            let preview_resume = core.cloud_preview_resume.clone();
            tokio::spawn(async move {
                let mut rx = catalog.subscribe();
                let mut published = std::collections::HashSet::<u16>::new();
                let mut failed_backoff =
                    std::collections::HashMap::<u16, (u32, tokio::time::Instant)>::new();
                loop {
                    if preview_cancel.is_cancelled() {
                        break;
                    }
                    let resumed = preview_resume.notified();
                    tokio::pin!(resumed);
                    resumed.as_mut().enable();
                    if preview_paused.load(std::sync::atomic::Ordering::SeqCst) {
                        tokio::select! {
                            _ = preview_cancel.cancelled() => break,
                            _ = &mut resumed => continue,
                        }
                    }
                    let now = tokio::time::Instant::now();
                    let (active_ports, pending): (std::collections::HashSet<u16>, Vec<(u16, String)>) = {
                        let snap = rx.borrow_and_update();
                        let active: std::collections::HashSet<u16> = snap
                            .services
                            .iter()
                            .filter(|s| s.device_id == device_id)
                            .map(|s| s.port)
                            .collect();
                        let pending = snap
                            .services
                            .iter()
                            .filter(|s| {
                                s.device_id == device_id
                                    && s.public_url.is_none()
                                    && !published.contains(&s.port)
                                    && failed_backoff
                                        .get(&s.port)
                                        .is_none_or(|(_, retry_at)| now >= *retry_at)
                            })
                            .map(|s| (s.port, s.name.clone()))
                            .collect();
                        (active, pending)
                    };
                    let vanished: Vec<u16> = published
                        .iter()
                        .copied()
                        .filter(|p| !active_ports.contains(p))
                        .collect();
                    for port in vanished {
                        published.remove(&port);
                        catalog.clear_public_url(port);
                    }
                    failed_backoff.retain(|p, _| active_ports.contains(p));
                    for (port, title) in pending {
                        if preview_cancel.is_cancelled()
                            || preview_paused.load(std::sync::atomic::Ordering::SeqCst)
                        {
                            break;
                        }
                        if pacific_preview::cloud_host::is_privileged_or_reserved_boat_port(port) {
                            continue;
                        }
                        let url = if cloud_client.is_available() {
                            match cloud_client
                                .host_preview_port_detailed(&chat_id, port, Some(&title))
                                .await
                            {
                                Ok(res) => Some(res.url),
                                Err(err) if err.is_unavailable_for_local_fallback() => {
                                    tracing::debug!(
                                        port,
                                        error = %err.into_engine_error(),
                                        "cloud preview: edge host-port unavailable, trying local boat host"
                                    );
                                    pacific_preview::cloud_host::try_local_boat_host(port).await
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        port,
                                        error = %err.into_engine_error(),
                                        "cloud preview: edge host-port refused; not falling back to local boat host"
                                    );
                                    None
                                }
                            }
                        } else {
                            pacific_preview::cloud_host::try_local_boat_host(port).await
                        };
                        if preview_cancel.is_cancelled()
                            || preview_paused.load(std::sync::atomic::Ordering::SeqCst)
                        {
                            break;
                        }
                        let still_active = rx
                            .borrow()
                            .services
                            .iter()
                            .any(|s| s.device_id == device_id && s.port == port);
                        if !still_active {
                            failed_backoff.remove(&port);
                            continue;
                        }
                        if let Some(url) = url {
                            failed_backoff.remove(&port);
                            published.insert(port);
                            catalog.set_public_url(port, url);
                        } else {
                            let attempts = failed_backoff
                                .get(&port)
                                .map_or(1, |(n, _)| n.saturating_add(1));
                            let delay_secs = (5u64.saturating_mul(1u64 << (attempts - 1).min(4)))
                                .min(60);
                            failed_backoff.insert(
                                port,
                                (
                                    attempts,
                                    tokio::time::Instant::now()
                                        + std::time::Duration::from_secs(delay_secs),
                                ),
                            );
                        }
                    }
                    let next_retry = failed_backoff
                        .values()
                        .map(|(_, at)| *at)
                        .min();
                    tokio::select! {
                        _ = preview_cancel.cancelled() => break,
                        _ = preview_resume.notified() => {}
                        _ = async {
                            match next_retry {
                                Some(at) => tokio::time::sleep_until(at).await,
                                None => std::future::pending().await,
                            }
                        } => {}
                        changed = rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
        let quiescent = core.update_quiescence(runner::is_cloud_platform());
        core.harness_updates.set_compatibility_feed(format!(
            "{}/releases/harness-compatibility.json",
            config.edge_url.trim_end_matches('/')
        ));
        pacific_update::channel::set_data_dir(&config.data_dir);
        let updater = pacific_update::Updater::spawn(config.edge_url.clone(), Some(quiescent));
        updater.follow_wakes(pacific_sync::wake::subscribe());
        let version_change_docs = core.doc_host.downgrade();
        let version_change_registry = core.workspace.downgrade();
        pacific_update::set_before_restart(move || {
            let (Some(version_change_docs), Some(version_change_registry)) =
                (version_change_docs.upgrade(), version_change_registry.upgrade())
            else {
                return;
            };
            version_change_docs.store().stop_snapshot_deltas();
            version_change_registry.flush();
            version_change_docs.prepare_for_version_change();
        });
        if let Some(mut token_changes) = edge
            .as_ref()
            .filter(|_| !runner::is_cloud_platform())
            .and_then(EdgeConfig::token_changes)
        {
            let updater_for_tokens = updater.clone();
            let wake = tokio::spawn(async move {
                while token_changes.changed().await.is_ok() {
                    updater_for_tokens.check_now();
                }
            });
            core.set_updater_wake(wake);
        }
        core.set_updater(updater);
        tracing::info!(device_id = %core.device_id, "engine core assembled");
        if !runner::is_cloud_platform() {
            pacific_harness::acp::prewarm_managed_adapters();
        }

        let host_relay = edge.as_ref().map(|edge| {
            let mut link_config =
                pacific_rpc::LinkCacheConfig::new(edge.url.clone(), Arc::new(auth.clone()));
            let workspace_for_liveness = core.workspace.clone();
            link_config.liveness = Some(Arc::new(move |device_id: &str| {
                workspace_for_liveness.peer_liveness(device_id)
            }));
            let (proof_dir, proof_device) = (config.data_dir.clone(), core.device_id.clone());
            link_config.caller_proof = Some(Arc::new(move |target: &str, conn_id: &str, ts: i64| {
                let (key, signature) =
                    plugins::signing::device_link_proof(&proof_dir, target, conn_id, ts)?;
                Some(pacific_rpc::CallerProof { device: proof_device.clone(), key, signature })
            }));
            let links = pacific_rpc::LinkCache::new(link_config);
            let links_for_presence = links.clone();
            core.workspace
                .set_peer_alive_hook(Arc::new(move |device_id: &str| {
                    links_for_presence.reset_cooldown(device_id);
                }));
            core.set_links(links);
            core.start_host_relay(&edge.url)
        });

        let edge_url = edge.as_ref().map(|edge| edge.url.clone());
        let notifier = desktop_notify::enabled()
            .then(|| desktop_notify::spawn(&core, config.data_dir.clone()));
        Ok(EngineRuntime {
            core: Arc::new(core),
            host_relay: Arc::new(std::sync::Mutex::new(host_relay)),
            edge_url,
            notifier: std::sync::Mutex::new(notifier),
        })
    }

    pub async fn run(self) -> anyhow::Result<()> {
        let mut config = self.config;
        tracing::info!(data_dir = %config.data_dir.display(), "engine starting");
        sessions::expect_ipc_port(true);

        std::fs::create_dir_all(&config.data_dir)?;
        update_trial::boot(&config.data_dir)?;
        if let Some(identity) = runner::bootstrap(&config.data_dir, &config.edge_url).await? {
            wake_trace::enable(&config.data_dir);
            if identity.edge_url() != config.edge_url.trim_end_matches('/') {
                tracing::info!(edge = %identity.edge_url(), "runner: using the edge this device enrolled with");
                config.edge_url = identity.edge_url().to_string();
            }
            tracing::info!(device = %identity.device_id(), org = %identity.org_id(),
                platform = %runner::device_platform(), "runner: Cloud device mode");
            let session = runner::CloudSession::resolve(&config.data_dir);
            if let Some(session) = &session {
                tracing::info!(thread = %session.thread_id, account = %session.account,
                    "runner: Cloud session machine");
            }
            runner::set_session(session);
            wake_update::arm();
        }
        let auth = Self::build_auth(&config).await;
        let mut auth_state = auth.watch_state();
        let workspace_scope = Self::initial_workspace_scope(&auth);
        let mut profile = Self::resolve_profile(&config, &auth, workspace_scope)?;
        let _refresh_loop = auth.spawn_refresh_loop();

        if workspace_scope == WorkspaceScope::Synced && profile.is_none() {
            terminal_sign_in(&auth).await?;
            profile = Self::resolve_profile(&config, &auth, workspace_scope)?;
        }
        let profile = profile
            .ok_or_else(|| EngineError::Other("synced workspace profile is not ready".into()))?;

        let runtime = Self::assemble_runtime(&config, auth, profile).await?;
        if let Some(updater) = runtime.core().updater() {
            updater.restart_when_superseded();
        }

        let (stop_tx, mut stop_rx) = tokio::sync::mpsc::unbounded_channel();
        let service: Arc<dyn RpcService> = Arc::new(HeadlessRpc {
            inner: runtime.core().rpc_service(),
            core: runtime.core.clone(),
            doc_host: runtime.core().doc_host.clone(),
            host_relay: runtime.host_relay.clone(),
            edge_url: runtime.edge_url.clone(),
            stop_tx,
            data_dir: config.data_dir.clone(),
            sleep_op_lock: Arc::new(tokio::sync::Mutex::new(())),
            park_watchdog: Arc::new(std::sync::Mutex::new(None)),
        });
        let server = serve_ipc(config.ipc_port, &config.data_dir, service).await?;
        runtime
            .core()
            .sessions
            .set_ipc_token_file(pacific_rpc::ipc_auth::agent_token_path(&config.data_dir));
        if let Err(err) = runtime
            .core()
            .sessions
            .serve_mcp_endpoint(runtime.core().rpc_service())
            .await
        {
            tracing::warn!(error = %err, "agent MCP endpoint not served; agents get `pacific mcp`");
        }
        runtime.core().sessions.set_ipc_port(config.ipc_port);
        update_trial::prove_and_commit(runtime.core(), &config);
        wake_update::start(runtime.core());
        let corruption_watch = watch_store_corruption(
            runtime.core().doc_host.store().path().to_path_buf(),
            runner::session().is_some(),
        );

        tokio::select! {
            result = shutdown_signal() => {
                pacific_update::transaction::note_trial_interrupted();
                result?
            }
            requested = stop_rx.recv() => {
                if requested.is_some() {
                    tracing::info!("headless shutdown requested over IPC");
                }
            }
            _ = wait_for_signed_out(&mut auth_state), if workspace_scope == WorkspaceScope::Synced => {
                runtime.disconnect_edge();
                tracing::info!("headless authentication revoked; stopping synced runtime");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
        tracing::info!("shutting down");
        corruption_watch.abort();
        server.abort();
        runtime
            .core()
            .auth()
            .quiesce_refresh(std::time::Duration::from_secs(10))
            .await;
        runtime.shutdown().await;
        Ok(())
    }
}

fn watch_store_corruption(store: PathBuf, restart: bool) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            if pacific_sync::corruption_seen() {
                pacific_sync::request_store_check(&store);
                if restart {
                    tracing::error!("the docs store is damaged; restarting to rebuild it");
                    std::process::exit(STORE_DAMAGED_EXIT);
                }
                tracing::error!("the docs store is damaged; it's rebuilt on the next start");
                return;
            }
        }
    })
}

const STORE_DAMAGED_EXIT: i32 = 70;

pub(crate) fn forgoes_revival(scope: WorkspaceScope, auth: &AuthState) -> bool {
    scope == WorkspaceScope::Synced && matches!(auth, AuthState::SignedOut)
}

async fn wait_for_signed_out(state: &mut tokio::sync::watch::Receiver<AuthState>) {
    loop {
        if matches!(&*state.borrow(), AuthState::SignedOut) {
            return;
        }
        if state.changed().await.is_err() {
            return;
        }
    }
}

async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = sigterm.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}

pub async fn serve_ipc(
    port: u16,
    data_dir: &Path,
    service: std::sync::Arc<dyn pacific_rpc::RpcService>,
) -> std::io::Result<tokio::task::JoinHandle<()>> {
    let tokens = pacific_rpc::ipc_auth::issue_tokens(data_dir)?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    tracing::info!(port, "IPC server listening");
    Ok(tokio::spawn(pacific_rpc::serve_ws_listener_scoped(
        listener, service, tokens,
    )))
}

pub async fn terminal_sign_in(auth: &Auth) -> Result<(), EngineError> {
    use std::io::IsTerminal;
    let interactive = std::io::stdin().is_terminal();
    let mut state_rx = auth.watch_state();
    let mut stdin_reader: Option<tokio::task::JoinHandle<()>> = None;
    let mut org_reader: Option<tokio::task::JoinHandle<()>> = None;
    loop {
        let state = state_rx.borrow().clone();
        match state {
            AuthState::SignedIn { user, org_id } => {
                tracing::info!(email = %user.email, org = org_id.as_deref().unwrap_or("<none>"),
                    "auth: session ready");
                break;
            }
            AuthState::NeedsOrganization { user } => {
                if !interactive {
                    return Err(EngineError::Other(format!(
                        "signed in as {} but no workspace is selected — run `pacific login` on this machine to pick one",
                        user.email
                    )));
                }
                if org_reader.is_none() {
                    println!("Signed in as {}.", user.email);
                    org_reader = Some(tokio::spawn(run_org_onboarding(auth.clone())));
                }
            }
            AuthState::SignedOut => {
                if !interactive {
                    return Err(EngineError::Other(
                        "not signed in — run `pacific login` on this machine first".into(),
                    ));
                }
                if stdin_reader.is_none() {
                    let url = auth.start_headless_sign_in();
                    println!("Sign in to Pacific:\n\n  {url}\n");
                    println!("Then paste the code shown in the browser here and press enter.");
                    let auth = auth.clone();
                    stdin_reader = Some(tokio::spawn(async move {
                        loop {
                            let Some(line) = read_stdin_line().await else {
                                return;
                            };
                            let pasted = line.trim();
                            if pasted.is_empty() {
                                continue;
                            }
                            match auth.complete_sign_in(pasted).await {
                                Ok(()) => return,
                                Err(err) => println!("Sign-in failed: {err}"),
                            }
                        }
                    }));
                }
            }
        }
        if state_rx.changed().await.is_err() {
            break;
        }
    }
    if let Some(reader) = stdin_reader {
        reader.abort();
    }
    if let Some(reader) = org_reader {
        reader.abort();
    }
    Ok(())
}

async fn read_stdin_line() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line),
        }
    })
    .await
    .ok()
    .flatten()
}

async fn run_org_onboarding(auth: Auth) {
    let orgs = match auth.list_orgs().await {
        Ok(orgs) => orgs,
        Err(err) => {
            println!(
                "Could not list workspaces ({err}) — create or select one from the Pacific UI to continue."
            );
            return;
        }
    };
    match orgs.len() {
        0 => {
            println!("No workspaces yet — name your new workspace and press enter:");
            loop {
                let Some(line) = read_stdin_line().await else {
                    return;
                };
                let name = line.trim();
                if name.is_empty() {
                    continue;
                }
                match auth.create_org(name).await {
                    Ok(()) => return,
                    Err(err) => println!("Creating workspace failed: {err}"),
                }
            }
        }
        1 => {
            let only = &orgs[0];
            println!("Joining workspace \"{}\"…", only.name);
            if let Err(err) = auth.select_org(&only.organization_id).await {
                println!("Joining workspace failed: {err}");
            }
        }
        _ => {
            println!("\nYour workspaces:");
            for (index, org) in orgs.iter().enumerate() {
                println!("  {}. {}", index + 1, org.name);
            }
            println!("Pick a workspace [1-{}]:", orgs.len());
            loop {
                let Some(line) = read_stdin_line().await else {
                    return;
                };
                let choice = line
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|index| orgs.get(index));
                let Some(org) = choice else {
                    println!("Pick a workspace [1-{}]:", orgs.len());
                    continue;
                };
                match auth.select_org(&org.organization_id).await {
                    Ok(()) => return,
                    Err(err) => println!("Joining workspace failed: {err}"),
                }
            }
        }
    }
}

fn local_device_name(device_id: &str) -> String {
    select_local_device_name(
        [
            std::env::var("PACIFIC_DEVICE_NAME").ok(),
            native_friendly_device_name(),
            std::env::var("HOSTNAME").ok(),
            gethostname::gethostname().into_string().ok(),
            std::fs::read_to_string("/etc/hostname").ok(),
        ],
        device_id,
        std::env::consts::OS,
    )
}

fn select_local_device_name(
    candidates: impl IntoIterator<Item = Option<String>>,
    device_id: &str,
    platform: &str,
) -> String {
    candidates
        .into_iter()
        .flatten()
        .map(|name| name.trim().to_string())
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| {
            let platform = match platform {
                "macos" => "macOS",
                "windows" => "Windows",
                "linux" => "Linux",
                _ => "Local",
            };
            let short_id: String = device_id.chars().take(8).collect();
            format!("{platform} device {short_id}")
        })
}

#[cfg(target_os = "macos")]
fn native_friendly_device_name() -> Option<String> {
    let output = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(not(target_os = "macos"))]
fn native_friendly_device_name() -> Option<String> {
    #[cfg(target_os = "windows")]
    return std::env::var("COMPUTERNAME").ok();

    #[cfg(not(target_os = "windows"))]
    None
}

#[cfg(all(test, windows))]
mod identity_lock_retry_tests {
    use super::*;

    #[test]
    fn acquire_retries_through_sharing_violations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device-id.lock");

        {
            use std::os::windows::fs::OpenOptionsExt;
            let holder = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&path)
                .unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(50));
                drop(holder);
            });
        }

        let lock = DeviceIdentityLock::acquire(dir.path());
        assert!(
            lock.is_ok(),
            "acquire did not retry through the sharing violation"
        );
    }
}

#[cfg(test)]
mod device_name_tests {
    use super::select_local_device_name;

    fn name(candidates: &[Option<&str>], device_id: &str, platform: &str) -> String {
        select_local_device_name(
            candidates
                .iter()
                .map(|candidate| candidate.map(str::to_string)),
            device_id,
            platform,
        )
    }

    #[test]
    fn explicit_override_wins_and_is_trimmed() {
        assert_eq!(
            name(
                &[Some("  Studio Mac  "), Some("system-host")],
                "17bc0aa2-rest",
                "macos"
            ),
            "Studio Mac"
        );
    }

    #[test]
    fn native_friendly_name_wins_over_hostnames() {
        assert_eq!(
            name(
                &[
                    None,
                    Some("MacBook Pro de Jose"),
                    None,
                    Some("MacBook-Pro.local"),
                ],
                "17bc0aa2-rest",
                "macos"
            ),
            "MacBook Pro de Jose"
        );
    }

    #[test]
    fn windows_computer_name_is_used_when_present() {
        assert_eq!(
            name(
                &[None, Some("DESKTOP-123"), Some("shell-host")],
                "17bc0aa2-rest",
                "windows"
            ),
            "DESKTOP-123"
        );
    }

    #[test]
    fn blank_candidates_are_ignored() {
        assert_eq!(
            name(
                &[Some("  "), None, Some("\n"), Some("linux-box")],
                "17bc0aa2-rest",
                "linux"
            ),
            "linux-box"
        );
    }

    #[test]
    fn final_fallback_is_platform_specific_and_distinct() {
        assert_eq!(
            name(&[None, Some(" ")], "17bc0aa2-rest", "linux"),
            "Linux device 17bc0aa2"
        );
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn load_or_create_device_id(data_dir: &Path) -> Result<String, EngineError> {
    std::fs::create_dir_all(data_dir)?;
    let _identity_lock = DeviceIdentityLock::acquire(data_dir)?;
    let path = data_dir.join("device-id");
    let recovering_empty = match std::fs::read_to_string(&path) {
        Ok(id) if !id.trim().is_empty() => return Ok(id.trim().to_string()),
        Ok(_) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err.into()),
    };

    let id = new_id();
    let temp_path = data_dir.join(format!(
        ".device-id.tmp-{}-{}",
        std::process::id(),
        new_id()
    ));
    let write_result = (|| -> Result<(), EngineError> {
        let mut temp = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        temp.write_all(id.as_bytes())?;
        temp.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(err);
    }

    let publish_result = if recovering_empty {
        match std::fs::read_to_string(&path) {
            Ok(id) if !id.trim().is_empty() => {
                let _ = std::fs::remove_file(&temp_path);
                return Ok(id.trim().to_string());
            }
            Ok(_) => replace_empty_device_id(&temp_path, &path),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::hard_link(&temp_path, &path)
            }
            Err(err) => Err(err),
        }
    } else {
        std::fs::hard_link(&temp_path, &path)
    };
    let _ = std::fs::remove_file(&temp_path);
    match publish_result {
        Ok(()) => Ok(id),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let winner = std::fs::read_to_string(&path)?;
            if winner.trim().is_empty() {
                Err(EngineError::Other(format!(
                    "invalid device identity {}: file is empty",
                    path.display()
                )))
            } else {
                Ok(winner.trim().to_string())
            }
        }
        Err(err) => Err(err.into()),
    }
}

struct DeviceIdentityLock {
    _file: std::fs::File,
}

impl DeviceIdentityLock {
    fn acquire(data_dir: &Path) -> Result<Self, EngineError> {
        let path = data_dir.join("device-id.lock");
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);

        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0);
            let mut retries = 200;
            let file = loop {
                match options.open(&path) {
                    Ok(file) => break file,
                    Err(err)
                        if (err.raw_os_error()
                            == Some(
                                windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32,
                            )
                            || err.kind() == std::io::ErrorKind::PermissionDenied)
                            && retries > 0 =>
                    {
                        retries -= 1;
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(err) => return Err(err.into()),
                }
            };
            return Ok(Self { _file: file });
        }

        #[cfg(not(windows))]
        let file = options.open(&path)?;

        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            loop {
                if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                    break;
                }
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::EINTR) {
                    return Err(err.into());
                }
            }
        }

        #[cfg(not(windows))]
        Ok(Self { _file: file })
    }
}

fn replace_empty_device_id(temp_path: &Path, path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::rename(temp_path, path)
    }
    #[cfg(not(unix))]
    {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        std::fs::hard_link(temp_path, path)
    }
}

#[cfg(test)]
mod revival_tests {
    use super::*;

    #[test]
    fn only_a_signed_out_synced_engine_forgoes_revival() {
        assert!(forgoes_revival(
            WorkspaceScope::Synced,
            &AuthState::SignedOut
        ));
        let user = AuthUser {
            id: "u".into(),
            email: "u@example.com".into(),
            name: None,
        };
        assert!(!forgoes_revival(
            WorkspaceScope::Synced,
            &AuthState::SignedIn {
                user: user.clone(),
                org_id: Some("o".into()),
            }
        ));
        assert!(!forgoes_revival(
            WorkspaceScope::Synced,
            &AuthState::NeedsOrganization { user }
        ));
        for scope in [WorkspaceScope::Local, WorkspaceScope::Development] {
            assert!(!forgoes_revival(scope, &AuthState::SignedOut));
        }
    }
}
