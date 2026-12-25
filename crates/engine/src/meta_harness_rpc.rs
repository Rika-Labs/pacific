//! Meta-Harness service container, 35-method RPC dispatcher, and QuickJS
//! [`EngineCodeModeHost`] wiring Wave 2 engine modules into `EngineCore` / `EngineRpc`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use pacific_codemode::{CodeModeHost, CodeModeRuntime, ExecLimits, ExecRequest, WorkflowCache};
use pacific_doc::SessionMessageEntry;
use pacific_proto::{
    Thread, ThreadConfig, ChildKind, CompletionWake, DelegationMode, DelegationPolicy, DeliveryMode,
    EventWakeRule, FailureClass, GoalKind, HarnessId, InboxClass, MemoryKind, MemoryScope,
    ReadThreadMode, RunTelemetryEvent, RunTelemetryEventKind, SwarmShape, ThreadIsolation,
    VerifyFinding, WakeAction, WakeEventKind,
};
use pacific_rpc::{RpcError, RpcReply, methods, parse_params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::EngineError;
use crate::artifacts::ArtifactStore;
use crate::coordinators::{CoordinatorDocKind, CoordinatorDocs, CoordinatorStore, ProposeGoalRequest};
use crate::memory::{MemoryFilter, MemoryStore, RefinementOp, UpsertMemoryRequest};
use crate::rpc::EngineRpc;
use crate::search_index::SearchIndex;
use crate::telemetry::{ExpectedTopology, TelemetryStore};
use crate::thread_reader::{ReadThreadOptions, ThreadChildSummary, ThreadReadHeader, read_thread_sync};
use crate::tree_board::{ClaimRequest, TreeBoard};
use crate::tree_governance::{
    InboxFilter, SpawnCheckRequest, TreeGovernance,
};
use crate::verifier::{
    DEFAULT_CHECK_TIMEOUT, GateCache, build_blind_packet, run_check_commands,
    sanitize_check_outputs_and_findings, select_verifier_harness, synthesize_verdict,
};
use crate::workspace_host::{ChatMetaOverlay, WorkspaceHost};
use crate::worktree_isolation::{ProvisionWorktreeRequest, default_worktrees_root, provision_worktree};

/// Shared container holding all Wave 2 Meta-Harness engine services.
#[derive(Clone)]
pub struct MetaHarnessServices {
    pub search_index: SearchIndex,
    pub governance: TreeGovernance,
    pub artifacts: ArtifactStore,
    pub tree_board: TreeBoard,
    pub telemetry: TelemetryStore,
    pub memory: MemoryStore,
    pub coordinators: CoordinatorStore,
    pub workflow_cache: WorkflowCache,
    pub gate_cache: Arc<Mutex<GateCache>>,
    indexed_signatures: Arc<Mutex<HashMap<String, ChatIndexSignature>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChatIndexSignature {
    last_message_at_ms: Option<i64>,
    last_message_preview: Option<String>,
    transcript_entry_count: usize,
    last_entry_id: Option<String>,
    title: Option<String>,
    device_id: String,
    space_id: Option<String>,
    harness: Option<HarnessId>,
    model: Option<String>,
    isolation: Option<ThreadIsolation>,
    cwd: Option<String>,
    head_sha: Option<String>,
    created_at_ms: i64,
    status: String,
    archived: bool,
    draft: bool,
    branch: Option<String>,
    labels: Vec<String>,
    project_name: Option<String>,
    repo_id: Option<String>,
    child_count: usize,
    parent_chat_id: Option<String>,
    root_chat_id: Option<String>,
    depth: u8,
    tree_path: Option<String>,
    artifact_titles: Vec<String>,
}

const MAX_CODEMODE_TIMEOUT_MS: u64 = 600_000;
const MAX_CODEMODE_HOST_CALLS: usize = 512;
const MAX_CODEMODE_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_CODEMODE_LOG_BYTES: usize = 64 * 1024;
const MIN_CODEMODE_MEMORY_BYTES: usize = 1024 * 1024;
const MAX_CODEMODE_MEMORY_BYTES: usize = 128 * 1024 * 1024;

const FORBIDDEN_CODEMODE_RPC_METHODS: &[&str] = &[
    methods::CODEMODE_EXEC,
    methods::MUTATE,
    methods::TREE_POLICY_SET,
    methods::RUN_COMMAND,
    methods::DELETE_ACCOUNT,
    methods::STOP_ENGINE,
    methods::SET_HARNESS_ENABLED,
    methods::INSTALL_PLUGIN,
    methods::REQUEST_MCP_CHANGE,
    methods::RESOLVE_MCP_REQUEST,
    methods::ACCESS_TOKEN,
    methods::WRITE_WORKSPACE_FILE,
];

impl MetaHarnessServices {
    /// Opens persistent Meta-Harness stores rooted under `store_root`.
    pub fn open(store_root: &Path) -> Result<Self, EngineError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(store_root)?;
            if let Err(err) =
                std::fs::set_permissions(store_root, std::fs::Permissions::from_mode(0o700))
            {
                tracing::warn!(
                    path = %store_root.display(),
                    error = %err,
                    "failed to set 0o700 permissions on meta harness store root"
                );
            }
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(store_root)?;
        let search_index = SearchIndex::open(store_root)
            .map_err(|e| EngineError::Other(format!("open search index: {e}")))?;
        let governance = TreeGovernance::open(store_root);
        let artifacts = ArtifactStore::open(store_root)
            .map_err(|e| EngineError::Other(format!("open artifact store: {e}")))?;
        let tree_board = TreeBoard::open(store_root)
            .map_err(|e| EngineError::Other(format!("open tree board: {e}")))?;
        let telemetry = TelemetryStore::open(store_root)
            .map_err(|e| EngineError::Other(format!("open telemetry store: {e}")))?;
        let memory = MemoryStore::open(store_root)
            .map_err(|e| EngineError::Other(format!("open memory store: {e}")))?;
        let coordinators = CoordinatorStore::open(store_root)
            .map_err(|e| EngineError::Other(format!("open coordinators store: {e}")))?;
        let workflow_cache = WorkflowCache::open(&store_root.join("codemode-workflows"))
            .map_err(|e| EngineError::Other(format!("open workflow cache: {e}")))?;
        Ok(Self {
            search_index,
            governance,
            artifacts,
            tree_board,
            telemetry,
            memory,
            coordinators,
            workflow_cache,
            gate_cache: Arc::new(Mutex::new(GateCache::new())),
            indexed_signatures: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Creates isolated in-memory Meta-Harness stores (for fast unit/integration tests).
    pub fn in_memory() -> Result<Self, EngineError> {
        let search_index = SearchIndex::in_memory()
            .map_err(|e| EngineError::Other(format!("in-memory search index: {e}")))?;
        let governance = TreeGovernance::in_memory();
        let artifacts = ArtifactStore::in_memory_temp()
            .map_err(|e| EngineError::Other(format!("in-memory artifact store: {e}")))?;
        let tree_board = TreeBoard::in_memory()
            .map_err(|e| EngineError::Other(format!("in-memory tree board: {e}")))?;
        let telemetry = TelemetryStore::in_memory();
        let memory = MemoryStore::in_memory()
            .map_err(|e| EngineError::Other(format!("in-memory memory store: {e}")))?;
        let coordinators = CoordinatorStore::in_memory()
            .map_err(|e| EngineError::Other(format!("in-memory coordinators store: {e}")))?;
        let workflow_cache = WorkflowCache::in_memory();
        Ok(Self {
            search_index,
            governance,
            artifacts,
            tree_board,
            telemetry,
            memory,
            coordinators,
            workflow_cache,
            gate_cache: Arc::new(Mutex::new(GateCache::new())),
            indexed_signatures: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Best-effort telemetry recorder used across RPC handlers, Code Mode, and sessions.
    #[allow(clippy::too_many_arguments)]
    pub fn record_event(
        &self,
        run_id: &str,
        chat: Option<&Thread>,
        chat_id: &str,
        kind: RunTelemetryEventKind,
        failure_class: Option<FailureClass>,
        payload: Value,
    ) {
        self.record_event_at(run_id, chat, chat_id, kind, failure_class, payload, Utc::now());
    }

    /// Best-effort telemetry recorder preserving an explicit emit-time `timestamp`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_event_at(
        &self,
        run_id: &str,
        chat: Option<&Thread>,
        chat_id: &str,
        kind: RunTelemetryEventKind,
        failure_class: Option<FailureClass>,
        payload: Value,
        timestamp: DateTime<Utc>,
    ) {
        self.record_event_with_tokens(
            run_id,
            chat,
            chat_id,
            kind,
            failure_class,
            None,
            payload,
            timestamp,
        );
    }

    /// Best-effort telemetry recorder with optional real token usage breakdown.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_event_with_tokens(
        &self,
        run_id: &str,
        chat: Option<&Thread>,
        chat_id: &str,
        kind: RunTelemetryEventKind,
        failure_class: Option<FailureClass>,
        tokens: Option<pacific_proto::TokenUsageBreakdown>,
        payload: Value,
        timestamp: DateTime<Utc>,
    ) {
        let root_chat_id = chat
            .map(|c| c.root_chat_id.clone().unwrap_or_else(|| c.id.clone()))
            .or_else(|| Some(chat_id.to_owned()));
        let depth = chat.map_or(0, |c| c.depth);
        let role = if chat.and_then(|c| c.parent_thread_id.as_deref()).is_some() {
            "subagent".to_owned()
        } else {
            "coordinator".to_owned()
        };
        let harness = chat.and_then(|c| c.config.as_ref()).map(|cfg| cfg.harness);
        let model = chat
            .and_then(|c| c.config.as_ref())
            .and_then(|cfg| cfg.model.clone());
        let event = RunTelemetryEvent {
            seq: 0,
            timestamp,
            run_id: sanitize_telemetry_run_id(run_id),
            chat_id: chat_id.to_owned(),
            root_chat_id,
            depth,
            role,
            harness,
            model,
            kind,
            tokens,
            cost_usd: None,
            no_action_turn: false,
            failure_class,
            payload,
        };
        if let Err(err) = self.telemetry.record(event) {
            tracing::debug!(error = %err, "telemetry record skipped");
        }
    }

    /// Resolves the tree root ID for a chat, falling back to `chat_id` itself.
    pub fn root_id_for_chat(&self, workspace: &WorkspaceHost, chat_id: &str) -> String {
        if let Ok(Some(chat)) = workspace.thread(chat_id) {
            if let Some(root) = chat.root_chat_id.filter(|s| !s.trim().is_empty()) {
                return root;
            }
            if let Some(parent) = chat.parent_thread_id.filter(|s| !s.trim().is_empty()) {
                // Walk up defensively in case an intermediate chat lacked root_chat_id.
                if let Ok(chats) = workspace.read_threads() {
                    let by_id: HashMap<&str, &Thread> =
                        chats.iter().map(|c| (c.id.as_str(), c)).collect();
                    let mut cur = parent;
                    let mut seen = HashSet::new();
                    seen.insert(chat_id.to_owned());
                    while seen.insert(cur.clone()) {
                        if let Some(c) = by_id.get(cur.as_str()) {
                            if let Some(r) = c.root_chat_id.as_deref().filter(|s| !s.trim().is_empty())
                            {
                                return r.to_owned();
                            }
                            if let Some(p) =
                                c.parent_thread_id.as_deref().filter(|s| !s.trim().is_empty())
                            {
                                cur = p.to_owned();
                                continue;
                            }
                        }
                        break;
                    }
                    return cur;
                }
                return parent;
            }
        }
        chat_id.to_owned()
    }

    /// Resolves a scope/root ID from an explicit override or caller chat ID.
    pub fn resolve_scope_id(
        &self,
        workspace: &WorkspaceHost,
        explicit: Option<&str>,
        chat_id: Option<&str>,
    ) -> Result<String, RpcError> {
        if let Some(s) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(s.to_owned());
        }
        if let Some(cid) = chat_id.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(self.root_id_for_chat(workspace, cid));
        }
        Err(RpcError::BadParams(
            "scopeId/rootId or chatId is required".to_owned(),
        ))
    }
}

fn sanitize_telemetry_run_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .take(120)
        .collect();
    if cleaned.is_empty() || matches!(cleaned.as_str(), "." | "..") {
        "default".to_owned()
    } else {
        cleaned
    }
}

/// Returns `true` for all 35 Meta-Harness RPC methods handled by `meta_harness_rpc`.
pub fn is_meta_harness_method(method: &str) -> bool {
    matches!(
        method,
        methods::SEARCH_THREADS
            | methods::DISCOVER_SPACES
            | methods::READ_THREAD_VIEW
            | methods::TREE_POLICY_GET
            | methods::TREE_POLICY_SET
            | methods::RECORD_PROGRESS_NOTE
            | methods::INBOX_READ
            | methods::INBOX_COUNT
            | methods::START_DRAFT_THREADS
            | methods::STOP_TREE_CASCADE
            | methods::CREATE_ISOLATED_WORKTREE
            | methods::ARTIFACT_READ
            | methods::ARTIFACT_WRITE
            | methods::ARTIFACT_PATCH
            | methods::ARTIFACT_LIST
            | methods::ARTIFACT_COPY
            | methods::ARTIFACT_EXPORT
            | methods::BOARD_POST
            | methods::BOARD_READ
            | methods::BOARD_CLAIM
            | methods::BOARD_RELEASE
            | methods::BOARD_VOTE
            | methods::BOARD_TALLY
            | methods::VERIFY_THREAD
            | methods::MEMORY_UPSERT
            | methods::MEMORY_DELETE
            | methods::MEMORY_LIST
            | methods::MEMORY_SEARCH
            | methods::MEMORY_SNAPSHOT
            | methods::REFINE_RECORD
            | methods::REFINE_ROLLBACK
            | methods::COORDINATOR_GOAL
            | methods::EVENT_WAKE_POLICY
            | methods::TELEMETRY_SUMMARY
            | methods::CODEMODE_EXEC
    )
}

// -----------------------------------------------------------------------------
// RPC parameter types
// -----------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SearchThreadsParams {
    #[serde(alias = "query")]
    q: Option<String>,
    file: Option<String>,
    tree: Option<String>,
    status: Option<String>,
    include_archived: bool,
    limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct DiscoverSpacesParams {
    query: Option<String>,
    #[serde(alias = "device")]
    device_id: Option<String>,
    #[serde(default = "default_true")]
    include_worktrees: bool,
    has_active_threads: Option<bool>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadThreadViewParams {
    #[serde(alias = "id")]
    chat_id: String,
    #[serde(default)]
    mode: Option<ReadThreadMode>,
    #[serde(default)]
    start: Option<isize>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    role_glob: Option<String>,
    #[serde(default, alias = "query")]
    pattern: Option<String>,
    #[serde(default)]
    question: Option<String>,
    #[serde(default)]
    max_chars_per_message: Option<usize>,
    #[serde(default)]
    include_reasoning: bool,
    #[serde(default = "default_true")]
    include_tools: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TreePolicyGetParams {
    #[serde(alias = "rootChatId", alias = "chatId")]
    root_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TreePolicySetParams {
    #[serde(default, alias = "rootChatId", alias = "chatId")]
    root_id: Option<String>,
    policy: DelegationPolicy,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordProgressNoteParams {
    chat_id: String,
    message: String,
    #[serde(default)]
    tree_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InboxReadParams {
    chat_id: String,
    #[serde(default)]
    sender: Option<String>,
    #[serde(default)]
    class: Option<InboxClass>,
    #[serde(default)]
    since_ms: Option<i64>,
    #[serde(default)]
    before_ms: Option<i64>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InboxCountParams {
    chat_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartDraftThreadsParams {
    #[serde(alias = "ids")]
    chat_ids: Vec<String>,
    #[serde(default)]
    prompts: HashMap<String, String>,
    #[serde(default)]
    prompt: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopTreeCascadeParams {
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(
        default,
        alias = "target",
        alias = "chat",
        alias = "rootId",
        alias = "rootChatId",
        alias = "id"
    )]
    target_chat_id: Option<String>,
    #[serde(default)]
    current_turn: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateIsolatedWorktreeParams {
    #[serde(default, alias = "repo")]
    repo_root: Option<String>,
    #[serde(default)]
    worktrees_root: Option<String>,
    #[serde(alias = "chatId")]
    thread_id: String,
    #[serde(alias = "branch")]
    branch_name: String,
    #[serde(default, alias = "stackedOn")]
    stacked_on_ref: Option<String>,
    #[serde(default)]
    space_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactReadParams {
    #[serde(default, alias = "rootId")]
    scope_id: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
    path: String,
    #[serde(default)]
    revision: Option<u64>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactWriteParams {
    #[serde(default, alias = "rootId")]
    scope_id: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
    path: String,
    content: String,
    #[serde(default)]
    expected_revision: Option<u64>,
    #[serde(default)]
    content_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactPatchParams {
    #[serde(default, alias = "rootId")]
    scope_id: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
    path: String,
    #[serde(alias = "target")]
    old_str: String,
    #[serde(alias = "replacement")]
    new_str: String,
    #[serde(default)]
    expected_revision: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ArtifactListParams {
    #[serde(alias = "rootId")]
    scope_id: Option<String>,
    chat_id: Option<String>,
    prefix: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactCopyParams {
    #[serde(default, alias = "fromScopeId", alias = "rootId")]
    scope_id: Option<String>,
    #[serde(default)]
    to_scope_id: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(alias = "from")]
    from_path: String,
    #[serde(alias = "to")]
    to_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactExportParams {
    #[serde(default, alias = "rootId")]
    scope_id: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(alias = "path")]
    artifact_path: String,
    #[serde(default)]
    workspace_root: Option<String>,
    #[serde(default)]
    dest_rel_path: Option<String>,
    #[serde(default)]
    destination: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardPostParams {
    #[serde(default, alias = "rootChatId")]
    root_id: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
    topic: String,
    #[serde(alias = "message")]
    body: String,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    metadata: Option<Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct BoardReadParams {
    #[serde(alias = "rootChatId")]
    root_id: Option<String>,
    chat_id: Option<String>,
    topic: Option<String>,
    since_seq: u64,
    limit: Option<usize>,
    include_claims: bool,
    include_expired_claims: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardClaimParams {
    #[serde(default, alias = "rootChatId")]
    root_id: Option<String>,
    #[serde(default, alias = "ownerChatId")]
    chat_id: Option<String>,
    key: String,
    #[serde(default, alias = "ttlS")]
    ttl_secs: Option<u64>,
    #[serde(default)]
    write_scopes: Vec<String>,
    #[serde(default)]
    blocked_by: Vec<String>,
    #[serde(default)]
    note: String,
    #[serde(default)]
    expected_revision: Option<u64>,
    #[serde(default)]
    strict_write_scopes: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardReleaseParams {
    #[serde(default, alias = "rootChatId")]
    root_id: Option<String>,
    #[serde(default, alias = "ownerChatId")]
    chat_id: Option<String>,
    key: String,
    #[serde(default, alias = "completed")]
    mark_completed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardVoteParams {
    #[serde(default, alias = "rootChatId")]
    root_id: Option<String>,
    #[serde(default, alias = "voterChatId")]
    chat_id: Option<String>,
    proposal_id: String,
    choice: String,
    #[serde(default)]
    rationale: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardTallyParams {
    #[serde(default, alias = "rootChatId")]
    root_id: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
    proposal_id: String,
    #[serde(default)]
    quorum: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyThreadParams {
    #[serde(alias = "id", alias = "chat")]
    target_chat_id: String,
    #[serde(default, alias = "spec")]
    acceptance_spec: String,
    #[serde(default)]
    repo_diff: String,
    #[serde(default)]
    changed_files: Vec<String>,
    #[serde(default, alias = "checks")]
    check_commands: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default, alias = "harness")]
    verifier_harness: Option<HarnessId>,
    #[serde(default, alias = "model")]
    verifier_model: Option<String>,
    #[serde(default)]
    findings: Vec<VerifyFinding>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryUpsertParams {
    #[serde(default)]
    id: Option<String>,
    #[serde(default = "default_memory_kind")]
    kind: MemoryKind,
    #[serde(default)]
    scope: Option<MemoryScope>,
    #[serde(default)]
    scope_id: Option<String>,
    #[serde(default, alias = "key")]
    path: String,
    #[serde(default)]
    title: String,
    content: String,
    #[serde(default)]
    metadata: Value,
    #[serde(default)]
    source: String,
}

fn default_memory_kind() -> MemoryKind {
    MemoryKind::Memory
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryDeleteParams {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    scope: Option<MemoryScope>,
    #[serde(default)]
    scope_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct MemoryListParams {
    kind: Option<MemoryKind>,
    scope: Option<MemoryScope>,
    scope_id: Option<String>,
    path_prefix: Option<String>,
    limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemorySearchParams {
    query: String,
    #[serde(default)]
    kind: Option<MemoryKind>,
    #[serde(default)]
    scope: Option<MemoryScope>,
    #[serde(default)]
    scope_id: Option<String>,
    #[serde(default)]
    limit: usize,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct MemorySnapshotParams {
    space_id: Option<String>,
    project_id: Option<String>,
    scope: Option<MemoryScope>,
    scope_id: Option<String>,
    #[serde(default = "default_snapshot_max_chars")]
    max_chars: usize,
}

fn default_snapshot_max_chars() -> usize {
    8_000
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefineRecordParams {
    trigger: String,
    #[serde(default)]
    evidence: String,
    #[serde(default)]
    outcome: String,
    #[serde(default)]
    ops: Vec<RefinementOp>,
    #[serde(default)]
    changes: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefineRollbackParams {
    #[serde(alias = "id")]
    refinement_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoordinatorGoalParams {
    action: String,
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(default)]
    coordinator_chat_id: Option<String>,
    #[serde(default)]
    space_id: Option<String>,
    #[serde(default, alias = "id")]
    goal_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    kind: Option<GoalKind>,
    #[serde(default)]
    swarm_shape: Option<SwarmShape>,
    #[serde(default)]
    budget_usd: Option<f64>,
    #[serde(default)]
    max_concurrent: Option<u16>,
    #[serde(default)]
    allowed_models: Vec<String>,
    #[serde(default)]
    approved: Option<bool>,
    #[serde(default)]
    value: Option<f64>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    docs: Option<CoordinatorDocs>,
    #[serde(default)]
    doc_kind: Option<CoordinatorDocKind>,
    #[serde(default)]
    content: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventWakePolicyParams {
    action: String,
    #[serde(default)]
    space_id: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(default, alias = "targetChatId", alias = "target")]
    thread_id: Option<String>,
    #[serde(default)]
    event: Option<WakeEventKind>,
    #[serde(default)]
    rule_action: Option<WakeAction>,
    #[serde(default)]
    rules: Vec<EventWakeRule>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TelemetrySummaryParams {
    run_id: Option<String>,
    #[serde(alias = "rootId")]
    root_chat_id: Option<String>,
    chat_id: Option<String>,
    since_secs: Option<u64>,
    expected_topology: Option<ExpectedTopology>,
    include_events: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodemodeExecParams {
    code: String,
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    resume_from_run_id: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default, alias = "timeoutSecs")]
    timeout_secs: Option<u64>,
    #[serde(default)]
    max_host_calls: Option<usize>,
    #[serde(default)]
    max_output_bytes: Option<usize>,
    #[serde(default)]
    max_log_bytes: Option<usize>,
    #[serde(default)]
    memory_limit_bytes: Option<usize>,
}

// -----------------------------------------------------------------------------
// EngineRpc dispatch helpers
// -----------------------------------------------------------------------------

fn push_dsl_filter(q: &mut String, key: &str, value: Option<&str>) {
    let Some(v) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    if !q.is_empty() {
        q.push(' ');
    }
    q.push_str(key);
    q.push(':');
    if v.chars().any(char::is_whitespace) {
        q.push('"');
        for ch in v.chars() {
            if ch == '"' || ch == '\\' {
                q.push('\\');
            }
            q.push(ch);
        }
        q.push('"');
    } else {
        q.push_str(v);
    }
}

fn event_belongs_to_tree(event: &RunTelemetryEvent, root_chat_id: &str) -> bool {
    event.root_chat_id.as_deref() == Some(root_chat_id) || event.chat_id == root_chat_id
}

fn chat_sender_label(chat: &Thread) -> String {
    let short: String = chat.id.chars().take(8).collect();
    match chat
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        Some(title) => format!("{title} ({short})"),
        None => short,
    }
}

fn summarize_events(
    events: &[RunTelemetryEvent],
    expected_topology: Option<&ExpectedTopology>,
) -> pacific_proto::RunMetricsSummary {
    let mut total_steps = 0u64;
    let mut no_action_turns = 0u64;
    let mut total_tokens = pacific_proto::TokenUsageBreakdown::default();
    let mut total_cost_usd = 0.0f64;
    let mut tool_calls = 0u64;
    let mut refused_actions = 0u64;
    let mut doom_loops = 0u64;
    let mut last_failure: Option<FailureClass> = None;
    let mut terminated_failure: Option<FailureClass> = None;

    for event in events {
        match event.kind {
            RunTelemetryEventKind::StepCompleted => total_steps = total_steps.saturating_add(1),
            RunTelemetryEventKind::ToolCalled => tool_calls = tool_calls.saturating_add(1),
            RunTelemetryEventKind::ToolRefused => {
                refused_actions = refused_actions.saturating_add(1);
            }
            RunTelemetryEventKind::DoomLoopDetected => {
                doom_loops = doom_loops.saturating_add(1);
            }
            _ => {}
        }
        if event.no_action_turn {
            no_action_turns = no_action_turns.saturating_add(1);
        }
        if let Some(tokens) = &event.tokens {
            total_tokens.accumulate(tokens);
        }
        if let Some(cost) = event.cost_usd
            && cost.is_finite()
            && cost >= 0.0
        {
            total_cost_usd += cost;
        }
        if let Some(fc) = event.failure_class {
            last_failure = Some(fc);
            if event.kind == RunTelemetryEventKind::RunTerminated {
                terminated_failure = Some(fc);
            }
        }
    }

    let failure_class = terminated_failure.or(last_failure);
    let cache_hit_rate = total_tokens.cache_hit_rate();
    let adherence = expected_topology
        .map(|topo| crate::telemetry::compute_adherence(events, total_cost_usd, topo));

    pacific_proto::RunMetricsSummary {
        total_steps,
        no_action_turns,
        total_tokens,
        cache_hit_rate,
        total_cost_usd,
        tool_calls,
        refused_actions,
        doom_loops,
        failure_class,
        adherence,
    }
}

fn resolve_root_in_chats(chat_id: &str, all_chats: &[Thread]) -> String {
    let by_id: HashMap<&str, &Thread> = all_chats.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut cur = chat_id;
    let mut seen = HashSet::new();
    seen.insert(cur);
    while let Some(c) = by_id.get(cur) {
        if let Some(r) = c.root_chat_id.as_deref().filter(|s| !s.trim().is_empty()) {
            return r.to_owned();
        }
        if let Some(p) = c.parent_thread_id.as_deref().filter(|s| !s.trim().is_empty())
            && seen.insert(p)
        {
            cur = p;
            continue;
        }
        break;
    }
    cur.to_owned()
}

/// Computes the effective tree depth for `chat_id`, taking the max of stored
/// `chat.depth` and the cycle-safe walked parent chain length.
pub(crate) fn effective_depth(all_chats: &[Thread], chat_id: &str) -> u8 {
    let by_id: HashMap<&str, &Thread> = all_chats.iter().map(|c| (c.id.as_str(), c)).collect();
    let stored = by_id.get(chat_id).map_or(0, |c| c.depth);
    let mut walked = 0u8;
    let mut seen = HashSet::new();
    seen.insert(chat_id);
    let mut cursor = by_id
        .get(chat_id)
        .and_then(|c| c.parent_thread_id.as_deref());
    while let Some(parent_id) = cursor {
        if !seen.insert(parent_id) {
            break;
        }
        walked = walked.saturating_add(1);
        cursor = by_id
            .get(parent_id)
            .and_then(|c| c.parent_thread_id.as_deref());
    }
    stored.max(walked)
}

fn match_absolute_root(dest_path: &Path, candidate_roots: &[PathBuf]) -> Option<(PathBuf, String)> {
    let mut best: Option<(usize, PathBuf, String)> = None;
    for canon_root in candidate_roots {
        let mut prefix = PathBuf::new();
        for comp in dest_path.components() {
            prefix.push(comp);
            if let Ok(prefix_canon) = std::fs::canonicalize(&prefix)
                && prefix_canon == *canon_root
                && let Ok(rel_path) = dest_path.strip_prefix(&prefix)
            {
                let mut has_parent = false;
                let mut has_normal = false;
                for rc in rel_path.components() {
                    match rc {
                        std::path::Component::ParentDir => has_parent = true,
                        std::path::Component::Normal(_) => has_normal = true,
                        _ => {}
                    }
                }
                if !has_parent && has_normal {
                    let score = canon_root.components().count();
                    let rel_str = rel_path.to_string_lossy().into_owned();
                    if best.as_ref().is_none_or(|(b_score, _, _)| score > *b_score) {
                        best = Some((score, canon_root.clone(), rel_str));
                    }
                }
            }
        }
    }
    best.map(|(_, root, rel)| (root, rel))
}

impl EngineRpc {
    fn authenticated_agent_chat(&self) -> Result<Option<String>, RpcError> {
        match pacific_rpc::caller() {
            pacific_rpc::Caller::Local => Ok(None),
            pacific_rpc::Caller::Peer { .. } => Err(RpcError::Failed(
                "forbidden: peer callers cannot invoke meta-harness RPCs directly".to_owned(),
            )),
            pacific_rpc::Caller::Agent { thread: Some(chat) } => {
                let trimmed = chat.trim();
                if trimmed.is_empty() {
                    Err(RpcError::Failed(
                        "forbidden: missing authenticated agent chat id".to_owned(),
                    ))
                } else {
                    Ok(Some(trimmed.to_owned()))
                }
            }
            pacific_rpc::Caller::Agent { thread: None } => Err(RpcError::Failed(
                "forbidden: agent caller has no authenticated chat id".to_owned(),
            )),
        }
    }

    fn caller_chat_ceiling(
        &self,
        chat_id: &str,
    ) -> (pacific_proto::SandboxLevel, pacific_proto::AccessMode) {
        self.workspace()
            .thread(chat_id)
            .ok()
            .flatten()
            .and_then(|c| c.config)
            .map(|cfg| (cfg.sandbox, cfg.access))
            .unwrap_or((
                pacific_proto::SandboxLevel::ReadOnly,
                pacific_proto::AccessMode::Supervised,
            ))
    }

    fn assert_agent_full_access(&self, chat_id: &str) -> Result<(), RpcError> {
        let (_, access) = self.caller_chat_ceiling(chat_id);
        if access != pacific_proto::AccessMode::FullAccess {
            return Err(RpcError::Failed(
                "forbidden: this action requires full access on the calling chat".to_owned(),
            ));
        }
        Ok(())
    }

    fn assert_agent_writable_sandbox(&self, chat_id: &str) -> Result<(), RpcError> {
        let (sandbox, _) = self.caller_chat_ceiling(chat_id);
        if sandbox == pacific_proto::SandboxLevel::ReadOnly {
            return Err(RpcError::Failed(
                "forbidden: read-only sandbox cannot perform this write action".to_owned(),
            ));
        }
        Ok(())
    }

    fn is_chat_self_or_descendant(
        &self,
        ancestor_id: &str,
        target_id: &str,
    ) -> Result<bool, RpcError> {
        if ancestor_id == target_id {
            return Ok(true);
        }
        let all_chats = self
            .workspace()
            .read_threads()
            .map_err(|e| RpcError::Failed(e.to_string()))?;
        Ok(build_ancestry_chain(target_id, &all_chats)
            .iter()
            .any(|id| id == ancestor_id))
    }

    pub(super) fn assert_agent_owns_or_descendant(
        &self,
        agent_chat: &str,
        target_id: &str,
    ) -> Result<(), RpcError> {
        if !self.is_chat_self_or_descendant(agent_chat, target_id)? {
            return Err(RpcError::Failed(format!(
                "forbidden: chat '{target_id}' is not '{agent_chat}' or a descendant"
            )));
        }
        Ok(())
    }

    fn assert_agent_memory_write_allowed(
        &self,
        agent_chat: &str,
        scope: MemoryScope,
        scope_id: Option<&str>,
    ) -> Result<(), RpcError> {
        match scope {
            MemoryScope::Global => Err(RpcError::Failed(
                "forbidden: agents cannot write global memory".to_owned(),
            )),
            MemoryScope::Thread => {
                let target = scope_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        RpcError::Failed(
                            "forbidden: thread memory write requires a target chat scopeId"
                                .to_owned(),
                        )
                    })?;
                self.assert_agent_owns_or_descendant(agent_chat, target)
            }
            MemoryScope::Space | MemoryScope::Project => {
                self.assert_agent_writable_sandbox(agent_chat)?;
                let target = scope_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        RpcError::Failed(
                            "forbidden: space/project memory write requires scopeId".to_owned(),
                        )
                    })?;
                let caller_space = self
                    .workspace()
                    .thread(agent_chat)
                    .map_err(|e| RpcError::Failed(e.to_string()))?
                    .and_then(|c| c.space_id);
                if caller_space.as_deref() != Some(target) {
                    return Err(RpcError::Failed(
                        "forbidden: space/project memory scopeId does not match caller chat's space"
                            .to_owned(),
                    ));
                }
                Ok(())
            }
        }
    }

    fn assert_agent_refinement_op_allowed(
        &self,
        agent_chat: &str,
        op: &RefinementOp,
    ) -> Result<(), RpcError> {
        let mh = self.meta_harness();
        match op {
            RefinementOp::Create(req) => {
                self.assert_agent_memory_write_allowed(
                    agent_chat,
                    req.scope,
                    req.scope_id.as_deref(),
                )?;
                if let Some(id) = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    && let Some(existing) = mh
                        .memory
                        .get(id)
                        .map_err(|e| RpcError::Failed(e.to_string()))?
                {
                    self.assert_agent_memory_write_allowed(
                        agent_chat,
                        existing.scope,
                        existing.scope_id.as_deref(),
                    )?;
                }
                Ok(())
            }
            RefinementOp::Update { id, .. } | RefinementOp::Delete { id } => {
                if let Some(existing) = mh
                    .memory
                    .get(id)
                    .map_err(|e| RpcError::Failed(e.to_string()))?
                {
                    self.assert_agent_memory_write_allowed(
                        agent_chat,
                        existing.scope,
                        existing.scope_id.as_deref(),
                    )?;
                }
                Ok(())
            }
        }
    }

    fn agent_read_context(
        &self,
        agent_chat: &str,
    ) -> Result<(Option<String>, String, HashSet<String>, Vec<Thread>), RpcError> {
        let all_chats = self
            .workspace()
            .read_threads()
            .map_err(|e| RpcError::Failed(e.to_string()))?;
        let caller_space = all_chats
            .iter()
            .find(|c| c.id == agent_chat)
            .and_then(|c| c.space_id.clone());
        let caller_root = resolve_root_in_chats(agent_chat, &all_chats);
        let mut tree_chat_ids = HashSet::new();
        tree_chat_ids.insert(agent_chat.to_owned());
        tree_chat_ids.insert(caller_root.clone());
        for c in &all_chats {
            if resolve_root_in_chats(&c.id, &all_chats) == caller_root {
                tree_chat_ids.insert(c.id.clone());
            }
        }
        Ok((caller_space, caller_root, tree_chat_ids, all_chats))
    }

    fn agent_can_read_memory(
        scope: MemoryScope,
        scope_id: Option<&str>,
        caller_space: Option<&str>,
        tree_chat_ids: &HashSet<String>,
    ) -> bool {
        match scope {
            MemoryScope::Global => true,
            MemoryScope::Space | MemoryScope::Project => {
                caller_space.is_some() && scope_id == caller_space
            }
            MemoryScope::Thread => scope_id.is_some_and(|id| tree_chat_ids.contains(id)),
        }
    }

    fn agent_can_read_chat(
        agent_chat: &str,
        target: &Thread,
        caller_space: Option<&str>,
        caller_root: &str,
        all_chats: &[Thread],
    ) -> bool {
        if target.id == agent_chat {
            return true;
        }
        if resolve_root_in_chats(&target.id, all_chats) == caller_root {
            return true;
        }
        caller_space.is_some() && target.space_id.as_deref() == caller_space
    }

    fn resolve_caller_scope_and_actor(
        &self,
        agent: Option<&str>,
        explicit_scope: Option<&str>,
        claimed_chat: Option<&str>,
    ) -> Result<(String, String), RpcError> {
        let mh = self.meta_harness();
        if let Some(agent_chat) = agent {
            if let Some(claimed) = claimed_chat.map(str::trim).filter(|s| !s.is_empty())
                && claimed != agent_chat
            {
                return Err(RpcError::Failed(
                    "forbidden: chatId does not match authenticated agent".to_owned(),
                ));
            }
            let caller_root = mh.root_id_for_chat(self.workspace(), agent_chat);
            if let Some(scope) = explicit_scope.map(str::trim).filter(|s| !s.is_empty())
                && scope != caller_root
            {
                return Err(RpcError::Failed(
                    "forbidden: cross-tree scope access denied".to_owned(),
                ));
            }
            Ok((caller_root, agent_chat.to_owned()))
        } else {
            let scope = mh.resolve_scope_id(self.workspace(), explicit_scope, claimed_chat)?;
            let actor = claimed_chat
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&scope)
                .to_owned();
            Ok((scope, actor))
        }
    }

    pub(crate) fn allowed_workspace_roots(&self, chat: Option<&Thread>) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        let Some(chat) = chat else {
            return roots;
        };
        if let Some(space_id) = chat
            .space_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Some(space) = self.workspace().space(space_id).ok().flatten() else {
                return roots;
            };
            let space_path = space.path.trim();
            if space_path.is_empty() {
                return roots;
            }
            let Ok(space_canon) = std::fs::canonicalize(space_path) else {
                return roots;
            };
            if let Some(cwd) = chat
                .cwd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && let Ok(cwd_canon) = std::fs::canonicalize(cwd)
                && cwd_canon.starts_with(&space_canon)
            {
                roots.push(cwd_canon);
            }
            if !roots.contains(&space_canon) {
                roots.push(space_canon);
            }
        } else if let Some(cwd) = chat
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Ok(cwd_canon) = std::fs::canonicalize(cwd)
        {
            roots.push(cwd_canon);
        }
        roots
    }

    fn assert_path_in_allowed_roots(
        &self,
        chat: Option<&Thread>,
        path: &Path,
    ) -> Result<PathBuf, RpcError> {
        let canon = std::fs::canonicalize(path).map_err(|e| {
            RpcError::BadParams(format!("path '{}' cannot be resolved: {e}", path.display()))
        })?;
        let allowed = self.allowed_workspace_roots(chat);
        if !allowed.iter().any(|root| canon.starts_with(root)) {
            return Err(RpcError::Failed(
                "forbidden: path is outside allowed chat/space directories".to_owned(),
            ));
        }
        Ok(canon)
    }

    fn assert_agent_writable_workspace(
        &self,
        chat_id: &str,
        path: &Path,
    ) -> Result<PathBuf, RpcError> {
        self.assert_agent_writable_sandbox(chat_id)?;
        let chat = self.workspace().thread(chat_id).ok().flatten();
        self.assert_path_in_allowed_roots(chat.as_ref(), path)
    }

    pub(crate) fn lazy_index_chats(&self, chats: &[Thread]) {
        let mh = self.meta_harness();
        let sessions = self.workspace().merged_sessions(&self.sessions().watch_sessions());
        let session_by_chat: HashMap<&str, &pacific_proto::Session> =
            sessions.iter().map(|s| (s.thread_id.as_str(), s)).collect();
        let spaces = self.workspace().read_spaces().unwrap_or_default();
        let space_name_by_id: HashMap<&str, &str> = spaces
            .iter()
            .map(|s| (s.id.as_str(), s.name.as_deref().unwrap_or(s.path.as_str())))
            .collect();
        let mut child_counts: HashMap<&str, usize> = HashMap::new();
        for c in chats {
            if let Some(p) = c.parent_thread_id.as_deref() {
                *child_counts.entry(p).or_insert(0) += 1;
            }
        }
        let mut artifacts_by_scope: HashMap<&str, Vec<String>> = HashMap::new();
        let live_ids: HashSet<&str> = chats.iter().map(|c| c.id.as_str()).collect();
        {
            let mut sigs = mh
                .indexed_signatures
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sigs.retain(|id, _| live_ids.contains(id.as_str()));
        }
        let now = Utc::now();
        for chat in chats {
            let sess = session_by_chat.get(chat.id.as_str()).copied();
            let display = pacific_proto::view::display_status(chat, sess, now);
            let status = serde_json::to_value(display)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "idle".to_owned());
            let project_name = chat
                .space_id
                .as_deref()
                .and_then(|sid| space_name_by_id.get(sid).copied());
            let repo_id = chat
                .source_context
                .as_ref()
                .map(|ctx| ctx.checkout_id.as_str());
            let child_count = child_counts.get(chat.id.as_str()).copied().unwrap_or(0);
            let scope_id = chat.root_chat_id.as_deref().unwrap_or(chat.id.as_str());
            let artifact_titles = artifacts_by_scope
                .entry(scope_id)
                .or_insert_with(|| {
                    let mut titles: Vec<String> = mh
                        .artifacts
                        .list(scope_id, None)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|m| m.path)
                        .collect();
                    titles.sort();
                    titles
                })
                .clone();
            let entries = match self.read_transcript_entries(&chat.id) {
                Ok(entries) => entries,
                Err(err) => {
                    tracing::debug!(chat = %chat.id, error = %err, "skipping search re-index due to doc read error");
                    continue;
                }
            };
            let transcript_entry_count = entries.len();
            let last_entry_id = entries.last().map(|e| e.id.clone());
            let head_sha = chat
                .source_context
                .as_ref()
                .and_then(|ctx| ctx.head_sha.clone());
            let signature = ChatIndexSignature {
                last_message_at_ms: chat.last_message_at.map(|t| t.timestamp_millis()),
                last_message_preview: chat.last_message_preview.clone(),
                transcript_entry_count,
                last_entry_id,
                title: chat.title.clone(),
                device_id: chat.device_id.clone(),
                space_id: chat.space_id.clone(),
                harness: chat.config.as_ref().map(|c| c.harness),
                model: chat.config.as_ref().and_then(|c| c.model.clone()),
                isolation: chat.isolation,
                cwd: chat.cwd.clone(),
                head_sha,
                created_at_ms: chat.created_at.timestamp_millis(),
                status: status.clone(),
                archived: chat.archived,
                draft: chat.draft,
                branch: chat.branch.clone(),
                labels: chat.labels.clone(),
                project_name: project_name.map(str::to_owned),
                repo_id: repo_id.map(str::to_owned),
                child_count,
                parent_chat_id: chat.parent_thread_id.clone(),
                root_chat_id: chat.root_chat_id.clone(),
                depth: chat.depth,
                tree_path: chat.tree_path.clone(),
                artifact_titles: artifact_titles.clone(),
            };
            let unchanged = mh
                .indexed_signatures
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&chat.id)
                .is_some_and(|prev| prev == &signature);
            if unchanged {
                continue;
            }
            match mh.search_index.index_chat(
                chat,
                &status,
                project_name,
                repo_id,
                child_count,
                &entries,
                &artifact_titles,
            ) {
                Ok(()) => {
                    mh.indexed_signatures
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(chat.id.clone(), signature);
                }
                Err(err) => {
                    tracing::debug!(chat = %chat.id, error = %err, "lazy search index update failed");
                }
            }
        }
    }

    pub(crate) fn read_transcript_entries(
        &self,
        chat_id: &str,
    ) -> Result<Vec<SessionMessageEntry>, EngineError> {
        let handle = self.doc_host().open_local(chat_id)?;
        handle
            .doc()
            .read_entries()
            .map_err(|e| EngineError::Other(format!("read transcript entries for {chat_id}: {e}")))
    }

    pub(crate) async fn handle_meta_harness(
        &self,
        method: &str,
        params: Value,
    ) -> Result<RpcReply, RpcError> {
        let mh = self.meta_harness();
        let caller_agent = self.authenticated_agent_chat()?;
        match method {
            methods::SEARCH_THREADS => {
                let p: SearchThreadsParams = parse_params(params)?;
                let chats = self
                    .workspace()
                    .read_threads()
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                self.lazy_index_chats(&chats);
                let mut query = p.q.unwrap_or_default();
                push_dsl_filter(&mut query, "file", p.file.as_deref());
                push_dsl_filter(&mut query, "tree", p.tree.as_deref());
                push_dsl_filter(&mut query, "status", p.status.as_deref());
                let requested_limit = p.limit.unwrap_or(20);
                let hits = if let Some(agent_chat) = caller_agent.as_deref() {
                    let (caller_space, caller_root, _, all_chats) =
                        self.agent_read_context(agent_chat)?;
                    let chat_by_id: HashMap<&str, &Thread> =
                        all_chats.iter().map(|c| (c.id.as_str(), c)).collect();
                    // The asking thread holds the words just searched for, so it always matched
                    // best. It stays in listings by filter, and when searched for by its id.
                    let hide_self = crate::search_index::ThreadQuery::parse(&query).has_text()
                        && !query.contains(agent_chat);
                    mh.search_index.search_threads_where(&query, p.include_archived, requested_limit, &|id| {
                        !(hide_self && id == agent_chat)
                            && chat_by_id.get(id).is_some_and(|target| {
                                Self::agent_can_read_chat(
                                    agent_chat,
                                    target,
                                    caller_space.as_deref(),
                                    &caller_root,
                                    &all_chats,
                                )
                            })
                    })
                } else {
                    mh.search_index.search_threads(&query, p.include_archived, requested_limit)
                }
                .map_err(|e| RpcError::Failed(e.to_string()))?;
                let sessions = self.workspace().merged_sessions(&self.sessions().watch_sessions());
                let session_by_chat: HashMap<&str, &pacific_proto::Session> =
                    sessions.iter().map(|s| (s.thread_id.as_str(), s)).collect();
                let enriched_hits: Vec<Value> = hits
                    .into_iter()
                    .filter_map(|hit| {
                        let mut val = serde_json::to_value(&hit).ok()?;
                        if let Some(obj) = val.as_object_mut() {
                            obj.entry("threadId".to_owned())
                                .or_insert_with(|| json!(hit.chat_id));
                            if let Some(sess) = session_by_chat.get(hit.chat_id.as_str()) {
                                if let Some(ref ta) = sess.terminal_activity {
                                    obj.insert("terminalActivity".to_owned(), json!(ta));
                                }
                            }
                        }
                        Some(val)
                    })
                    .collect();
                RpcReply::value(&json!({ "hits": enriched_hits }))
            }
            methods::DISCOVER_SPACES => {
                let p: DiscoverSpacesParams = parse_params(params)?;
                let spaces = self.workspace().read_spaces().unwrap_or_default();
                let devices = self
                    .workspace()
                    .read_devices()
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let chats = self
                    .workspace()
                    .read_threads()
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let sessions = self.workspace().merged_sessions(&self.sessions().watch_sessions());
                let items = mh.search_index.discover_spaces(
                    &spaces,
                    &devices,
                    &chats,
                    &sessions,
                    p.query.as_deref(),
                    p.device_id.as_deref(),
                    p.include_worktrees,
                    p.has_active_threads,
                );
                RpcReply::value(&json!({ "spaces": items }))
            }
            methods::READ_THREAD_VIEW => {
                let p: ReadThreadViewParams = parse_params(params)?;
                let result = self.read_thread_view_inner(p, caller_agent.as_deref())?;
                RpcReply::value(&result)
            }
            methods::TREE_POLICY_GET => {
                let p: TreePolicyGetParams = parse_params(params)?;
                let root_id = if let Some(agent_chat) = caller_agent.as_deref() {
                    let caller_root = mh.root_id_for_chat(self.workspace(), agent_chat);
                    if let Some(explicit) = p.root_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        && explicit != caller_root
                    {
                        return Err(RpcError::Failed(
                            "forbidden: cross-tree policy read denied".to_owned(),
                        ));
                    }
                    caller_root
                } else {
                    self.meta_harness()
                        .resolve_scope_id(
                            self.workspace(),
                            p.root_id.as_deref(),
                            p.root_id.as_deref(),
                        )
                        .unwrap_or_else(|_| "default".to_owned())
                };
                let policy = mh.governance.get_policy(&root_id);
                RpcReply::value(&json!({ "rootId": root_id, "policy": policy }))
            }
            methods::TREE_POLICY_SET => {
                if caller_agent.is_some() {
                    return Err(RpcError::Failed(
                        "forbidden: only the person can modify tree policy".to_owned(),
                    ));
                }
                let p: TreePolicySetParams = parse_params(params)?;
                let root_id = p
                    .root_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default")
                    .to_owned();
                let policy = mh.governance.set_policy(&root_id, p.policy);
                RpcReply::value(&json!({ "rootId": root_id, "policy": policy }))
            }
            methods::RECORD_PROGRESS_NOTE => {
                let p: RecordProgressNoteParams = parse_params(params)?;
                if let Some(agent_chat) = caller_agent.as_deref() {
                    self.assert_agent_owns_or_descendant(agent_chat, &p.chat_id)?;
                }
                let tree_path = p.tree_path.or_else(|| {
                    self.workspace()
                        .thread(&p.chat_id)
                        .ok()
                        .flatten()
                        .and_then(|c| c.tree_path)
                });
                let note = mh
                    .governance
                    .record_progress_note(&p.chat_id, tree_path, &p.message)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let _ = self
                    .sessions()
                    .delegations()
                    .set_task_progress_note(&p.chat_id, Some(note.message.clone()));
                RpcReply::value(&note)
            }
            methods::INBOX_READ => {
                let p: InboxReadParams = parse_params(params)?;
                if let Some(agent_chat) = caller_agent.as_deref()
                    && p.chat_id != agent_chat
                {
                    return Err(RpcError::Failed(
                        "forbidden: agents can only read their own inbox".to_owned(),
                    ));
                }
                let filter = InboxFilter {
                    sender: p.sender,
                    class: p.class,
                    since: p.since_ms.and_then(DateTime::<Utc>::from_timestamp_millis),
                    before: p.before_ms.and_then(DateTime::<Utc>::from_timestamp_millis),
                    key: p.key,
                    limit: p.limit,
                };
                let messages = mh.governance.read_inbox(&p.chat_id, filter);
                RpcReply::value(&json!({ "chatId": p.chat_id, "messages": messages }))
            }
            methods::INBOX_COUNT => {
                let p: InboxCountParams = parse_params(params)?;
                if let Some(agent_chat) = caller_agent.as_deref()
                    && p.chat_id != agent_chat
                {
                    return Err(RpcError::Failed(
                        "forbidden: agents can only count their own inbox".to_owned(),
                    ));
                }
                let count = mh.governance.count_inbox(&p.chat_id);
                RpcReply::value(&count)
            }
            methods::START_DRAFT_THREADS => {
                let p: StartDraftThreadsParams = parse_params(params)?;
                let mut seen_ids = HashSet::new();
                let chat_ids: Vec<String> = p
                    .chat_ids
                    .into_iter()
                    .filter(|id| seen_ids.insert(id.clone()))
                    .collect();
                let sender_chat = caller_agent
                    .as_deref()
                    .and_then(|cid| self.workspace().thread(cid).ok().flatten());
                let all_chats = self
                    .workspace()
                    .read_threads()
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                if let Some(agent_chat) = caller_agent.as_deref() {
                    let sender = sender_chat.as_ref().ok_or_else(|| {
                        RpcError::Failed(format!("forbidden: caller chat '{agent_chat}' not found"))
                    })?;
                    let caller_root = mh.root_id_for_chat(self.workspace(), agent_chat);
                    for chat_id in &chat_ids {
                        if chat_id == agent_chat
                            || !self.is_chat_self_or_descendant(agent_chat, chat_id)?
                            || mh.root_id_for_chat(self.workspace(), chat_id) != caller_root
                        {
                            return Err(RpcError::Failed(format!(
                                "forbidden: '{chat_id}' is not a descendant of '{agent_chat}'"
                            )));
                        }
                        let target = all_chats
                            .iter()
                            .find(|c| c.id == *chat_id)
                            .ok_or_else(|| {
                                RpcError::Failed(format!(
                                    "forbidden: target chat '{chat_id}' not found"
                                ))
                            })?;
                        if !target.draft {
                            continue;
                        }
                        if p.prompts
                            .get(chat_id)
                            .map(String::as_str)
                            .or(p.prompt.as_deref())
                            .map(str::trim)
                            .is_some_and(|s| !s.is_empty())
                        {
                            mh.governance
                                .check_message_allowed(sender, target, &all_chats, false)
                                .map_err(|e| RpcError::Failed(e.to_string()))?;
                        }
                    }
                }
                let sender_label = sender_chat.as_ref().map(chat_sender_label);
                let mut started = Vec::new();
                for chat_id in chat_ids {
                    let Some(target) = all_chats.iter().find(|c| c.id == chat_id) else {
                        continue;
                    };
                    if !target.draft {
                        continue;
                    }
                    self.doc_host()
                        .give_worktree_if_isolated(&chat_id)
                        .await
                        .map_err(|e| RpcError::Failed(format!("no worktree for '{chat_id}': {e}")))?;
                    if self
                        .workspace()
                        .set_thread_draft(&chat_id, false)
                        .map_err(|e| RpcError::Failed(e.to_string()))?
                    {
                        if let Some(prompt) = p
                            .prompts
                            .get(&chat_id)
                            .map(String::as_str)
                            .or(p.prompt.as_deref())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            let body = if let Some(agent_chat) = caller_agent.as_deref() {
                                let delegated = target.child_kind == Some(ChildKind::Subagent)
                                    && target.parent_thread_id.as_deref() == Some(agent_chat);
                                let lbl = sender_label.as_deref().unwrap_or(agent_chat);
                                pacific_proto::agent_messages::attributed(
                                    Some((agent_chat, lbl)),
                                    &chat_id,
                                    prompt,
                                    delegated,
                                )
                            } else {
                                prompt.to_owned()
                            };
                            self.doc_host()
                                .queue_message(&chat_id, &body, Vec::new())
                                .map_err(|e| {
                                    RpcError::Failed(format!(
                                        "failed to queue initial prompt for '{chat_id}': {e}"
                                    ))
                                })?;
                        }
                        started.push(chat_id);
                    }
                }
                RpcReply::value(&json!({ "started": started }))
            }
            methods::STOP_TREE_CASCADE => {
                let p: StopTreeCascadeParams = parse_params(params)?;
                if let Some(agent_chat) = caller_agent.as_deref()
                    && let Some(claimed) = p
                        .chat_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    && claimed != agent_chat
                {
                    return Err(RpcError::Failed(
                        "forbidden: chatId does not match authenticated agent".to_owned(),
                    ));
                }
                let target_chat_id = p
                    .target_chat_id
                    .as_deref()
                    .or(p.chat_id.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        RpcError::BadParams("targetChatId or chatId is required".to_owned())
                    })?;
                if let Some(agent_chat) = caller_agent.as_deref() {
                    self.assert_agent_owns_or_descendant(agent_chat, target_chat_id)?;
                }
                let all_chats = self
                    .workspace()
                    .read_threads()
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let descendants = self.sessions().delegations().stop_tree_cascade(
                    target_chat_id,
                    &all_chats,
                    p.current_turn.as_deref(),
                );
                for desc in &descendants {
                    crate::delegation::interrupt(self.doc_host(), desc);
                }
                RpcReply::value(&json!({
                    "rootChatId": target_chat_id,
                    "stopped": descendants,
                }))
            }
            methods::CREATE_ISOLATED_WORKTREE => {
                let p: CreateIsolatedWorktreeParams = parse_params(params)?;
                let (repo_root, worktrees_root) = if let Some(agent_chat) = caller_agent.as_deref()
                {
                    self.assert_agent_writable_sandbox(agent_chat)?;
                    self.assert_agent_owns_or_descendant(agent_chat, &p.thread_id)?;
                    if p.worktrees_root
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
                    {
                        return Err(RpcError::Failed(
                            "forbidden: agents cannot override worktreesRoot".to_owned(),
                        ));
                    }
                    let chat = self
                        .workspace()
                        .thread(agent_chat)
                        .map_err(|e| RpcError::Failed(e.to_string()))?
                        .ok_or_else(|| {
                            RpcError::Failed(format!("forbidden: caller chat '{agent_chat}' not found"))
                        })?;
                    if let Some(req_space) = p
                        .space_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && chat.space_id.as_deref() != Some(req_space)
                    {
                        return Err(RpcError::Failed(
                            "forbidden: spaceId does not match caller chat's space".to_owned(),
                        ));
                    }
                    let allowed_repo_roots = self.allowed_workspace_roots(Some(&chat));
                    let derived_repo = if let Some(raw_repo) =
                        p.repo_root.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    {
                        let canon = std::fs::canonicalize(raw_repo).map_err(|e| {
                            RpcError::BadParams(format!(
                                "repoRoot '{raw_repo}' cannot be resolved: {e}"
                            ))
                        })?;
                        if !allowed_repo_roots.iter().any(|r| canon.starts_with(r)) {
                            return Err(RpcError::Failed(
                                "forbidden: repoRoot is outside caller's space or cwd".to_owned(),
                            ));
                        }
                        canon
                    } else if let Some(first) = allowed_repo_roots.into_iter().next() {
                        first
                    } else {
                        return Err(RpcError::BadParams(
                            "caller chat has no registered space or cwd for worktree provisioning"
                                .to_owned(),
                        ));
                    };
                    (derived_repo, default_worktrees_root())
                } else {
                    let repo_root =
                        if let Some(root) = p.repo_root.as_deref().filter(|s| !s.trim().is_empty())
                        {
                            PathBuf::from(root)
                        } else if let Some(space_id) = p.space_id.as_deref() {
                            let space = self
                                .workspace()
                                .space(space_id)
                                .map_err(|e| RpcError::Failed(e.to_string()))?
                                .ok_or_else(|| {
                                    RpcError::Failed(format!("no such space: {space_id}"))
                                })?;
                            PathBuf::from(space.path)
                        } else {
                            return Err(RpcError::BadParams(
                                "repoRoot or spaceId is required".to_owned(),
                            ));
                        };
                    let worktrees_root = p
                        .worktrees_root
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(default_worktrees_root);
                    (repo_root, worktrees_root)
                };
                let provisioned = tokio::task::spawn_blocking(move || {
                    provision_worktree(ProvisionWorktreeRequest {
                        repo_root,
                        worktrees_root,
                        thread_id: p.thread_id,
                        branch_name: p.branch_name,
                        stacked_on_ref: p.stacked_on_ref,
                    })
                })
                .await
                .map_err(|e| RpcError::Failed(e.to_string()))?
                .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&json!({
                    "path": provisioned.path.to_string_lossy(),
                    "branch": provisioned.branch,
                    "baseRef": provisioned.base_ref,
                    "baseCommit": provisioned.base_commit,
                    "stacked": provisioned.stacked,
                }))
            }
            methods::ARTIFACT_READ => {
                let p: ArtifactReadParams = parse_params(params)?;
                let (scope_id, _) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.scope_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let mut artifact = mh
                    .artifacts
                    .read(&scope_id, &p.path, p.revision)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                if p.offset.is_some() || p.limit.is_some() {
                    let offset = p.offset.unwrap_or(0);
                    let limit = p.limit.unwrap_or(usize::MAX);
                    let sliced: String = artifact.content.chars().skip(offset).take(limit).collect();
                    artifact.content = sliced;
                }
                RpcReply::value(&artifact)
            }
            methods::ARTIFACT_WRITE => {
                let p: ArtifactWriteParams = parse_params(params)?;
                let (scope_id, author) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.scope_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let meta = mh
                    .artifacts
                    .write(
                        &scope_id,
                        &p.path,
                        &p.content,
                        &author,
                        p.expected_revision,
                        p.content_type.as_deref(),
                    )
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let chat = self.workspace().thread(&author).ok().flatten();
                mh.record_event(
                    &scope_id,
                    chat.as_ref(),
                    &author,
                    RunTelemetryEventKind::ArtifactMutated,
                    None,
                    json!({ "op": "write", "path": meta.path, "revision": meta.revision }),
                );
                RpcReply::value(&meta)
            }
            methods::ARTIFACT_PATCH => {
                let p: ArtifactPatchParams = parse_params(params)?;
                let (scope_id, author) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.scope_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let meta = mh
                    .artifacts
                    .patch(
                        &scope_id,
                        &p.path,
                        &p.old_str,
                        &p.new_str,
                        &author,
                        p.expected_revision,
                    )
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let chat = self.workspace().thread(&author).ok().flatten();
                mh.record_event(
                    &scope_id,
                    chat.as_ref(),
                    &author,
                    RunTelemetryEventKind::ArtifactMutated,
                    None,
                    json!({ "op": "patch", "path": meta.path, "revision": meta.revision }),
                );
                RpcReply::value(&meta)
            }
            methods::ARTIFACT_LIST => {
                let p: ArtifactListParams = parse_params(params)?;
                let (scope_id, _) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.scope_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let items = mh
                    .artifacts
                    .list(&scope_id, p.prefix.as_deref())
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&json!({ "scopeId": scope_id, "artifacts": items }))
            }
            methods::ARTIFACT_COPY => {
                let p: ArtifactCopyParams = parse_params(params)?;
                let (from_scope, author) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.scope_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let to_scope = match p.to_scope_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(ts) => {
                        if caller_agent.is_some() && ts != from_scope {
                            return Err(RpcError::Failed(
                                "forbidden: cross-tree artifact copy denied".to_owned(),
                            ));
                        }
                        ts.to_owned()
                    }
                    None => from_scope.clone(),
                };
                let meta = mh
                    .artifacts
                    .copy(&from_scope, &p.from_path, &to_scope, &p.to_path, &author)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let chat = self.workspace().thread(&author).ok().flatten();
                mh.record_event(
                    &to_scope,
                    chat.as_ref(),
                    &author,
                    RunTelemetryEventKind::ArtifactMutated,
                    None,
                    json!({ "op": "copy", "from": p.from_path, "to": meta.path, "revision": meta.revision }),
                );
                RpcReply::value(&meta)
            }
            methods::ARTIFACT_EXPORT => {
                let p: ArtifactExportParams = parse_params(params)?;
                let (scope_id, author) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.scope_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let chat = self.workspace().thread(&author).ok().flatten();
                let (export_root, dest_rel) = match (
                    p.workspace_root
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    p.dest_rel_path
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                ) {
                    (Some(root), Some(rel)) => {
                        let export_root = if let Some(agent_chat) = caller_agent.as_deref() {
                            self.assert_agent_writable_workspace(agent_chat, Path::new(root))?
                        } else {
                            PathBuf::from(root)
                        };
                        (export_root, rel.to_owned())
                    }
                    _ => {
                        let dest = p
                            .destination
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                RpcError::BadParams(
                                    "workspaceRoot+destRelPath or destination is required"
                                        .to_owned(),
                                )
                            })?;
                        let dest_path = Path::new(dest);
                        if dest_path.is_absolute() {
                            if let Some(agent_chat) = caller_agent.as_deref() {
                                self.assert_agent_writable_sandbox(agent_chat)?;
                                let allowed = self.allowed_workspace_roots(chat.as_ref());
                                match_absolute_root(dest_path, &allowed).ok_or_else(|| {
                                    RpcError::Failed(
                                        "forbidden: destination is outside allowed chat/space directories"
                                            .to_owned(),
                                    )
                                })?
                            } else {
                                let allowed = self.allowed_workspace_roots(chat.as_ref());
                                if let Some(matched) = match_absolute_root(dest_path, &allowed) {
                                    matched
                                } else {
                                    if dest_path
                                        .components()
                                        .any(|c| matches!(c, std::path::Component::ParentDir))
                                    {
                                        return Err(RpcError::BadParams(
                                            "destination must not contain parent traversal".to_owned(),
                                        ));
                                    }
                                    let mut ancestor = dest_path.parent().ok_or_else(|| {
                                        RpcError::BadParams(
                                            "destination has no parent directory".to_owned(),
                                        )
                                    })?;
                                    while !ancestor.is_dir() {
                                        ancestor = ancestor.parent().ok_or_else(|| {
                                            RpcError::BadParams(
                                                "destination has no existing ancestor directory"
                                                    .to_owned(),
                                            )
                                        })?;
                                    }
                                    let rel = dest_path.strip_prefix(ancestor).map_err(|_| {
                                        RpcError::BadParams(
                                            "destination cannot be made relative to ancestor"
                                                .to_owned(),
                                        )
                                    })?;
                                    let rel_str = rel.to_string_lossy().into_owned();
                                    if rel_str.is_empty() {
                                        return Err(RpcError::BadParams(
                                            "destination must name a file path".to_owned(),
                                        ));
                                    }
                                    (ancestor.to_path_buf(), rel_str)
                                }
                            }
                        } else {
                            let base_root = chat
                                .as_ref()
                                .and_then(|c| c.cwd.as_deref())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .or_else(|| {
                                    chat.as_ref()
                                        .and_then(|c| c.space_id.as_deref())
                                        .and_then(|sid| {
                                            self.workspace()
                                                .space(sid)
                                                .ok()
                                                .flatten()
                                                .map(|s| s.path)
                                        })
                                })
                                .ok_or_else(|| {
                                    RpcError::BadParams(
                                        "caller chat has no cwd or space root to resolve destination"
                                            .to_owned(),
                                    )
                                })?;
                            let export_root = if let Some(agent_chat) = caller_agent.as_deref() {
                                self.assert_agent_writable_workspace(
                                    agent_chat,
                                    Path::new(&base_root),
                                )?
                            } else {
                                PathBuf::from(&base_root)
                            };
                            (export_root, dest.to_owned())
                        }
                    }
                };
                let exported = mh
                    .artifacts
                    .export_to_workspace(&scope_id, &p.artifact_path, &export_root, &dest_rel)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                mh.record_event(
                    &scope_id,
                    chat.as_ref(),
                    &author,
                    RunTelemetryEventKind::ArtifactMutated,
                    None,
                    json!({ "op": "export", "path": p.artifact_path, "dest": exported.to_string_lossy() }),
                );
                RpcReply::value(&json!({ "exportedPath": exported.to_string_lossy() }))
            }
            methods::BOARD_POST => {
                let p: BoardPostParams = parse_params(params)?;
                let (root_id, author) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.root_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let post = mh
                    .tree_board
                    .post(&root_id, &p.topic, &author, &p.body, p.key.as_deref(), p.metadata)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let chat = self.workspace().thread(&author).ok().flatten();
                mh.record_event(
                    &root_id,
                    chat.as_ref(),
                    &author,
                    RunTelemetryEventKind::BoardMutated,
                    None,
                    json!({ "op": "post", "topic": post.topic, "seq": post.seq }),
                );
                RpcReply::value(&post)
            }
            methods::BOARD_READ => {
                let p: BoardReadParams = parse_params(params)?;
                let (root_id, _) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.root_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let res = mh
                    .tree_board
                    .read(&root_id, p.topic.as_deref(), p.since_seq, p.limit.unwrap_or(100))
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let mut payload = serde_json::to_value(&res)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                if p.include_claims {
                    let claims = mh
                        .tree_board
                        .list_claims(&root_id, p.include_expired_claims)
                        .map_err(|e| RpcError::Failed(e.to_string()))?;
                    payload["claims"] = serde_json::to_value(&claims).unwrap_or(Value::Array(Vec::new()));
                }
                RpcReply::value(&payload)
            }
            methods::BOARD_CLAIM => {
                let p: BoardClaimParams = parse_params(params)?;
                let (root_id, owner) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.root_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let outcome = mh
                    .tree_board
                    .claim(ClaimRequest {
                        root_id: root_id.clone(),
                        key: p.key.clone(),
                        owner_chat_id: owner.clone(),
                        ttl_secs: p.ttl_secs.unwrap_or(300),
                        write_scopes: p.write_scopes,
                        blocked_by: p.blocked_by,
                        note: p.note,
                        expected_revision: p.expected_revision,
                        strict_write_scopes: p.strict_write_scopes,
                    })
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let chat = self.workspace().thread(&owner).ok().flatten();
                mh.record_event(
                    &root_id,
                    chat.as_ref(),
                    &owner,
                    RunTelemetryEventKind::BoardMutated,
                    None,
                    json!({ "op": "claim", "key": p.key }),
                );
                RpcReply::value(&outcome)
            }
            methods::BOARD_RELEASE => {
                let p: BoardReleaseParams = parse_params(params)?;
                let (root_id, owner) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.root_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let outcome = mh
                    .tree_board
                    .release(&root_id, &p.key, &owner, p.mark_completed)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let chat = self.workspace().thread(&owner).ok().flatten();
                mh.record_event(
                    &root_id,
                    chat.as_ref(),
                    &owner,
                    RunTelemetryEventKind::BoardMutated,
                    None,
                    json!({ "op": "release", "key": p.key, "completed": p.mark_completed }),
                );
                RpcReply::value(&outcome)
            }
            methods::BOARD_VOTE => {
                let p: BoardVoteParams = parse_params(params)?;
                let (root_id, voter) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.root_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let tally = mh
                    .tree_board
                    .vote(&root_id, &p.proposal_id, &voter, &p.choice, &p.rationale)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let chat = self.workspace().thread(&voter).ok().flatten();
                mh.record_event(
                    &root_id,
                    chat.as_ref(),
                    &voter,
                    RunTelemetryEventKind::BoardMutated,
                    None,
                    json!({ "op": "vote", "proposalId": p.proposal_id, "choice": p.choice }),
                );
                RpcReply::value(&tally)
            }
            methods::BOARD_TALLY => {
                let p: BoardTallyParams = parse_params(params)?;
                let (root_id, _) = self.resolve_caller_scope_and_actor(
                    caller_agent.as_deref(),
                    p.root_id.as_deref(),
                    p.chat_id.as_deref(),
                )?;
                let tally = mh
                    .tree_board
                    .tally(&root_id, &p.proposal_id, p.quorum)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&tally)
            }
            methods::VERIFY_THREAD => {
                let p: VerifyThreadParams = parse_params(params)?;
                let verdict = self.verify_thread_inner(p, caller_agent.as_deref()).await?;
                RpcReply::value(&verdict)
            }
            methods::MEMORY_UPSERT => {
                let p: MemoryUpsertParams = parse_params(params)?;
                let (scope, scope_id) = if let Some(agent_chat) = caller_agent.as_deref() {
                    let scope = p.scope.unwrap_or(MemoryScope::Thread);
                    let scope_id = if scope == MemoryScope::Thread && p.scope_id.is_none() {
                        Some(agent_chat.to_owned())
                    } else if matches!(scope, MemoryScope::Space | MemoryScope::Project)
                        && p.scope_id
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("")
                            .is_empty()
                    {
                        self.workspace()
                            .thread(agent_chat)
                            .ok()
                            .flatten()
                            .and_then(|c| c.space_id)
                    } else {
                        p.scope_id
                    };
                    self.assert_agent_memory_write_allowed(
                        agent_chat,
                        scope,
                        scope_id.as_deref(),
                    )?;
                    if let Some(id) = p.id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        && let Some(existing) = mh
                            .memory
                            .get(id)
                            .map_err(|e| RpcError::Failed(e.to_string()))?
                    {
                        self.assert_agent_memory_write_allowed(
                            agent_chat,
                            existing.scope,
                            existing.scope_id.as_deref(),
                        )?;
                    }
                    (scope, scope_id)
                } else {
                    (p.scope.unwrap_or(MemoryScope::Global), p.scope_id)
                };
                let path = if p.path.trim().is_empty() {
                    if p.title.trim().is_empty() {
                        return Err(RpcError::BadParams("path or title is required".to_owned()));
                    }
                    p.title.trim().to_ascii_lowercase().replace(' ', "-")
                } else {
                    p.path.trim().to_owned()
                };
                let title = if p.title.trim().is_empty() {
                    path.clone()
                } else {
                    p.title.trim().to_owned()
                };
                let entry = mh
                    .memory
                    .upsert(UpsertMemoryRequest {
                        id: p.id,
                        kind: p.kind,
                        scope,
                        scope_id,
                        path,
                        title,
                        content: p.content,
                        metadata: p.metadata,
                        source: p.source,
                    })
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&entry)
            }
            methods::MEMORY_DELETE => {
                let p: MemoryDeleteParams = parse_params(params)?;
                let target_id = if let Some(id) = p.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if let Some(agent_chat) = caller_agent.as_deref()
                        && let Some(existing) = mh
                            .memory
                            .get(id)
                            .map_err(|e| RpcError::Failed(e.to_string()))?
                    {
                        self.assert_agent_memory_write_allowed(
                            agent_chat,
                            existing.scope,
                            existing.scope_id.as_deref(),
                        )?;
                    }
                    id.to_owned()
                } else if let Some(path) =
                    p.path.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    if let Some(agent_chat) = caller_agent.as_deref()
                        && let Some(scope) = p.scope
                    {
                        self.assert_agent_memory_write_allowed(
                            agent_chat,
                            scope,
                            p.scope_id.as_deref(),
                        )?;
                    }
                    let matches = mh
                        .memory
                        .list(MemoryFilter {
                            kind: None,
                            scope: p.scope,
                            scope_id: p.scope_id,
                            path_prefix: None,
                            limit: 500,
                        })
                        .map_err(|e| RpcError::Failed(e.to_string()))?;
                    let by_path: Vec<_> = matches.into_iter().filter(|e| e.path == path).collect();
                    let found = if let Some(agent_chat) = caller_agent.as_deref() {
                        if let Some(entry) = by_path.iter().find(|e| {
                            self.assert_agent_memory_write_allowed(
                                agent_chat,
                                e.scope,
                                e.scope_id.as_deref(),
                            )
                            .is_ok()
                        }) {
                            entry.clone()
                        } else if !by_path.is_empty() {
                            return Err(RpcError::Failed(
                                "forbidden: agents cannot delete memory outside their allowed scope"
                                    .to_owned(),
                            ));
                        } else {
                            return Err(RpcError::Failed(format!(
                                "memory entry not found for path '{path}'"
                            )));
                        }
                    } else {
                        by_path.into_iter().next().ok_or_else(|| {
                            RpcError::Failed(format!("memory entry not found for path '{path}'"))
                        })?
                    };
                    found.id
                } else {
                    return Err(RpcError::BadParams("id or path is required".to_owned()));
                };
                let deleted = mh
                    .memory
                    .delete(&target_id)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&json!({ "deleted": deleted, "id": target_id }))
            }
            methods::MEMORY_LIST => {
                let p: MemoryListParams = parse_params(params)?;
                let mut entries = if let Some(agent_chat) = caller_agent.as_deref() {
                    let (caller_space, _, tree_chat_ids, _) =
                        self.agent_read_context(agent_chat)?;
                    if let Some(scope) = p.scope
                        && let Some(req_id) = p
                            .scope_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        && !Self::agent_can_read_memory(
                            scope,
                            Some(req_id),
                            caller_space.as_deref(),
                            &tree_chat_ids,
                        )
                    {
                        return Err(RpcError::Failed(
                            "forbidden: memory scope is outside caller's allowed scope".to_owned(),
                        ));
                    }
                    let fetch_limit = if p.limit == 0 {
                        0
                    } else {
                        p.limit.saturating_mul(10).max(500)
                    };
                    let mut list = mh
                        .memory
                        .list(MemoryFilter {
                            kind: p.kind,
                            scope: p.scope,
                            scope_id: p.scope_id,
                            path_prefix: p.path_prefix,
                            limit: fetch_limit,
                        })
                        .map_err(|e| RpcError::Failed(e.to_string()))?;
                    list.retain(|e| {
                        Self::agent_can_read_memory(
                            e.scope,
                            e.scope_id.as_deref(),
                            caller_space.as_deref(),
                            &tree_chat_ids,
                        )
                    });
                    if p.limit > 0 {
                        list.truncate(p.limit);
                    }
                    list
                } else {
                    mh.memory
                        .list(MemoryFilter {
                            kind: p.kind,
                            scope: p.scope,
                            scope_id: p.scope_id,
                            path_prefix: p.path_prefix,
                            limit: p.limit,
                        })
                        .map_err(|e| RpcError::Failed(e.to_string()))?
                };
                if p.limit > 0 && entries.len() > p.limit {
                    entries.truncate(p.limit);
                }
                RpcReply::value(&json!({ "entries": entries }))
            }
            methods::MEMORY_SEARCH => {
                let p: MemorySearchParams = parse_params(params)?;
                let mut entries = if let Some(agent_chat) = caller_agent.as_deref() {
                    let (caller_space, _, tree_chat_ids, _) =
                        self.agent_read_context(agent_chat)?;
                    if let Some(scope) = p.scope
                        && let Some(req_id) = p
                            .scope_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        && !Self::agent_can_read_memory(
                            scope,
                            Some(req_id),
                            caller_space.as_deref(),
                            &tree_chat_ids,
                        )
                    {
                        return Err(RpcError::Failed(
                            "forbidden: memory scope is outside caller's allowed scope".to_owned(),
                        ));
                    }
                    let fetch_limit = if p.limit == 0 {
                        0
                    } else {
                        p.limit.saturating_mul(10).max(500)
                    };
                    let mut list = mh
                        .memory
                        .search(
                            &p.query,
                            p.kind,
                            p.scope,
                            p.scope_id.as_deref(),
                            fetch_limit,
                        )
                        .map_err(|e| RpcError::Failed(e.to_string()))?;
                    list.retain(|e| {
                        Self::agent_can_read_memory(
                            e.scope,
                            e.scope_id.as_deref(),
                            caller_space.as_deref(),
                            &tree_chat_ids,
                        )
                    });
                    if p.limit > 0 {
                        list.truncate(p.limit);
                    }
                    list
                } else {
                    mh.memory
                        .search(&p.query, p.kind, p.scope, p.scope_id.as_deref(), p.limit)
                        .map_err(|e| RpcError::Failed(e.to_string()))?
                };
                if p.limit > 0 && entries.len() > p.limit {
                    entries.truncate(p.limit);
                }
                RpcReply::value(&json!({ "entries": entries }))
            }
            methods::MEMORY_SNAPSHOT => {
                let p: MemorySnapshotParams = parse_params(params)?;
                let (req_space_id, req_project_id) = if p.space_id.is_some() || p.project_id.is_some() {
                    (p.space_id, p.project_id)
                } else if p.scope == Some(MemoryScope::Project) {
                    (None, p.scope_id)
                } else {
                    (p.scope_id, None)
                };
                let (space_id, project_id) = if let Some(agent_chat) = caller_agent.as_deref() {
                    let caller_space = self
                        .workspace()
                        .thread(agent_chat)
                        .map_err(|e| RpcError::Failed(e.to_string()))?
                        .and_then(|c| c.space_id);
                    if let Some(sid) = req_space_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && caller_space.as_deref() != Some(sid)
                    {
                        return Err(RpcError::Failed(
                            "forbidden: memory snapshot spaceId does not match caller chat's space"
                                .to_owned(),
                        ));
                    }
                    if let Some(pid) = req_project_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && caller_space.as_deref() != Some(pid)
                    {
                        return Err(RpcError::Failed(
                            "forbidden: memory snapshot projectId does not match caller chat's space"
                                .to_owned(),
                        ));
                    }
                    (req_space_id.or(caller_space), req_project_id)
                } else {
                    (req_space_id, req_project_id)
                };
                let snapshot = mh
                    .memory
                    .build_frozen_startup_snapshot(
                        space_id.as_deref(),
                        project_id.as_deref(),
                        p.max_chars,
                    )
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&snapshot)
            }
            methods::REFINE_RECORD => {
                let p: RefineRecordParams = parse_params(params)?;
                let ops = if p.ops.is_empty() && !p.changes.is_empty() {
                    let trigger_slug = sanitize_telemetry_run_id(&p.trigger);
                    let (scope, scope_id) = if let Some(agent_chat) = caller_agent.as_deref() {
                        (MemoryScope::Thread, Some(agent_chat.to_owned()))
                    } else {
                        (MemoryScope::Global, None)
                    };
                    p.changes
                        .into_iter()
                        .enumerate()
                        .map(|(idx, change)| {
                            let title: String = change.chars().take(80).collect();
                            RefinementOp::Create(UpsertMemoryRequest {
                                id: None,
                                kind: MemoryKind::Memory,
                                scope,
                                scope_id: scope_id.clone(),
                                path: format!("refinements/{trigger_slug}/change-{idx}"),
                                title,
                                content: change,
                                metadata: Value::Null,
                                source: "refine_record".to_owned(),
                            })
                        })
                        .collect()
                } else {
                    p.ops
                };
                if let Some(agent_chat) = caller_agent.as_deref() {
                    for op in &ops {
                        self.assert_agent_refinement_op_allowed(agent_chat, op)?;
                    }
                }
                let event = mh
                    .memory
                    .apply_refinement(&p.trigger, &p.evidence, &p.outcome, ops)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&event)
            }
            methods::REFINE_ROLLBACK => {
                if caller_agent.is_some() {
                    return Err(RpcError::Failed(
                        "forbidden: refinement rollback requires local caller".to_owned(),
                    ));
                }
                let p: RefineRollbackParams = parse_params(params)?;
                let event = mh
                    .memory
                    .rollback_refinement(&p.refinement_id)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&event)
            }
            methods::COORDINATOR_GOAL => {
                let p: CoordinatorGoalParams = parse_params(params)?;
                self.coordinator_goal_inner(p, caller_agent.as_deref())
            }
            methods::EVENT_WAKE_POLICY => {
                let p: EventWakePolicyParams = parse_params(params)?;
                self.event_wake_policy_inner(p, caller_agent.as_deref())
            }
            methods::TELEMETRY_SUMMARY => {
                let p: TelemetrySummaryParams = parse_params(params)?;
                let cutoff = p.since_secs.map(|s| {
                    let secs = s.min(i64::MAX as u64) as i64;
                    Utc::now() - chrono::Duration::seconds(secs)
                });
                let caller_root = caller_agent
                    .as_deref()
                    .map(|agent_chat| mh.root_id_for_chat(self.workspace(), agent_chat));
                let derived_root = p
                    .root_chat_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        p.chat_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|cid| mh.root_id_for_chat(self.workspace(), cid))
                    });
                if let Some(ref cr) = caller_root
                    && let Some(ref req_root) = derived_root
                    && req_root != cr
                {
                    return Err(RpcError::Failed(
                        "forbidden: cross-tree telemetry access denied".to_owned(),
                    ));
                }
                if let Some(run_id) = p.run_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    let mut events = mh
                        .telemetry
                        .read_run(run_id)
                        .map_err(|e| RpcError::Failed(e.to_string()))?;
                    if let Some(ref cr) = caller_root
                        && run_id != cr
                        && (events.is_empty()
                            || events.iter().any(|e| !event_belongs_to_tree(e, cr)))
                    {
                        return Err(RpcError::Failed(
                            "forbidden: cross-tree telemetry access denied".to_owned(),
                        ));
                    }
                    if let Some(cutoff) = cutoff {
                        events.retain(|e| e.timestamp >= cutoff);
                    }
                    let summary = summarize_events(&events, p.expected_topology.as_ref());
                    let mut value = json!({ "runId": run_id, "summary": summary });
                    if p.include_events {
                        value["events"] =
                            serde_json::to_value(events).unwrap_or(Value::Array(Vec::new()));
                    }
                    RpcReply::value(&value)
                } else if let Some(root_chat_id) = derived_root.or(caller_root) {
                    let mut events = mh
                        .telemetry
                        .read_tree(&root_chat_id)
                        .map_err(|e| RpcError::Failed(e.to_string()))?;
                    if let Some(cutoff) = cutoff {
                        events.retain(|e| e.timestamp >= cutoff);
                    }
                    RpcReply::value(&json!({
                        "rootChatId": root_chat_id,
                        "eventCount": events.len(),
                        "events": events,
                    }))
                } else {
                    Err(RpcError::BadParams(
                        "runId or rootChatId is required".to_owned(),
                    ))
                }
            }
            methods::CODEMODE_EXEC => {
                let p: CodemodeExecParams = parse_params(params)?;
                let caller = pacific_rpc::caller();
                let caller_chat_id = if let Some(agent_chat) = caller_agent {
                    if let Some(claimed) =
                        p.chat_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        && claimed != agent_chat
                    {
                        return Err(RpcError::Failed(
                            "forbidden: chatId does not match authenticated agent".to_owned(),
                        ));
                    }
                    Some(agent_chat)
                } else {
                    p.chat_id
                };
                let run_id = p
                    .run_id
                    .unwrap_or_else(|| format!("cm-{}", uuid::Uuid::new_v4()));
                let mut limits = ExecLimits::default();
                let requested_timeout_ms = p
                    .timeout_ms
                    .or_else(|| p.timeout_secs.map(|s| s.saturating_mul(1000)));
                if let Some(ms) = requested_timeout_ms {
                    limits.timeout = Duration::from_millis(ms.clamp(1, MAX_CODEMODE_TIMEOUT_MS));
                }
                if let Some(n) = p.max_host_calls {
                    limits.max_host_calls = n.clamp(1, MAX_CODEMODE_HOST_CALLS);
                }
                if let Some(n) = p.max_output_bytes {
                    limits.max_output_bytes = n.clamp(1, MAX_CODEMODE_OUTPUT_BYTES);
                }
                if let Some(n) = p.max_log_bytes {
                    limits.max_log_bytes = n.clamp(1, MAX_CODEMODE_LOG_BYTES);
                }
                if let Some(n) = p.memory_limit_bytes {
                    limits.memory_limit_bytes =
                        n.clamp(MIN_CODEMODE_MEMORY_BYTES, MAX_CODEMODE_MEMORY_BYTES);
                }
                let host = Arc::new(EngineCodeModeHost::new(
                    self.clone(),
                    caller_chat_id.clone(),
                    run_id.clone(),
                    caller,
                ));
                let runtime = CodeModeRuntime::new(mh.workflow_cache.clone());
                let res = runtime
                    .execute(
                        host,
                        ExecRequest {
                            code: p.code,
                            run_id: Some(run_id.clone()),
                            resume_from_run_id: p.resume_from_run_id,
                            limits,
                        },
                    )
                    .await
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                let caller_chat = caller_chat_id
                    .as_deref()
                    .and_then(|cid| self.workspace().thread(cid).ok().flatten());
                mh.record_event(
                    &run_id,
                    caller_chat.as_ref(),
                    caller_chat_id.as_deref().unwrap_or("local"),
                    RunTelemetryEventKind::ToolCalled,
                    None,
                    json!({
                        "tool": "pacific_exec",
                        "hostCalls": res.metrics.host_calls,
                        "cachedWorkflowSteps": res.metrics.cached_workflow_steps,
                        "durationMs": res.metrics.duration_ms,
                        "compressionRatio": res.metrics.compression_ratio,
                    }),
                );
                RpcReply::value(&res)
            }
            other => Err(RpcError::UnknownMethod(other.to_owned())),
        }
    }

    fn read_thread_view_inner(
        &self,
        p: ReadThreadViewParams,
        caller_agent: Option<&str>,
    ) -> Result<crate::thread_reader::ReadThreadResult, RpcError> {
        let mh = self.meta_harness();
        let chat = self
            .workspace()
            .thread(&p.chat_id)
            .map_err(|e| RpcError::Failed(e.to_string()))?;
        let agent_ctx = if let Some(agent_chat) = caller_agent {
            let target = chat.as_ref().ok_or_else(|| {
                RpcError::Failed(format!("forbidden: target chat '{}' not found", p.chat_id))
            })?;
            let (caller_space, caller_root, _, all_chats) =
                self.agent_read_context(agent_chat)?;
            if !Self::agent_can_read_chat(
                agent_chat,
                target,
                caller_space.as_deref(),
                &caller_root,
                &all_chats,
            ) {
                return Err(RpcError::Failed(
                    "forbidden: target chat is outside caller's tree and space".to_owned(),
                ));
            }
            Some((agent_chat.to_owned(), caller_space, caller_root, all_chats))
        } else {
            None
        };
        let sessions = self.workspace().merged_sessions(&self.sessions().watch_sessions());
        let session_by_chat: HashMap<&str, &pacific_proto::Session> =
            sessions.iter().map(|s| (s.thread_id.as_str(), s)).collect();
        let status = session_by_chat
            .get(p.chat_id.as_str())
            .map(|s| format!("{:?}", s.status).to_ascii_lowercase())
            .unwrap_or_else(|| "idle".to_owned());

        let header = match &chat {
            Some(c) => ThreadReadHeader {
                chat_id: c.id.clone(),
                title: c.title.clone(),
                device_id: c.device_id.clone(),
                space_id: c.space_id.clone(),
                status,
                harness: c.config.as_ref().map(|cfg| cfg.harness.as_str().to_owned()),
                model: c.config.as_ref().and_then(|cfg| cfg.model.clone()),
                branch: c.branch.clone(),
                parent_chat_id: c.parent_thread_id.clone(),
                root_chat_id: c.root_chat_id.clone(),
                depth: c.depth,
                tree_path: c.tree_path.clone(),
                created_at_iso: Some(c.created_at.to_rfc3339()),
                last_activity_iso: c.last_message_at.map(|t| t.to_rfc3339()),
                labels: c.labels.clone(),
            },
            None => ThreadReadHeader {
                chat_id: p.chat_id.clone(),
                status,
                ..Default::default()
            },
        };

        let all_chats = match &agent_ctx {
            Some((_, _, _, chats)) => chats.clone(),
            None => self.workspace().read_threads().unwrap_or_default(),
        };
        let children_summary: Vec<ThreadChildSummary> = all_chats
            .iter()
            .filter(|c| c.parent_thread_id.as_deref() == Some(p.chat_id.as_str()))
            .filter(|c| {
                agent_ctx.as_ref().is_none_or(|(agent, sp, root, chats)| {
                    Self::agent_can_read_chat(agent, c, sp.as_deref(), root, chats)
                })
            })
            .map(|c| ThreadChildSummary {
                chat_id: c.id.clone(),
                title: c.title.clone(),
                status: session_by_chat
                    .get(c.id.as_str())
                    .map(|s| format!("{:?}", s.status).to_ascii_lowercase())
                    .unwrap_or_else(|| "idle".to_owned()),
                tree_path: c.tree_path.clone(),
                depth: c.depth,
            })
            .collect();

        let scope_id = chat
            .as_ref()
            .and_then(|c| c.root_chat_id.as_deref())
            .unwrap_or(p.chat_id.as_str());
        let artifact_paths: Vec<String> = mh
            .artifacts
            .list(scope_id, None)
            .unwrap_or_default()
            .into_iter()
            .map(|m| m.path)
            .collect();

        let entries = match self.read_transcript_entries(&p.chat_id) {
            Ok(entries) => entries,
            Err(err) => {
                tracing::debug!(chat = %p.chat_id, error = %err, "transcript entries unavailable for read_thread_view");
                Vec::new()
            }
        };
        let given = |text: &Option<String>| text.as_deref().is_some_and(|t| !t.trim().is_empty());
        let options = ReadThreadOptions {
            mode: p.mode.unwrap_or(if given(&p.question) {
                ReadThreadMode::Extract
            } else if given(&p.pattern) {
                ReadThreadMode::Search
            } else if p.start.is_some() || p.role_glob.is_some() {
                ReadThreadMode::Slice
            } else {
                ReadThreadMode::Compact
            }),
            limit: p.limit,
            offset: p.offset,
            start: p.start,
            role_glob: p.role_glob,
            pattern: p.pattern,
            question: p.question,
            include_reasoning: p.include_reasoning,
            include_tools: p.include_tools,
            max_chars_per_message: p
                .max_chars_per_message
                .unwrap_or(crate::thread_reader::DEFAULT_MAX_CHARS_PER_MESSAGE),
        };
        Ok(read_thread_sync(
            header,
            &entries,
            children_summary,
            artifact_paths,
            &options,
        ))
    }

    async fn verify_thread_inner(
        &self,
        p: VerifyThreadParams,
        caller_agent: Option<&str>,
    ) -> Result<pacific_proto::VerifyVerdict, RpcError> {
        let mh = self.meta_harness();
        let target_chat = self
            .workspace()
            .thread(&p.target_chat_id)
            .map_err(|e| RpcError::Failed(e.to_string()))?;
        if let Some(agent_chat) = caller_agent {
            if target_chat.is_none() {
                return Err(RpcError::Failed(format!(
                    "forbidden: target chat '{}' not found",
                    p.target_chat_id
                )));
            }
            if mh.root_id_for_chat(self.workspace(), &p.target_chat_id)
                != mh.root_id_for_chat(self.workspace(), agent_chat)
            {
                return Err(RpcError::Failed(
                    "forbidden: cross-tree verification denied".to_owned(),
                ));
            }
            if !p.check_commands.is_empty() {
                self.assert_agent_full_access(agent_chat)?;
            }
        }
        let author_harness = target_chat
            .as_ref()
            .and_then(|c| c.config.as_ref())
            .map(|cfg| cfg.harness)
            .unwrap_or(HarnessId::ClaudeCode);
        let connected: Vec<HarnessId> = self.registry().enabled_set();
        let (verifier_harness, verifier_model) = match p.verifier_harness {
            Some(h) => (h, p.verifier_model),
            None => {
                let selected = select_verifier_harness(author_harness, &connected)
                    .map(|s| s.harness)
                    .unwrap_or(author_harness);
                (selected, p.verifier_model)
            }
        };
        let cross_vendor = crate::verifier::vendor_family(verifier_harness)
            != crate::verifier::vendor_family(author_harness);
        let blind = cross_vendor && p.findings.is_empty();

        let packet = build_blind_packet(
            &p.target_chat_id,
            p.repo_diff,
            p.changed_files,
            p.acceptance_spec,
            p.check_commands.clone(),
        )
        .map_err(|e| RpcError::BadParams(e.to_string()))?;

        let checks = if p.check_commands.is_empty() {
            Vec::new()
        } else {
            let cwd = if let Some(explicit) =
                p.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            {
                PathBuf::from(explicit)
            } else if let Some(chat_cwd) = target_chat
                .as_ref()
                .and_then(|c| c.cwd.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                PathBuf::from(chat_cwd)
            } else if caller_agent.is_some() {
                return Err(RpcError::BadParams(
                    "target chat has no cwd and no allowed cwd was provided".to_owned(),
                ));
            } else {
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
            };
            let cwd = if caller_agent.is_some() {
                self.assert_path_in_allowed_roots(target_chat.as_ref(), &cwd)?
            } else {
                cwd
            };
            let timeout = p
                .timeout_secs
                .map(Duration::from_secs)
                .unwrap_or(DEFAULT_CHECK_TIMEOUT);
            let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
            let mut results: Vec<Option<pacific_proto::VerifyCheckResult>> =
                vec![None; p.check_commands.len()];
            let mut uncached: Vec<(usize, String)> = Vec::new();
            {
                let guard = mh
                    .gate_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (idx, cmd) in p.check_commands.iter().enumerate() {
                    if let Some(cached) = guard.should_skip_unchanged_failed_gate_scoped(
                        &cwd,
                        &packet.repo_diff,
                        cmd,
                        timeout_ms,
                    ) {
                        results[idx] = Some(cached);
                    } else {
                        uncached.push((idx, cmd.clone()));
                    }
                }
            }
            if !uncached.is_empty() {
                let cmds: Vec<String> = uncached.iter().map(|(_, c)| c.clone()).collect();
                let ran = run_check_commands(&cwd, &cmds, timeout).await;
                let mut guard = mh
                    .gate_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for ((idx, _), r) in uncached.into_iter().zip(ran.into_iter()) {
                    guard.record_result_scoped(&cwd, &packet.repo_diff, timeout_ms, r.clone());
                    results[idx] = Some(r);
                }
            }
            results.into_iter().flatten().collect()
        };

        sanitize_check_outputs_and_findings(&checks, &p.findings)
            .map_err(|e| RpcError::BadParams(format!("author leakage detected: {e}")))?;

        let verdict = synthesize_verdict(
            &p.target_chat_id,
            verifier_harness,
            verifier_model,
            blind,
            checks,
            p.findings,
        );
        let root_id = mh.root_id_for_chat(self.workspace(), &p.target_chat_id);
        let failure_class = if verdict.verdict == pacific_proto::VerifyVerdictKind::Pass {
            None
        } else {
            Some(FailureClass::Verify)
        };
        mh.record_event(
            &root_id,
            target_chat.as_ref(),
            &p.target_chat_id,
            RunTelemetryEventKind::VerificationFinished,
            failure_class,
            json!({
                "verdict": verdict.verdict,
                "verifierHarness": verdict.verifier_harness.as_str(),
                "blind": verdict.blind,
                "checks": verdict.checks.len(),
                "findings": verdict.findings.len(),
            }),
        );
        Ok(verdict)
    }

    fn coordinator_goal_inner(
        &self,
        p: CoordinatorGoalParams,
        caller_agent: Option<&str>,
    ) -> Result<RpcReply, RpcError> {
        let mh = self.meta_harness();
        if let Some(agent_chat) = caller_agent {
            if let Some(claimed) = p
                .chat_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && claimed != agent_chat
            {
                return Err(RpcError::Failed(
                    "forbidden: chatId does not match authenticated agent".to_owned(),
                ));
            }
            if let Some(claimed) = p
                .coordinator_chat_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && claimed != agent_chat
            {
                return Err(RpcError::Failed(
                    "forbidden: coordinatorChatId does not match authenticated agent".to_owned(),
                ));
            }
        }
        let requested_coordinator = p
            .coordinator_chat_id
            .as_deref()
            .or(p.chat_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let assert_goal_owner = |goal_id: &str, agent_chat: &str| -> Result<(), RpcError> {
            let goal = mh
                .coordinators
                .get_goal(goal_id)
                .map_err(|e| RpcError::Failed(e.to_string()))?
                .ok_or_else(|| RpcError::Failed(format!("goal '{goal_id}' not found")))?;
            if goal.coordinator_chat_id != agent_chat {
                return Err(RpcError::Failed(
                    "forbidden: goal belongs to a different coordinator chat".to_owned(),
                ));
            }
            Ok(())
        };
        match p.action.as_str() {
            "propose" | "upsert" => {
                let coordinator_chat_id = if let Some(agent_chat) = caller_agent {
                    agent_chat.to_owned()
                } else {
                    requested_coordinator.map(str::to_owned).ok_or_else(|| {
                        RpcError::BadParams("coordinatorChatId is required for propose".to_owned())
                    })?
                };
                let title = p.title.ok_or_else(|| {
                    RpcError::BadParams("title is required for propose".to_owned())
                })?;
                let kind = p.kind.ok_or_else(|| {
                    RpcError::BadParams("kind is required for propose".to_owned())
                })?;
                let goal = mh
                    .coordinators
                    .propose_goal(ProposeGoalRequest {
                        coordinator_chat_id,
                        title,
                        kind,
                        swarm_shape: p.swarm_shape,
                        budget_usd: p.budget_usd,
                        max_concurrent: p.max_concurrent,
                        allowed_models: p.allowed_models,
                    })
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&goal)
            }
            "decide" | "approve" | "reject" => {
                if caller_agent.is_some() {
                    return Err(RpcError::Failed(
                        "forbidden: goal approval/rejection requires human confirmation".to_owned(),
                    ));
                }
                let goal_id = p.goal_id.ok_or_else(|| {
                    RpcError::BadParams("goalId is required for decide".to_owned())
                })?;
                let approved = match p.action.as_str() {
                    "approve" => true,
                    "reject" => false,
                    _ => p.approved.ok_or_else(|| {
                        RpcError::BadParams("approved is required for decide".to_owned())
                    })?,
                };
                let goal = mh
                    .coordinators
                    .decide_goal_approval(&goal_id, approved)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&goal)
            }
            "get" => {
                let goal_id = p.goal_id.ok_or_else(|| {
                    RpcError::BadParams("goalId is required for get".to_owned())
                })?;
                let goal = mh
                    .coordinators
                    .get_goal(&goal_id)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                if let Some(agent_chat) = caller_agent
                    && let Some(ref g) = goal
                    && g.coordinator_chat_id != agent_chat
                {
                    return Err(RpcError::Failed(
                        "forbidden: goal belongs to a different coordinator chat".to_owned(),
                    ));
                }
                RpcReply::value(&goal)
            }
            "observe" => {
                let goal_id = p.goal_id.ok_or_else(|| {
                    RpcError::BadParams("goalId is required for observe".to_owned())
                })?;
                if let Some(agent_chat) = caller_agent {
                    assert_goal_owner(&goal_id, agent_chat)?;
                }
                let value = p.value.ok_or_else(|| {
                    RpcError::BadParams("value is required for observe".to_owned())
                })?;
                let obs = mh
                    .coordinators
                    .record_metric_observation(&goal_id, value, p.note.as_deref().unwrap_or(""))
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&obs)
            }
            "complete" => {
                let goal_id = p.goal_id.ok_or_else(|| {
                    RpcError::BadParams("goalId is required for complete".to_owned())
                })?;
                if let Some(agent_chat) = caller_agent {
                    assert_goal_owner(&goal_id, agent_chat)?;
                }
                let goal = mh
                    .coordinators
                    .complete_goal(&goal_id, p.summary.as_deref().unwrap_or(""))
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&goal)
            }
            "list" => {
                let filter_coord = caller_agent.or(requested_coordinator);
                let goals = mh
                    .coordinators
                    .list_goals(filter_coord)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&json!({ "goals": goals }))
            }
            "set_docs" | "setDocs" => {
                let coordinator_id = if let Some(agent_chat) = caller_agent {
                    agent_chat.to_owned()
                } else {
                    requested_coordinator.map(str::to_owned).ok_or_else(|| {
                        RpcError::BadParams("coordinatorChatId is required for set_docs".to_owned())
                    })?
                };
                let docs = if let Some(kind) = p.doc_kind {
                    mh.coordinators
                        .set_doc(
                            &coordinator_id,
                            p.space_id.as_deref(),
                            kind,
                            p.content.as_deref(),
                        )
                        .map_err(|e| RpcError::Failed(e.to_string()))?
                } else {
                    mh.coordinators
                        .set_docs(
                            &coordinator_id,
                            p.space_id.as_deref(),
                            p.docs.unwrap_or_default(),
                        )
                        .map_err(|e| RpcError::Failed(e.to_string()))?
                };
                RpcReply::value(&docs)
            }
            "get_docs" | "getDocs" => {
                let coordinator_id = if let Some(agent_chat) = caller_agent {
                    agent_chat.to_owned()
                } else {
                    requested_coordinator.map(str::to_owned).ok_or_else(|| {
                        RpcError::BadParams("coordinatorChatId is required for get_docs".to_owned())
                    })?
                };
                let docs = mh
                    .coordinators
                    .get_docs(&coordinator_id)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&docs)
            }
            other => Err(RpcError::BadParams(format!(
                "unknown coordinator goal action '{other}'"
            ))),
        }
    }

    fn event_wake_policy_inner(
        &self,
        p: EventWakePolicyParams,
        caller_agent: Option<&str>,
    ) -> Result<RpcReply, RpcError> {
        let mh = self.meta_harness();
        if let Some(agent_chat) = caller_agent
            && let Some(claimed) = p
                .chat_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            && claimed != agent_chat
        {
            return Err(RpcError::Failed(
                "forbidden: chatId does not match authenticated agent".to_owned(),
            ));
        }
        let target_thread = p
            .thread_id
            .as_deref()
            .or(p.chat_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let assert_agent_space = |agent_chat: &str, space_id: &str| -> Result<(), RpcError> {
            let caller_space = self
                .workspace()
                .thread(agent_chat)
                .ok()
                .flatten()
                .and_then(|c| c.space_id);
            if caller_space.as_deref() != Some(space_id) {
                return Err(RpcError::Failed(
                    "forbidden: spaceId does not match caller chat's space".to_owned(),
                ));
            }
            Ok(())
        };
        match p.action.as_str() {
            "get" => {
                if let Some(agent_chat) = caller_agent {
                    if let Some(sid) = p.space_id.as_deref() {
                        assert_agent_space(agent_chat, sid)?;
                    }
                    if let Some(cid) = target_thread {
                        self.assert_agent_owns_or_descendant(agent_chat, cid)?;
                    }
                }
                let space_rules = match p.space_id.as_deref() {
                    Some(sid) => mh
                        .coordinators
                        .list_space_wake_rules(sid)
                        .map_err(|e| RpcError::Failed(e.to_string()))?,
                    None => Vec::new(),
                };
                let thread_rules = match target_thread {
                    Some(cid) => mh
                        .coordinators
                        .list_thread_wake_rules(cid)
                        .map_err(|e| RpcError::Failed(e.to_string()))?,
                    None => Vec::new(),
                };
                RpcReply::value(&json!({
                    "spaceRules": space_rules,
                    "threadRules": thread_rules,
                }))
            }
            "set_space" | "setSpace" => {
                let space_id = p.space_id.ok_or_else(|| {
                    RpcError::BadParams("spaceId is required for set_space".to_owned())
                })?;
                if let Some(agent_chat) = caller_agent {
                    assert_agent_space(agent_chat, &space_id)?;
                }
                let event = p.event.ok_or_else(|| {
                    RpcError::BadParams("event is required for set_space".to_owned())
                })?;
                let action = p.rule_action.ok_or_else(|| {
                    RpcError::BadParams("ruleAction is required for set_space".to_owned())
                })?;
                let rule = EventWakeRule { event, action };
                mh.coordinators
                    .set_space_wake_rule(&space_id, rule)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&rule)
            }
            "set_thread" | "setThread" => {
                let chat_id = target_thread.ok_or_else(|| {
                    RpcError::BadParams("threadId or chatId is required for set_thread".to_owned())
                })?;
                if let Some(agent_chat) = caller_agent {
                    self.assert_agent_owns_or_descendant(agent_chat, chat_id)?;
                }
                let event = p.event.ok_or_else(|| {
                    RpcError::BadParams("event is required for set_thread".to_owned())
                })?;
                let action = p.rule_action.ok_or_else(|| {
                    RpcError::BadParams("ruleAction is required for set_thread".to_owned())
                })?;
                let rule = EventWakeRule { event, action };
                mh.coordinators
                    .set_thread_wake_rule(chat_id, rule)
                    .map_err(|e| RpcError::Failed(e.to_string()))?;
                RpcReply::value(&rule)
            }
            "set" => {
                let rules = if !p.rules.is_empty() {
                    p.rules
                } else {
                    let event = p.event.ok_or_else(|| {
                        RpcError::BadParams("rules or event+ruleAction is required for set".to_owned())
                    })?;
                    let action = p.rule_action.ok_or_else(|| {
                        RpcError::BadParams("ruleAction is required for set".to_owned())
                    })?;
                    vec![EventWakeRule { event, action }]
                };
                if let Some(space_id) = p.space_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    if let Some(agent_chat) = caller_agent {
                        assert_agent_space(agent_chat, space_id)?;
                    }
                    for rule in &rules {
                        mh.coordinators
                            .set_space_wake_rule(space_id, *rule)
                            .map_err(|e| RpcError::Failed(e.to_string()))?;
                    }
                    RpcReply::value(&json!({ "spaceId": space_id, "rules": rules }))
                } else if let Some(chat_id) = target_thread.or(caller_agent) {
                    if let Some(agent_chat) = caller_agent {
                        self.assert_agent_owns_or_descendant(agent_chat, chat_id)?;
                    }
                    for rule in &rules {
                        mh.coordinators
                            .set_thread_wake_rule(chat_id, *rule)
                            .map_err(|e| RpcError::Failed(e.to_string()))?;
                    }
                    RpcReply::value(&json!({ "chatId": chat_id, "rules": rules }))
                } else {
                    Err(RpcError::BadParams(
                        "spaceId or threadId/chatId is required for set".to_owned(),
                    ))
                }
            }
            "evaluate" => {
                let chat_id = if let Some(agent_chat) = caller_agent {
                    if let Some(sid) = p.space_id.as_deref() {
                        assert_agent_space(agent_chat, sid)?;
                    }
                    match target_thread {
                        Some(cid) => {
                            self.assert_agent_owns_or_descendant(agent_chat, cid)?;
                            cid.to_owned()
                        }
                        None => agent_chat.to_owned(),
                    }
                } else {
                    target_thread.unwrap_or_default().to_owned()
                };
                let event = p.event.ok_or_else(|| {
                    RpcError::BadParams("event is required for evaluate".to_owned())
                })?;
                let action = mh
                    .coordinators
                    .evaluate_wake_event(&chat_id, p.space_id.as_deref(), event);
                RpcReply::value(&json!({ "event": event, "action": action }))
            }
            other => Err(RpcError::BadParams(format!(
                "unknown event wake policy action '{other}'"
            ))),
        }
    }
}

// -----------------------------------------------------------------------------
// EngineCodeModeHost — bridges QuickJS `pacific.*` SDK to EngineRpc & services
// -----------------------------------------------------------------------------

/// [`CodeModeHost`] implementation backed directly by [`EngineRpc`] and [`MetaHarnessServices`].
pub struct EngineCodeModeHost {
    rpc: EngineRpc,
    caller_chat_id: Option<String>,
    run_id: String,
    caller: pacific_rpc::Caller,
}

impl EngineCodeModeHost {
    pub fn new(
        rpc: EngineRpc,
        caller_chat_id: Option<String>,
        run_id: String,
        caller: pacific_rpc::Caller,
    ) -> Self {
        Self {
            rpc,
            caller_chat_id,
            run_id,
            caller,
        }
    }

    fn caller_chat(&self) -> Option<Thread> {
        let cid = self.caller_chat_id.as_deref()?;
        self.rpc.workspace().thread(cid).ok().flatten()
    }

    fn caller_root_id(&self) -> String {
        match self.caller_chat_id.as_deref() {
            Some(cid) => self.rpc.meta_harness().root_id_for_chat(self.rpc.workspace(), cid),
            None => "codemode".to_owned(),
        }
    }

    fn caller_id(&self) -> String {
        self.caller_chat_id
            .clone()
            .unwrap_or_else(|| "codemode".to_owned())
    }

    fn inject_caller_defaults(&self, args: &mut Value, scope_key: Option<&str>) {
        let Some(obj) = args.as_object_mut() else {
            return;
        };
        if matches!(self.caller, pacific_rpc::Caller::Agent { .. }) {
            for spoofable in [
                "ownerChatId",
                "voterChatId",
                "authorChatId",
                "coordinatorChatId",
                "rootId",
                "rootChatId",
                "scopeId",
                "fromScopeId",
                "toScopeId",
            ] {
                obj.remove(spoofable);
            }
            if let Some(cid) = &self.caller_chat_id {
                obj.insert("chatId".to_owned(), Value::String(cid.clone()));
                if let Some(key) = scope_key {
                    obj.insert(key.to_owned(), Value::String(self.caller_root_id()));
                }
            }
        } else if let Some(cid) = &self.caller_chat_id {
            obj.entry("chatId").or_insert_with(|| Value::String(cid.clone()));
            if let Some(key) = scope_key {
                let already_scoped = obj.contains_key("rootId")
                    || obj.contains_key("rootChatId")
                    || obj.contains_key("scopeId")
                    || obj.contains_key("fromScopeId");
                if !already_scoped {
                    obj.insert(key.to_owned(), Value::String(self.caller_root_id()));
                }
            }
        }
    }

    async fn call_rpc_value(&self, method: &str, params: Value) -> Result<Value, String> {
        match self.rpc.handle_meta_harness(method, params).await {
            Ok(RpcReply::Value(v)) => Ok(v),
            Ok(RpcReply::Stream(_)) => Err(format!("{method} returned unexpected stream")),
            Err(e) => Err(e.to_string()),
        }
    }

    fn check_and_prepare_spawn(
        &self,
        spec: &Value,
    ) -> Result<(String, Thread, SpawnCheckRequest), String> {
        let prompt = spec
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "threads.spawn requires a non-empty prompt".to_owned())?;
        let parent_id = self
            .caller_chat_id
            .clone()
            .ok_or_else(|| "threads.spawn requires a caller chatId".to_owned())?;
        let all_chats = self
            .rpc
            .workspace()
            .read_threads()
            .map_err(|e| e.to_string())?;
        let parent = all_chats
            .iter()
            .find(|c| c.id == parent_id)
            .cloned()
            .ok_or_else(|| format!("caller chat '{parent_id}' not found"))?;
        let root_id = self
            .rpc
            .meta_harness()
            .root_id_for_chat(self.rpc.workspace(), &parent_id);
        let ancestry = build_ancestry_chain(&parent_id, &all_chats);
        let active_children = self
            .rpc
            .sessions()
            .delegations()
            .of_parent(&parent_id)
            .iter()
            .filter(|t| t.is_open())
            .count();
        let total_tree_spawns = all_chats
            .iter()
            .filter(|c| {
                c.id != root_id
                    && (c.root_chat_id.as_deref() == Some(root_id.as_str())
                        || c.parent_thread_id.as_deref() == Some(root_id.as_str())
                        || build_ancestry_chain(&c.id, &all_chats)
                            .iter()
                            .any(|anc| anc == &root_id))
            })
            .count();
        let requested_model = spec
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let parent_depth = effective_depth(&all_chats, &parent_id);
        let req = SpawnCheckRequest {
            root_chat_id: root_id,
            parent_chat_id: parent_id,
            parent_depth,
            parent_tree_path: parent.tree_path.clone(),
            ancestry_chain: ancestry,
            active_children_of_parent: active_children,
            total_tree_spawns,
            hop_count: parent_depth,
            requested_model,
            child_chat_id: None,
        };
        Ok((prompt.to_owned(), parent, req))
    }

    async fn spawn_child(&self, spec: Value) -> Result<Value, String> {
        let mh = self.rpc.meta_harness();
        let (prompt, parent, spawn_req) = self.check_and_prepare_spawn(&spec)?;
        let parent_turn_id =
            crate::delegation::current_turn(self.rpc.doc_host(), &parent.id);
        if self
            .rpc
            .sessions()
            .delegations()
            .is_chat_stopped(&parent.id, Some(&parent_turn_id))
        {
            return Err("This chat or turn was stopped: it starts no more work".to_owned());
        }
        let (grant, slot_guard) = mh
            .governance
            .reserve_spawn_slot_guard(&spawn_req)
            .map_err(|e| e.to_string())?;

        let child_id = uuid::Uuid::new_v4().to_string();
        let tree_path = mh
            .governance
            .allocate_child_path(&parent.id, parent.tree_path.as_deref());
        let isolation = spec
            .get("isolation")
            .and_then(Value::as_str)
            .and_then(ThreadIsolation::from_str_opt);
        let stacked_on = spec
            .get("stackedOn")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let draft = spec.get("draft").and_then(Value::as_bool).unwrap_or(false);
        let harness = spec
            .get("harness")
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_value::<HarnessId>(Value::String(s.to_owned())).ok())
            .or_else(|| parent.config.as_ref().map(|c| c.harness))
            .unwrap_or(HarnessId::ClaudeCode);
        let model = spec
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| parent.config.as_ref().and_then(|c| c.model.clone()));
        let (max_sandbox, max_access) = parent
            .config
            .as_ref()
            .map(|c| (c.sandbox, c.access))
            .unwrap_or((
                pacific_proto::SandboxLevel::ReadOnly,
                pacific_proto::AccessMode::Supervised,
            ));
        let asked_sandbox = spec
            .get("sandbox")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or(max_sandbox);
        let asked_access = spec
            .get("access")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or(max_access);
        let (sandbox, access, _) =
            pacific_proto::cap_access((asked_sandbox, asked_access), (max_sandbox, max_access));
        let config = Some(ThreadConfig {
            harness,
            model: model.clone(),
            reasoning: None,
            unrecognized_reasoning: None,
            model_options: Default::default(),
            sandbox,
            unrecognized_sandbox: None,
            access,
            plan: false,
        });
        let title = spec
            .get("title")
            .and_then(Value::as_str)
            .map(pacific_proto::view::single_line)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(120).collect::<String>());
        let wake = match spec.get("wake").and_then(Value::as_str) {
            Some("each") | Some("always") => CompletionWake::Always,
            Some("any") => CompletionWake::Any,
            Some("all") => CompletionWake::SettledOnly,
            Some("tree") => CompletionWake::Tree,
            _ => CompletionWake::default(),
        };

        self.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                &child_id,
                parent.space_id.as_deref(),
                Some(&parent.device_id),
                None,
                config,
                parent.cwd.clone(),
                Some(parent.id.clone()),
                Some(ChildKind::Subagent),
                ChatMetaOverlay {
                    root_chat_id: Some(grant.root_chat_id.clone()),
                    depth: Some(grant.child_depth),
                    tree_path: Some(tree_path.clone()),
                    isolation,
                    stacked_on,
                    draft: Some(draft),
                    labels: None,
                },
            )
            .map_err(|e| e.to_string())?;
        if let Some(ref t) = title
            && let Err(err) = self.rpc.workspace().rename_thread(&child_id, t)
        {
            tracing::warn!(child = %child_id, error = %err, "failed to rename spawned child chat");
        }

        if !draft
            && let Err(err) = self.rpc.doc_host().give_worktree_if_isolated(&child_id).await
        {
            let _ = self.rpc.workspace().set_thread_archived(&child_id, true);
            return Err(format!("no worktree for the new thread: {err}"));
        }

        let sessions = self
            .rpc
            .workspace()
            .merged_sessions(&self.rpc.sessions().watch_sessions());
        let child_chat = self.rpc.workspace().thread(&child_id).ok().flatten();
        let baseline = child_chat
            .as_ref()
            .map(|c| crate::delegation::baseline_of(&sessions, c))
            .unwrap_or(pacific_proto::DelegationBaseline {
                last_completed_turn: None,
                last_outcome_at: None,
            });

        let message_id = if !draft {
            let initial_prompt = if matches!(self.caller, pacific_rpc::Caller::Agent { .. }) {
                let label = chat_sender_label(&parent);
                pacific_proto::agent_messages::attributed(
                    Some((parent.id.as_str(), label.as_str())),
                    &child_id,
                    &prompt,
                    true,
                )
            } else {
                prompt.clone()
            };
            self.rpc
                .doc_host()
                .queue_message(&child_id, &initial_prompt, Vec::new())
                .map_err(|e| format!("failed to queue initial prompt for '{child_id}': {e}"))?
        } else {
            uuid::Uuid::new_v4().to_string()
        };

        let task = match self.rpc.sessions().delegations().register_nested(
            crate::delegation::NewTask {
                parent_thread_id: parent.id.clone(),
                parent_turn_id,
                child_thread_id: child_id.clone(),
                target_device_id: parent.device_id.clone(),
                message_id,
                harness,
                model,
                title: title.unwrap_or_else(|| "Subagent".to_owned()),
                mode: DelegationMode::Async,
                completion_wake: wake,
                baseline,
                of_space: false,
            },
            crate::delegation::NestedTaskMeta {
                root_chat_id: Some(grant.root_chat_id.clone()),
                depth: grant.child_depth,
                tree_path: Some(tree_path.clone()),
                urgent: false,
                isolation,
            },
        ) {
            Ok(task) => task,
            Err(err) => {
                crate::delegation::interrupt(self.rpc.doc_host(), &child_id);
                let _ = self.rpc.sessions().interrupt(&child_id).await;
                let _ = self.rpc.workspace().set_thread_archived(&child_id, true);
                return Err(err);
            }
        };

        slot_guard.commit();

        mh.record_event(
            &self.run_id,
            child_chat.as_ref(),
            &child_id,
            RunTelemetryEventKind::DelegationSpawned,
            None,
            json!({
                "parentChatId": parent.id,
                "treePath": tree_path,
                "depth": grant.child_depth,
                "draft": draft,
            }),
        );

        Ok(json!({
            "id": child_id,
            "chatId": child_id,
            "taskId": task.task_id,
            "rootChatId": grant.root_chat_id,
            "depth": grant.child_depth,
            "treePath": tree_path,
            "draft": draft,
        }))
    }

    async fn invoke_inner(&self, op: &str, mut args: Value) -> Result<Value, String> {
        let mh = self.rpc.meta_harness();
        let caller = self.caller_chat();
        let caller_id = self.caller_id();

        let result = match op {
            "spaces.discover" => self.call_rpc_value(methods::DISCOVER_SPACES, args).await,
            "threads.find" => self.call_rpc_value(methods::SEARCH_THREADS, args).await,
            "threads.get" => {
                let id = args
                    .get("id")
                    .or_else(|| args.get("chatId"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "threads.get requires id".to_owned())?;
                let chat = self
                    .rpc
                    .workspace()
                    .thread(id)
                    .map_err(|e| e.to_string())?;
                if matches!(self.caller, pacific_rpc::Caller::Agent { .. }) {
                    let agent_chat = self
                        .caller_chat_id
                        .as_deref()
                        .ok_or_else(|| "forbidden: missing authenticated agent chat id".to_owned())?;
                    if let Some(ref target) = chat {
                        let (caller_space, caller_root, _, all_chats) = self
                            .rpc
                            .agent_read_context(agent_chat)
                            .map_err(|e| e.to_string())?;
                        if !EngineRpc::agent_can_read_chat(
                            agent_chat,
                            target,
                            caller_space.as_deref(),
                            &caller_root,
                            &all_chats,
                        ) {
                            return Err(
                                "forbidden: target chat is outside caller's tree and space"
                                    .to_owned(),
                            );
                        }
                    }
                }
                match chat {
                    Some(c) => serde_json::to_value(c).map_err(|e| e.to_string()),
                    None => Ok(Value::Null),
                }
            }
            "threads.read" => {
                if let Some(obj) = args.as_object_mut()
                    && let Some(id) = obj.remove("id")
                {
                    obj.entry("chatId").or_insert(id);
                }
                self.call_rpc_value(methods::READ_THREAD_VIEW, args).await
            }
            "threads.spawn" => self.spawn_child(args).await,
            "threads.spawnMany" => {
                let specs = args
                    .get("specs")
                    .and_then(Value::as_array)
                    .cloned()
                    .ok_or_else(|| "threads.spawnMany requires specs array".to_owned())?;
                let mut results = Vec::with_capacity(specs.len());
                for spec in specs {
                    results.push(self.spawn_child(spec).await?);
                }
                Ok(json!({ "spawned": results }))
            }
            "threads.collect" => {
                let ids: Vec<String> = args
                    .get("ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let agent_ctx = if matches!(self.caller, pacific_rpc::Caller::Agent { .. }) {
                    let agent_chat = self
                        .caller_chat_id
                        .as_deref()
                        .ok_or_else(|| "forbidden: missing authenticated agent chat id".to_owned())?;
                    let (caller_space, caller_root, _, all_chats) = self
                        .rpc
                        .agent_read_context(agent_chat)
                        .map_err(|e| e.to_string())?;
                    Some((agent_chat.to_owned(), caller_space, caller_root, all_chats))
                } else {
                    None
                };
                let sessions = self
                    .rpc
                    .workspace()
                    .merged_sessions(&self.rpc.sessions().watch_sessions());
                let mut items = Vec::with_capacity(ids.len());
                for id in ids {
                    let chat = self.rpc.workspace().thread(&id).ok().flatten();
                    if let Some((agent_chat, caller_space, caller_root, all_chats)) = &agent_ctx {
                        let Some(ref target) = chat else {
                            return Err(format!("forbidden: target chat '{id}' not found"));
                        };
                        if !EngineRpc::agent_can_read_chat(
                            agent_chat,
                            target,
                            caller_space.as_deref(),
                            caller_root,
                            all_chats,
                        ) {
                            return Err(
                                "forbidden: target chat is outside caller's tree and space"
                                    .to_owned(),
                            );
                        }
                    }
                    let status = sessions
                        .iter()
                        .find(|s| s.thread_id == id)
                        .map(|s| format!("{:?}", s.status).to_ascii_lowercase())
                        .unwrap_or_else(|| "idle".to_owned());
                    let note = mh.governance.get_progress_note(&id);
                    items.push(json!({
                        "chatId": id,
                        "status": status,
                        "title": chat.and_then(|c| c.title),
                        "progressNote": note,
                    }));
                }
                Ok(json!({ "threads": items }))
            }
            "threads.send" => {
                let target_id = args
                    .get("id")
                    .or_else(|| args.get("chatId"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "threads.send requires id".to_owned())?;
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "threads.send requires text".to_owned())?;
                let delivery = args
                    .get("delivery")
                    .and_then(Value::as_str)
                    .and_then(|s| {
                        serde_json::from_value::<DeliveryMode>(Value::String(s.to_owned())).ok()
                    })
                    .unwrap_or_default();
                let peer = args.get("peer").and_then(Value::as_bool).unwrap_or(false);
                let sender_chat = caller
                    .as_ref()
                    .ok_or_else(|| "threads.send requires an existing sender chat".to_owned())?;
                let target_chat = self
                    .rpc
                    .workspace()
                    .thread(target_id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("target chat '{target_id}' not found"))?;
                let all_chats = self
                    .rpc
                    .workspace()
                    .read_threads()
                    .map_err(|e| e.to_string())?;
                mh.governance
                    .check_message_allowed(sender_chat, &target_chat, &all_chats, peer)
                    .map_err(|e| e.to_string())?;
                let delegated = target_chat.child_kind == Some(ChildKind::Subagent)
                    && target_chat.parent_thread_id.as_deref() == Some(sender_chat.id.as_str());
                let label = chat_sender_label(sender_chat);
                let attributed = pacific_proto::agent_messages::attributed(
                    Some((sender_chat.id.as_str(), label.as_str())),
                    target_id,
                    text,
                    delegated,
                );
                self.rpc
                    .doc_host()
                    .queue_message(target_id, &attributed, Vec::new())
                    .map_err(|e| e.to_string())?;
                mh.record_event(
                    &self.run_id,
                    caller.as_ref(),
                    &caller_id,
                    RunTelemetryEventKind::MessageDelivered,
                    None,
                    json!({ "targetChatId": target_id, "delivery": delivery }),
                );
                Ok(json!({ "ok": true, "targetChatId": target_id, "delivery": delivery }))
            }
            "threads.verify" => {
                if let Some(obj) = args.as_object_mut()
                    && let Some(id) = obj.remove("id")
                {
                    obj.entry("targetChatId").or_insert(id);
                }
                self.call_rpc_value(methods::VERIFY_THREAD, args).await
            }
            "threads.progressNote" => {
                self.inject_caller_defaults(&mut args, None);
                self.call_rpc_value(methods::RECORD_PROGRESS_NOTE, args).await
            }
            "threads.startDrafts" => {
                if let Some(obj) = args.as_object_mut()
                    && let Some(ids) = obj.remove("ids")
                {
                    obj.entry("chatIds").or_insert(ids);
                }
                self.call_rpc_value(methods::START_DRAFT_THREADS, args).await
            }
            "board.post" => {
                self.inject_caller_defaults(&mut args, Some("rootId"));
                self.call_rpc_value(methods::BOARD_POST, args).await
            }
            "board.read" => {
                self.inject_caller_defaults(&mut args, Some("rootId"));
                self.call_rpc_value(methods::BOARD_READ, args).await
            }
            "board.claim" => {
                self.inject_caller_defaults(&mut args, Some("rootId"));
                self.call_rpc_value(methods::BOARD_CLAIM, args).await
            }
            "board.release" => {
                self.inject_caller_defaults(&mut args, Some("rootId"));
                self.call_rpc_value(methods::BOARD_RELEASE, args).await
            }
            "board.vote" => {
                self.inject_caller_defaults(&mut args, Some("rootId"));
                self.call_rpc_value(methods::BOARD_VOTE, args).await
            }
            "board.tally" => {
                self.inject_caller_defaults(&mut args, Some("rootId"));
                self.call_rpc_value(methods::BOARD_TALLY, args).await
            }
            "artifacts.read" => {
                self.inject_caller_defaults(&mut args, Some("scopeId"));
                self.call_rpc_value(methods::ARTIFACT_READ, args).await
            }
            "artifacts.write" => {
                self.inject_caller_defaults(&mut args, Some("scopeId"));
                self.call_rpc_value(methods::ARTIFACT_WRITE, args).await
            }
            "artifacts.patch" => {
                self.inject_caller_defaults(&mut args, Some("scopeId"));
                self.call_rpc_value(methods::ARTIFACT_PATCH, args).await
            }
            "artifacts.list" => {
                self.inject_caller_defaults(&mut args, Some("scopeId"));
                self.call_rpc_value(methods::ARTIFACT_LIST, args).await
            }
            "artifacts.copy" => {
                self.inject_caller_defaults(&mut args, Some("scopeId"));
                self.call_rpc_value(methods::ARTIFACT_COPY, args).await
            }
            "inbox.read" => {
                self.inject_caller_defaults(&mut args, None);
                self.call_rpc_value(methods::INBOX_READ, args).await
            }
            "inbox.count" => {
                self.inject_caller_defaults(&mut args, None);
                self.call_rpc_value(methods::INBOX_COUNT, args).await
            }
            "memory.list" => self.call_rpc_value(methods::MEMORY_LIST, args).await,
            "memory.search" => self.call_rpc_value(methods::MEMORY_SEARCH, args).await,
            "memory.upsert" => self.call_rpc_value(methods::MEMORY_UPSERT, args).await,
            "memory.delete" => self.call_rpc_value(methods::MEMORY_DELETE, args).await,
            "mcp.servers" => {
                if matches!(self.caller, pacific_rpc::Caller::Agent { .. }) {
                    let cid = self
                        .caller_chat_id
                        .as_deref()
                        .ok_or_else(|| "forbidden: missing authenticated agent chat id".to_owned())?;
                    self.rpc
                        .assert_agent_full_access(cid)
                        .map_err(|e| e.to_string())?;
                }
                let pool = self
                    .rpc
                    .mcp_servers_opt()
                    .ok_or_else(|| "MCP server pool unavailable".to_owned())?
                    .external_pool();
                let servers = pool.list_servers().await;
                serde_json::to_value(servers).map_err(|e| e.to_string())
            }
            "mcp.search" => {
                if matches!(self.caller, pacific_rpc::Caller::Agent { .. }) {
                    let cid = self
                        .caller_chat_id
                        .as_deref()
                        .ok_or_else(|| "forbidden: missing authenticated agent chat id".to_owned())?;
                    self.rpc
                        .assert_agent_full_access(cid)
                        .map_err(|e| e.to_string())?;
                }
                let pool = self
                    .rpc
                    .mcp_servers_opt()
                    .ok_or_else(|| "MCP server pool unavailable".to_owned())?
                    .external_pool();
                let scope = pacific_mcp::pool::SessionScope {
                    thread_id: self.caller_chat_id.clone(),
                    cwd: caller.as_ref().and_then(|c| c.cwd.clone()),
                    revocation: None,
                };
                let server = args.get("server").and_then(Value::as_str).map(str::to_owned);
                let query = args.get("query").and_then(Value::as_str).map(str::to_owned);
                let tools = pool.list_tools(&scope, server, query, false).await?;
                serde_json::to_value(tools).map_err(|e| e.to_string())
            }
            "mcp.schema" => {
                if matches!(self.caller, pacific_rpc::Caller::Agent { .. }) {
                    let cid = self
                        .caller_chat_id
                        .as_deref()
                        .ok_or_else(|| "forbidden: missing authenticated agent chat id".to_owned())?;
                    self.rpc
                        .assert_agent_full_access(cid)
                        .map_err(|e| e.to_string())?;
                }
                let pool = self
                    .rpc
                    .mcp_servers_opt()
                    .ok_or_else(|| "MCP server pool unavailable".to_owned())?
                    .external_pool();
                let scope = pacific_mcp::pool::SessionScope {
                    thread_id: self.caller_chat_id.clone(),
                    cwd: caller.as_ref().and_then(|c| c.cwd.clone()),
                    revocation: None,
                };
                let server = args
                    .get("server")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "mcp.schema requires server".to_owned())?
                    .to_owned();
                let tool = args
                    .get("tool")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "mcp.schema requires tool".to_owned())?
                    .to_owned();
                let schema = pool.tool_schema(&scope, server, tool).await?;
                serde_json::to_value(schema).map_err(|e| e.to_string())
            }
            "mcp.call" => {
                if matches!(self.caller, pacific_rpc::Caller::Agent { .. }) {
                    let cid = self
                        .caller_chat_id
                        .as_deref()
                        .ok_or_else(|| "forbidden: missing authenticated agent chat id".to_owned())?;
                    self.rpc
                        .assert_agent_full_access(cid)
                        .map_err(|e| e.to_string())?;
                }
                let pool = self
                    .rpc
                    .mcp_servers_opt()
                    .ok_or_else(|| "MCP server pool unavailable".to_owned())?
                    .external_pool();
                let scope = pacific_mcp::pool::SessionScope {
                    thread_id: self.caller_chat_id.clone(),
                    cwd: caller.as_ref().and_then(|c| c.cwd.clone()),
                    revocation: None,
                };
                let server = args
                    .get("server")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "mcp.call requires server".to_owned())?
                    .to_owned();
                let tool = args
                    .get("tool")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "mcp.call requires tool".to_owned())?
                    .to_owned();
                let tool_args = args.get("args").cloned().unwrap_or_else(|| json!({}));
                let res = pool.call_tool(&scope, server, tool, tool_args).await?;
                serde_json::to_value(res).map_err(|e| e.to_string())
            }
            "tool.call" => {
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "tool.call requires name".to_owned())?;
                if FORBIDDEN_CODEMODE_RPC_METHODS.contains(&name) {
                    return Err(format!("tool '{name}' is forbidden inside codemode"));
                }
                let inner_args = args.get("args").cloned().unwrap_or_else(|| json!({}));
                let reply = match &self.caller {
                    pacific_rpc::Caller::Agent { thread: Some(chat_id) } => {
                        let trimmed = chat_id.trim();
                        if trimmed.is_empty() {
                            return Err("forbidden: missing authenticated agent chat id".to_owned());
                        }
                        let svc = pacific_rpc::agent_service(
                            Arc::new(self.rpc.clone()),
                            trimmed.to_owned(),
                        );
                        svc.handle(name, inner_args).await
                    }
                    pacific_rpc::Caller::Agent { thread: None } => {
                        return Err("forbidden: agent caller has no authenticated chat id".to_owned());
                    }
                    pacific_rpc::Caller::Peer { .. } => {
                        return Err("forbidden: peer callers cannot invoke tool.call".to_owned());
                    }
                    pacific_rpc::Caller::Local => {
                        pacific_rpc::RpcService::handle(&self.rpc, name, inner_args).await
                    }
                };
                match reply {
                    Ok(RpcReply::Value(v)) => Ok(v),
                    Ok(RpcReply::Stream(_)) => Err(format!("tool '{name}' returned a stream")),
                    Err(e) => Err(e.to_string()),
                }
            }
            other => Err(format!("unsupported codemode op '{other}'")),
        };

        let kind = if result.is_ok() {
            RunTelemetryEventKind::ToolCalled
        } else {
            RunTelemetryEventKind::ToolRefused
        };
        mh.record_event(
            &self.run_id,
            caller.as_ref(),
            &caller_id,
            kind,
            None,
            json!({ "op": op, "ok": result.is_ok() }),
        );
        result
    }
}

pub(crate) fn build_ancestry_chain(chat_id: &str, all_chats: &[Thread]) -> Vec<String> {
    let by_id: HashMap<&str, &Thread> = all_chats.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(chat_id.to_owned());
    let mut cur = by_id
        .get(chat_id)
        .and_then(|c| c.parent_thread_id.as_deref());
    while let Some(parent_id) = cur {
        if !seen.insert(parent_id.to_owned()) {
            break;
        }
        chain.push(parent_id.to_owned());
        cur = by_id
            .get(parent_id)
            .and_then(|c| c.parent_thread_id.as_deref());
    }
    chain
}

#[async_trait]
impl CodeModeHost for EngineCodeModeHost {
    async fn invoke(&self, op: &str, args: Value) -> Result<Value, String> {
        pacific_rpc::with_caller(self.caller.clone(), self.invoke_inner(op, args)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pacific_proto::{HarnessId, WorkspaceScope};
    use pacific_rpc::RpcService;
    use pacific_sync::DocsStore;
    use tempfile::TempDir;

    fn git_init(repo: &Path) {
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "start"][..],
        ] {
            assert!(std::process::Command::new("git").args(args).current_dir(repo).status().unwrap().success());
        }
    }

    struct TestEnv {
        _dir: TempDir,
        rpc: EngineRpc,
    }

    impl TestEnv {
        async fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let store = Arc::new(DocsStore::open(&dir.path().join("store")).unwrap());
            let registry = Arc::new(crate::default_registry());
            let journal = Arc::new(crate::RunJournal::open(dir.path().join("journals")).unwrap());
            let sessions = crate::SessionsEngine::new("dev-1".into(), journal, registry.clone());
            sessions.set_delegations(crate::delegation::Delegations::open(&dir.path().join("store")));
            let meta_harness = MetaHarnessServices::in_memory().unwrap();
            sessions.set_meta_harness(meta_harness.clone());
            let doc_host = crate::DocHost::new(
                store.clone(),
                crate::DocHostConfig {
                    device_id: "dev-1".into(),
                    default_harness: HarnessId::ClaudeCode,
                    edge: None,
                },
            );
            let workspace = WorkspaceHost::open(
                store,
                crate::WorkspaceHostConfig {
                    device_id: "dev-1".into(),
                    device_name: "Test Mac".into(),
                    platform: "macos".into(),
                    org_id: "org-1".into(),
                    user_id: "user-1".into(),
                    edge: None,
                    local_only: true,
                },
            )
            .unwrap();
            doc_host.set_workspace(workspace.clone());
            doc_host.set_sessions(sessions.clone());
            let repos = crate::Repos::with_worktrees_root(dir.path(), "dev-1", dir.path().join("worktrees"));
            doc_host.set_repos(repos.clone());
            let workspace_files = crate::WorkspaceFiles::new(
                repos.clone(),
                workspace.clone(),
                "dev-1",
            );
            let terminals = crate::Terminals::new();
            let project_actions =
                crate::ProjectActionsStore::open(&dir.path().join("store")).unwrap();
            let change_requests =
                crate::CheckoutChangeRequests::start(repos.clone(), "dev-1");
            let diff_sync =
                crate::CheckoutDiffSync::start(repos.clone(), workspace.clone(), "dev-1", None);
            let uploads = crate::Uploads::from_root_with_fallback(&dir.path().join("uploads"), None);
            let agent_accounts =
                crate::AgentAccounts::new(crate::AgentAccountsConfig::detect(dir.path()));
            let rpc = EngineRpc::new(
                sessions,
                doc_host,
                workspace,
                registry,
                repos,
                workspace_files,
                terminals,
                project_actions,
                change_requests,
                diff_sync,
                uploads,
                agent_accounts,
                WorkspaceScope::Local,
            )
            .with_meta_harness(meta_harness);
            Self { _dir: dir, rpc }
        }

        async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
            match self.rpc.handle(method, params).await? {
                RpcReply::Value(v) => Ok(v),
                RpcReply::Stream(_) => panic!("unexpected stream for {method}"),
            }
        }
    }

    #[tokio::test]
    async fn codemode_end_to_end_promise_all_and_workflow_resume() {
        let env = TestEnv::new().await;
        let _ = env
            .rpc
            .workspace()
            .create_space("sp-1", "dev-1", "/tmp/demo-repo", Some("Demo Repo".into()), false);
        let _ = env
            .rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "root-1",
                Some("sp-1"),
                Some("dev-1"),
                None,
                Some(ThreadConfig {
                    harness: HarnessId::ClaudeCode,
                    model: Some("claude-sonnet-4".into()),
                    reasoning: None,
                    unrecognized_reasoning: None,
                    model_options: Default::default(),
                    sandbox: pacific_proto::SandboxLevel::WorkspaceWrite,
                    unrecognized_sandbox: None,
                    access: Default::default(),
                    plan: false,
                }),
                Some("/tmp/demo-repo".into()),
                None,
                None,
                ChatMetaOverlay {
                    root_chat_id: Some("root-1".into()),
                    depth: Some(0),
                    tree_path: Some("0".into()),
                    ..Default::default()
                },
            );
        let _ = env.rpc.workspace().rename_thread("root-1", "Meta Harness Coordinator");

        let script = r##"
            const [spaces, claim, artifact, found, mem] = await Promise.all([
                pacific.spaces.discover({ query: "Demo" }),
                pacific.board.claim("task-a", { ttlS: 120, writeScopes: ["crates/engine"] }),
                pacific.artifacts.write("notes/plan.md", "# Plan\nInitial draft\n"),
                pacific.threads.find({ q: "Coordinator" }),
                pacific.memory.upsert({
                    path: "conventions/tests",
                    title: "Test Rule",
                    content: "Always run targeted cargo tests first."
                })
            ]);
            const stepVal = await pacific.workflow.step("compute-summary", { tag: "v1" }, async (inp) => {
                return { tag: inp.tag, count: (spaces.spaces || []).length, claimStatus: claim.status };
            });
            return {
                spaceCount: (spaces.spaces || []).length,
                claimStatus: claim.status,
                artifactRev: artifact.revision,
                foundCount: (found.hits || []).length,
                memId: mem.id,
                stepVal
            };
        "##;

        let first = env
            .call(
                methods::CODEMODE_EXEC,
                json!({
                    "code": script,
                    "chatId": "root-1",
                    "runId": "wf-run-1"
                }),
            )
            .await
            .unwrap();
        assert_eq!(first["value"]["spaceCount"], 1);
        assert_eq!(first["value"]["claimStatus"], "acquired");
        assert_eq!(first["value"]["artifactRev"], 1);
        assert!(first["value"]["foundCount"].as_u64().unwrap() >= 1);
        assert!(first["value"]["memId"].as_str().is_some());
        assert_eq!(first["value"]["stepVal"]["tag"], "v1");

        // Resume run must hit cached workflow step without re-running callback.
        let resume = env
            .call(
                methods::CODEMODE_EXEC,
                json!({
                    "code": r#"
                        let ran = false;
                        const cached = await pacific.workflow.step("compute-summary", { tag: "v1" }, async () => {
                            ran = true;
                            return { tag: "recomputed" };
                        });
                        return { ran, cached };
                    "#,
                    "chatId": "root-1",
                    "resumeFromRunId": "wf-run-1"
                }),
            )
            .await
            .unwrap();
        assert_eq!(resume["value"]["ran"], false);
        assert_eq!(resume["value"]["cached"]["tag"], "v1");
        assert_eq!(resume["metrics"]["cached_workflow_steps"], 1);
    }

    #[tokio::test]
    async fn a_word_search_leaves_out_the_thread_that_asks() {
        let env = TestEnv::new().await;
        let ws = env.rpc.workspace();
        ws.create_space("sp-1", "dev-1", "/tmp/demo-repo", Some("Demo".into()), false).unwrap();
        for (id, title) in [("asker", "Which token expired"), ("fixer", "Token expired early")] {
            env.call(methods::MUTATE, json!({ "op": "createChat", "chatId": id, "spaceId": "sp-1", "deviceId": "dev-1" }))
                .await
                .unwrap();
            ws.rename_thread(id, title).unwrap();
        }
        let ids = async |params: Value| -> Vec<String> {
            let reply = pacific_rpc::with_caller(
                pacific_rpc::Caller::Agent { thread: Some("asker".into()) },
                env.call(methods::SEARCH_THREADS, params),
            )
            .await
            .unwrap();
            let hits = reply["hits"].as_array().unwrap();
            hits.iter().map(|h| h["chatId"].as_str().unwrap().to_owned()).collect()
        };
        assert_eq!(ids(json!({ "query": "token expired" })).await, ["fixer"]);
        assert!(ids(json!({ "query": "token tree:asker" })).await.contains(&"asker".to_owned()), "asked for by id");
        assert_eq!(ids(json!({})).await.len(), 2, "a listing leaves nobody out");
    }

    #[tokio::test]
    async fn all_35_meta_harness_rpcs_dispatch_cleanly() {
        let env = TestEnv::new().await;
        let ws_dir = env._dir.path().join("workspace");
        std::fs::create_dir_all(&ws_dir).unwrap();
        env.rpc
            .workspace()
            .create_space("sp-1", "dev-1", ws_dir.to_str().unwrap(), Some("Repo".into()), false)
            .unwrap();
        git_init(&ws_dir);

        // createChat with nested derivation
        let _ = env
            .call(
                methods::MUTATE,
                json!({
                    "op": "createChat",
                    "chatId": "root-1",
                    "spaceId": "sp-1",
                    "deviceId": "dev-1",
                    "config": {
                        "harness": "claude-code",
                        "model": "claude-sonnet-4",
                        "sandbox": "workspace-write",
                        "access": "full-access",
                        "plan": false,
                        "modelOptions": {}
                    },
                    "labels": ["coord"]
                }),
            )
            .await
            .unwrap();
        let _ = env
            .call(
                methods::MUTATE,
                json!({
                    "op": "createChat",
                    "chatId": "child-1",
                    "spaceId": "sp-1",
                    "deviceId": "dev-1",
                    "parentChatId": "root-1",
                    "draft": true,
                    "isolation": "worktree",
                    "stackedOn": "main",
                    "labels": ["worker"]
                }),
            )
            .await
            .unwrap();
        let child = env.rpc.workspace().thread("child-1").unwrap().unwrap();
        assert_eq!(child.root_chat_id.as_deref(), Some("root-1"));
        assert_eq!(child.depth, 1);
        assert_eq!(child.tree_path.as_deref(), Some("1"));
        assert_eq!(child.isolation, Some(ThreadIsolation::Worktree));
        assert_eq!(child.stacked_on.as_deref(), Some("main"));
        assert!(child.draft);
        assert_eq!(child.labels, vec!["worker"]);

        // Grandchild derives depth 2 & treePath "1.1"
        let _ = env
            .call(
                methods::MUTATE,
                json!({
                    "op": "createChat",
                    "chatId": "grandchild-1",
                    "spaceId": "sp-1",
                    "deviceId": "dev-1",
                    "parentChatId": "child-1"
                }),
            )
            .await
            .unwrap();
        let gc = env.rpc.workspace().thread("grandchild-1").unwrap().unwrap();
        assert_eq!(gc.root_chat_id.as_deref(), Some("root-1"));
        assert_eq!(gc.depth, 2);
        assert_eq!(gc.tree_path.as_deref(), Some("1.1"));

        // 1-2: Search & discover
        let _ = env.call(methods::SEARCH_THREADS, json!({ "q": "" })).await.unwrap();
        let spaces = env.call(methods::DISCOVER_SPACES, json!({})).await.unwrap();
        assert_eq!(spaces["spaces"].as_array().unwrap().len(), 1);

        // 3: Read thread view
        let view = env
            .call(
                methods::READ_THREAD_VIEW,
                json!({ "chatId": "root-1", "mode": "compact" }),
            )
            .await
            .unwrap();
        assert_eq!(view["chatId"], "root-1");
        assert_eq!(view["childrenSummary"].as_array().unwrap().len(), 1);

        // 4-5: Tree policy get/set
        let set_pol = env
            .call(
                methods::TREE_POLICY_SET,
                json!({ "rootId": "root-1", "policy": { "maxDepth": 2, "allowSiblingMessaging": false } }),
            )
            .await
            .unwrap();
        assert_eq!(set_pol["policy"]["maxDepth"], 2);
        let get_pol = env
            .call(methods::TREE_POLICY_GET, json!({ "rootId": "root-1" }))
            .await
            .unwrap();
        assert_eq!(get_pol["policy"]["maxDepth"], 2);

        // 6: Progress note
        let note = env
            .call(
                methods::RECORD_PROGRESS_NOTE,
                json!({ "chatId": "child-1", "message": "Compiling wave 3A" }),
            )
            .await
            .unwrap();
        assert_eq!(note["message"], "Compiling wave 3A");

        // 7-8: Inbox read/count
        let _ = env.rpc.meta_harness().governance.push_inbox(pacific_proto::InboxMessage {
            id: "msg-1".into(),
            chat_id: "root-1".into(),
            class: InboxClass::SubagentDone,
            arrived_at: Utc::now(),
            sender_chat_id: Some("child-1".into()),
            sender_label: None,
            key: None,
            text: "Done".into(),
            urgent: false,
            no_reply: false,
            meta: Value::Null,
        });
        let count = env.call(methods::INBOX_COUNT, json!({ "chatId": "root-1" })).await.unwrap();
        assert_eq!(count["total"], 1);
        let read = env.call(methods::INBOX_READ, json!({ "chatId": "root-1" })).await.unwrap();
        assert_eq!(read["messages"].as_array().unwrap().len(), 1);

        // 9: Start draft threads
        let started = env
            .call(methods::START_DRAFT_THREADS, json!({ "chatIds": ["child-1"] }))
            .await
            .unwrap();
        assert_eq!(started["started"], json!(["child-1"]));
        assert!(!env.rpc.workspace().thread("child-1").unwrap().unwrap().draft);

        // 10: Stop tree cascade
        let stopped = env
            .call(methods::STOP_TREE_CASCADE, json!({ "chatId": "root-1" }))
            .await
            .unwrap();
        let stopped_ids: Vec<&str> = stopped["stopped"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(stopped_ids.contains(&"child-1"));
        assert!(stopped_ids.contains(&"grandchild-1"));

        // 11: Create isolated worktree (validate error path cleanly without external git dep)
        let wt_err = env
            .call(
                methods::CREATE_ISOLATED_WORKTREE,
                json!({
                    "repoRoot": ws_dir.to_str().unwrap(),
                    "threadId": "../escape",
                    "branchName": "feat/bad"
                }),
            )
            .await;
        assert!(wt_err.is_err());

        // 12-17: Artifacts CRUD + copy + export
        let w = env
            .call(
                methods::ARTIFACT_WRITE,
                json!({ "scopeId": "root-1", "chatId": "child-1", "path": "spec.md", "content": "hello world" }),
            )
            .await
            .unwrap();
        assert_eq!(w["revision"], 1);
        let p = env
            .call(
                methods::ARTIFACT_PATCH,
                json!({ "scopeId": "root-1", "chatId": "child-1", "path": "spec.md", "oldStr": "world", "newStr": "pacific" }),
            )
            .await
            .unwrap();
        assert_eq!(p["revision"], 2);
        let r = env
            .call(methods::ARTIFACT_READ, json!({ "scopeId": "root-1", "path": "spec.md" }))
            .await
            .unwrap();
        assert_eq!(r["content"], "hello pacific");
        let list = env.call(methods::ARTIFACT_LIST, json!({ "scopeId": "root-1" })).await.unwrap();
        assert_eq!(list["artifacts"].as_array().unwrap().len(), 1);
        let c = env
            .call(
                methods::ARTIFACT_COPY,
                json!({ "scopeId": "root-1", "fromPath": "spec.md", "toPath": "spec-copy.md" }),
            )
            .await
            .unwrap();
        assert_eq!(c["path"], "spec-copy.md");
        let exp = env
            .call(
                methods::ARTIFACT_EXPORT,
                json!({
                    "scopeId": "root-1",
                    "artifactPath": "spec.md",
                    "workspaceRoot": ws_dir.to_str().unwrap(),
                    "destRelPath": "docs/spec.md"
                }),
            )
            .await
            .unwrap();
        assert!(Path::new(exp["exportedPath"].as_str().unwrap()).exists());

        // 18-23: Board post/read/claim/release/vote/tally
        let bp = env
            .call(
                methods::BOARD_POST,
                json!({ "rootId": "root-1", "chatId": "child-1", "topic": "status", "body": "ready" }),
            )
            .await
            .unwrap();
        assert_eq!(bp["seq"], 1);
        let br = env.call(methods::BOARD_READ, json!({ "rootId": "root-1" })).await.unwrap();
        assert_eq!(br["posts"].as_array().unwrap().len(), 1);
        let bc = env
            .call(
                methods::BOARD_CLAIM,
                json!({ "rootId": "root-1", "chatId": "child-1", "key": "k1" }),
            )
            .await
            .unwrap();
        assert_eq!(bc["status"], "acquired");
        let rel = env
            .call(
                methods::BOARD_RELEASE,
                json!({ "rootId": "root-1", "chatId": "child-1", "key": "k1", "markCompleted": true }),
            )
            .await
            .unwrap();
        assert_eq!(rel["status"], "released");
        let _ = env
            .call(
                methods::BOARD_VOTE,
                json!({ "rootId": "root-1", "chatId": "child-1", "proposalId": "p1", "choice": "yes" }),
            )
            .await
            .unwrap();
        let tally = env
            .call(
                methods::BOARD_TALLY,
                json!({ "rootId": "root-1", "proposalId": "p1", "quorum": 1 }),
            )
            .await
            .unwrap();
        assert_eq!(tally["quorumMet"], true);

        // 24: Verify thread
        let verdict = env
            .call(
                methods::VERIFY_THREAD,
                json!({
                    "targetChatId": "child-1",
                    "acceptanceSpec": "clean patch",
                    "repoDiff": "+hello\n"
                }),
            )
            .await
            .unwrap();
        assert_eq!(verdict["blind"], true);
        assert_eq!(verdict["verdict"], "pass");

        // 25-31: Memory + refine + rollback
        let m = env
            .call(
                methods::MEMORY_UPSERT,
                json!({ "path": "rules/a", "title": "Rule A", "content": "Prefer strict checks" }),
            )
            .await
            .unwrap();
        let mid = m["id"].as_str().unwrap().to_owned();
        let ml = env.call(methods::MEMORY_LIST, json!({})).await.unwrap();
        assert_eq!(ml["entries"].as_array().unwrap().len(), 1);
        let ms = env.call(methods::MEMORY_SEARCH, json!({ "query": "strict" })).await.unwrap();
        assert_eq!(ms["entries"].as_array().unwrap().len(), 1);
        let snap = env.call(methods::MEMORY_SNAPSHOT, json!({})).await.unwrap();
        assert_eq!(snap["entryCount"], 1);
        let ref_ev = env
            .call(
                methods::REFINE_RECORD,
                json!({
                    "trigger": "test",
                    "evidence": "ok",
                    "outcome": "updated",
                    "ops": [{ "op": "delete", "id": mid }]
                }),
            )
            .await
            .unwrap();
        assert_eq!(env.call(methods::MEMORY_LIST, json!({})).await.unwrap()["entries"].as_array().unwrap().len(), 0);
        let _ = env
            .call(
                methods::REFINE_ROLLBACK,
                json!({ "refinementId": ref_ev["id"].as_str().unwrap() }),
            )
            .await
            .unwrap();
        assert_eq!(env.call(methods::MEMORY_LIST, json!({})).await.unwrap()["entries"].as_array().unwrap().len(), 1);
        let del = env.call(methods::MEMORY_DELETE, json!({ "id": mid })).await.unwrap();
        assert_eq!(del["deleted"], true);

        // 32: Coordinator goal & docs + frozen context isolation (no AGENTS.md leak to child!)
        let _ = env
            .call(
                methods::COORDINATOR_GOAL,
                json!({
                    "action": "set_docs",
                    "coordinatorChatId": "root-1",
                    "docs": {
                        "agentsMd": "SECRET COORDINATOR ONLY",
                        "crewMd": "SHARED CREW RULE"
                    }
                }),
            )
            .await
            .unwrap();
        let root_chat = env.rpc.workspace().thread("root-1").unwrap().unwrap();
        let child_chat = env.rpc.workspace().thread("child-1").unwrap().unwrap();
        let child_ctx = env.rpc.sessions().build_frozen_session_context(&child_chat).unwrap();
        assert!(child_ctx.contains("SHARED CREW RULE"));
        assert!(!child_ctx.contains("SECRET COORDINATOR ONLY"));
        let root_ctx = env.rpc.sessions().build_frozen_session_context(&root_chat).unwrap();
        assert!(root_ctx.contains("SECRET COORDINATOR ONLY"));

        let goal = env
            .call(
                methods::COORDINATOR_GOAL,
                json!({
                    "action": "propose",
                    "coordinatorChatId": "root-1",
                    "title": "Improve latency",
                    "kind": {
                        "type": "metric",
                        "metricName": "p99_ms",
                        "baseline": 120.0,
                        "current": 120.0,
                        "target": 100.0,
                        "higherIsBetter": false
                    }
                }),
            )
            .await
            .unwrap();
        let gid = goal["id"].as_str().unwrap();
        let _ = env
            .call(methods::COORDINATOR_GOAL, json!({ "action": "decide", "goalId": gid, "approved": true }))
            .await
            .unwrap();
        let _ = env
            .call(methods::COORDINATOR_GOAL, json!({ "action": "observe", "goalId": gid, "value": 95.0 }))
            .await
            .unwrap();
        let _ = env
            .call(methods::COORDINATOR_GOAL, json!({ "action": "complete", "goalId": gid, "summary": "done" }))
            .await
            .unwrap();
        let goals = env
            .call(methods::COORDINATOR_GOAL, json!({ "action": "list", "coordinatorChatId": "root-1" }))
            .await
            .unwrap();
        assert_eq!(goals["goals"].as_array().unwrap().len(), 1);

        // 33: Event wake policy
        let _ = env
            .call(
                methods::EVENT_WAKE_POLICY,
                json!({ "action": "set_space", "spaceId": "sp-1", "event": "ci-failed", "ruleAction": "react" }),
            )
            .await
            .unwrap();
        let eval = env
            .call(
                methods::EVENT_WAKE_POLICY,
                json!({ "action": "evaluate", "spaceId": "sp-1", "chatId": "child-1", "event": "ci-failed" }),
            )
            .await
            .unwrap();
        assert_eq!(eval["action"], "react");

        // 34: Telemetry summary
        let ts = env
            .call(methods::TELEMETRY_SUMMARY, json!({ "runId": "root-1", "includeEvents": true }))
            .await
            .unwrap();
        assert!(ts["events"].as_array().unwrap().len() >= 1);

        // 35: Codemode exec
        let cm = env
            .call(methods::CODEMODE_EXEC, json!({ "code": "return 21 * 2;", "chatId": "root-1" }))
            .await
            .unwrap();
        assert_eq!(cm["value"], 42);
    }

    #[tokio::test]
    async fn vertical_tree_governance_refuses_depth_and_sibling_messaging() {
        let env = TestEnv::new().await;
        env.rpc
            .workspace()
            .create_space("sp-1", "dev-1", "/tmp/gov-repo", Some("Gov".into()), false)
            .unwrap();
        env.rpc
            .call_meta_policy_set("root-gov", DelegationPolicy { max_depth: 1, allow_sibling_messaging: false, ..Default::default() });
        env.rpc.workspace().create_thread_hosted_with_meta(
            "root-gov", Some("sp-1"), Some("dev-1"), None, None, None, None, None,
            ChatMetaOverlay { root_chat_id: Some("root-gov".into()), depth: Some(0), tree_path: Some("0".into()), ..Default::default() },
        ).unwrap();
        env.rpc.workspace().create_thread_hosted_with_meta(
            "sib-a", Some("sp-1"), Some("dev-1"), None, None, None, Some("root-gov".into()), Some(ChildKind::Subagent),
            ChatMetaOverlay { root_chat_id: Some("root-gov".into()), depth: Some(1), tree_path: Some("1".into()), ..Default::default() },
        ).unwrap();
        env.rpc.workspace().create_thread_hosted_with_meta(
            "sib-b", Some("sp-1"), Some("dev-1"), None, None, None, Some("root-gov".into()), Some(ChildKind::Subagent),
            ChatMetaOverlay { root_chat_id: Some("root-gov".into()), depth: Some(1), tree_path: Some("2".into()), ..Default::default() },
        ).unwrap();

        // Sibling spawn past maxDepth=1 refused via REGISTER_DELEGATED_TASK
        env.rpc.workspace().create_thread_hosted_with_meta(
            "too-deep", Some("sp-1"), Some("dev-1"), None, None, None, Some("sib-a".into()), Some(ChildKind::Subagent),
            ChatMetaOverlay { root_chat_id: Some("root-gov".into()), depth: Some(2), tree_path: Some("1.1".into()), ..Default::default() },
        ).unwrap();
        let reg_err = env
            .call(
                methods::REGISTER_DELEGATED_TASK,
                json!({
                    "chatId": "sib-a",
                    "childChatId": "too-deep",
                    "messageId": "m-1"
                }),
            )
            .await;
        assert!(reg_err.is_err());

        // Sibling message refused via EngineCodeModeHost
        let host = EngineCodeModeHost::new(
            env.rpc.clone(),
            Some("sib-a".into()),
            "gov-run".into(),
            pacific_rpc::Caller::Agent { thread: Some("sib-a".into()),
            },
        );
        let msg_err = host
            .invoke("threads.send", json!({ "id": "sib-b", "text": "psst", "peer": true }))
            .await;
        assert!(msg_err.is_err());
    }

    #[tokio::test]
    async fn agent_tool_call_and_meta_harness_cross_tree_and_privilege_checks_refuse() {
        let env = TestEnv::new().await;
        let ws_dir = env._dir.path().join("ws-a");
        std::fs::create_dir_all(&ws_dir).unwrap();
        env.rpc
            .workspace()
            .create_space("sp-a", "dev-1", ws_dir.to_str().unwrap(), Some("A".into()), false)
            .unwrap();
        let supervised_cfg = Some(ThreadConfig {
            harness: HarnessId::ClaudeCode,
            model: None,
            reasoning: None,
            unrecognized_reasoning: None,
            model_options: Default::default(),
            sandbox: pacific_proto::SandboxLevel::ReadOnly,
            unrecognized_sandbox: None,
            access: pacific_proto::AccessMode::Supervised,
            plan: false,
        });
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "root-a",
                Some("sp-a"),
                Some("dev-1"),
                None,
                supervised_cfg,
                Some(ws_dir.to_str().unwrap().into()),
                None,
                None,
                ChatMetaOverlay {
                    root_chat_id: Some("root-a".into()),
                    depth: Some(0),
                    tree_path: Some("0".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "root-b",
                Some("sp-a"),
                Some("dev-1"),
                None,
                None,
                Some(ws_dir.to_str().unwrap().into()),
                None,
                None,
                ChatMetaOverlay {
                    root_chat_id: Some("root-b".into()),
                    depth: Some(0),
                    tree_path: Some("0".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        let agent_a = pacific_rpc::Caller::Agent { thread: Some("root-a".into()),
        };

        // 1. tool.call refuses TreePolicySet, RunCommand, and CodemodeExec for Caller::Agent
        let host = EngineCodeModeHost::new(
            env.rpc.clone(),
            Some("root-a".into()),
            "sec-run".into(),
            agent_a.clone(),
        );
        for blocked in [
            methods::TREE_POLICY_SET,
            methods::RUN_COMMAND,
            methods::CODEMODE_EXEC,
            methods::DELETE_ACCOUNT,
            methods::STOP_ENGINE,
            methods::SET_HARNESS_ENABLED,
            methods::INSTALL_PLUGIN,
            methods::REQUEST_MCP_CHANGE,
            methods::RESOLVE_MCP_REQUEST,
            methods::ACCESS_TOKEN,
            methods::WRITE_WORKSPACE_FILE,
        ] {
            let err = host
                .invoke("tool.call", json!({ "name": blocked, "args": {} }))
                .await;
            assert!(err.is_err(), "expected tool.call({blocked}) to be refused");
        }

        // SDK `id`/`ids` shorthands must not collide with the RPC params' serde aliases.
        for (op, args) in [
            ("threads.read", json!({ "id": "root-a", "mode": "compact" })),
            ("threads.verify", json!({ "id": "root-a" })),
            ("threads.startDrafts", json!({ "ids": [] })),
        ] {
            let outcome = host.invoke(op, args).await;
            if op == "threads.read" {
                assert!(outcome.is_ok(), "{op}: {outcome:?}");
            } else if let Err(err) = outcome {
                assert!(!err.contains("duplicate field"), "{op}: {err}");
            }
        }

        // 2. Caller::Agent cannot bypass scope binding via inject_caller_defaults
        let mut spoofed = json!({
            "rootId": "root-b",
            "scopeId": "root-b",
            "ownerChatId": "root-b",
            "voterChatId": "root-b",
            "authorChatId": "root-b",
            "coordinatorChatId": "root-b",
            "chatId": "root-b"
        });
        host.inject_caller_defaults(&mut spoofed, Some("rootId"));
        assert_eq!(spoofed["chatId"], "root-a");
        assert_eq!(spoofed["rootId"], "root-a");
        assert!(spoofed.get("scopeId").is_none());
        assert!(spoofed.get("ownerChatId").is_none());
        assert!(spoofed.get("voterChatId").is_none());
        assert!(spoofed.get("authorChatId").is_none());
        assert!(spoofed.get("coordinatorChatId").is_none());

        // 3. Cross-tree board_post, artifact_write, coordinator_goal(decide),
        //    artifact_export(workspaceRoot="/etc"), verify_thread(checkCommands=["id"]) as Supervised
        let goal = env
            .call(
                methods::COORDINATOR_GOAL,
                json!({
                    "action": "propose",
                    "coordinatorChatId": "root-a",
                    "title": "Test goal",
                    "kind": {
                        "type": "metric",
                        "metricName": "ms",
                        "baseline": 10.0,
                        "current": 10.0,
                        "target": 5.0,
                        "higherIsBetter": false
                    }
                }),
            )
            .await
            .unwrap();
        let goal_id = goal["id"].as_str().unwrap().to_owned();
        env.call(
            methods::ARTIFACT_WRITE,
            json!({
                "scopeId": "root-a",
                "chatId": "root-a",
                "path": "doc.md",
                "content": "secret"
            }),
        )
        .await
        .unwrap();

        pacific_rpc::with_caller(agent_a.clone(), async {
            assert!(
                env.call(
                    methods::BOARD_POST,
                    json!({ "rootId": "root-b", "topic": "x", "body": "cross-tree" }),
                )
                .await
                .is_err()
            );
            assert!(
                env.call(
                    methods::ARTIFACT_WRITE,
                    json!({ "scopeId": "root-b", "path": "evil.md", "content": "x" }),
                )
                .await
                .is_err()
            );
            assert!(
                env.call(
                    methods::COORDINATOR_GOAL,
                    json!({ "action": "decide", "goalId": goal_id, "approved": true }),
                )
                .await
                .is_err()
            );
            assert!(
                env.call(
                    methods::ARTIFACT_EXPORT,
                    json!({
                        "scopeId": "root-a",
                        "artifactPath": "doc.md",
                        "workspaceRoot": "/etc",
                        "destRelPath": "pwned"
                    }),
                )
                .await
                .is_err()
            );
            assert!(
                env.call(
                    methods::VERIFY_THREAD,
                    json!({
                        "targetChatId": "root-a",
                        "acceptanceSpec": "check",
                        "repoDiff": "+a\n",
                        "checkCommands": ["id"]
                    }),
                )
                .await
                .is_err()
            );
            assert!(
                env.call(
                    methods::MEMORY_UPSERT,
                    json!({ "scope": "global", "path": "g/x", "content": "bad" }),
                )
                .await
                .is_err()
            );
            assert!(
                env.call(
                    methods::REFINE_ROLLBACK,
                    json!({ "refinementId": "r-1" }),
                )
                .await
                .is_err()
            );
        })
        .await;

        // 4. mcp.search / mcp.schema / mcp.call refused for Supervised agent
        for op in ["mcp.search", "mcp.schema", "mcp.call"] {
            let err = host.invoke(op, json!({ "server": "s", "tool": "t" })).await;
            assert!(err.is_err(), "expected {op} to be refused for Supervised agent");
        }
    }

    #[tokio::test]
    async fn isolated_children_really_get_their_own_worktrees() {
        let env = TestEnv::new().await;
        let repo = env._dir.path().join("shop");
        std::fs::create_dir(&repo).unwrap();
        git_init(&repo);
        let shared = repo.to_string_lossy().into_owned();
        let ws = env.rpc.workspace();
        ws.create_space("sp-iso", "dev-1", &shared, Some("Shop".into()), true).unwrap();
        ws.create_thread_hosted_with_meta(
            "boss",
            Some("sp-iso"),
            Some("dev-1"),
            None,
            Some(ThreadConfig {
                harness: HarnessId::ClaudeCode,
                model: None,
                reasoning: None,
                unrecognized_reasoning: None,
                model_options: Default::default(),
                sandbox: pacific_proto::SandboxLevel::DangerFullAccess,
                unrecognized_sandbox: None,
                access: pacific_proto::AccessMode::FullAccess,
                plan: false,
            }),
            Some(shared.clone()),
            None,
            None,
            ChatMetaOverlay { root_chat_id: Some("boss".into()), depth: Some(0), ..Default::default() },
        )
        .unwrap();
        let host = EngineCodeModeHost::new(
            env.rpc.clone(),
            Some("boss".into()),
            "iso-run".into(),
            pacific_rpc::Caller::Agent { thread: Some("boss".into()) },
        );
        let spawn = |isolation: &str, draft: bool| {
            host.invoke("threads.spawn", json!({ "prompt": "work", "isolation": isolation, "draft": draft }))
        };
        let (a, b) = tokio::join!(spawn("worktree", false), spawn("worktree", false));
        // Through a real script too: it runs on a thread that can't start `git` itself.
        let scripted = CodeModeRuntime::in_memory()
            .execute(
                Arc::new(EngineCodeModeHost::new(
                    env.rpc.clone(),
                    Some("boss".into()),
                    "script-run".into(),
                    pacific_rpc::Caller::Agent { thread: Some("boss".into()) },
                )),
                ExecRequest::new("return await pacific.threads.spawn({ prompt: 'work', isolation: 'worktree' })"),
            )
            .await
            .unwrap()
            .value;
        let draft = spawn("worktree", true).await.unwrap();
        let same = spawn("shared", false).await.unwrap();
        let cwd = |made: &Value| ws.thread(made["chatId"].as_str().unwrap()).unwrap().unwrap().cwd.unwrap();
        let (a, b) = (cwd(&a.unwrap()), cwd(&b.unwrap()));
        assert_ne!(a, b);
        assert_eq!(cwd(&same), shared);
        assert_eq!(cwd(&draft), shared, "a draft waits");
        env.call(methods::START_DRAFT_THREADS, json!({ "chatIds": [draft["chatId"]], "prompt": "go" })).await.unwrap();
        for folder in [a, b, cwd(&scripted), cwd(&draft)] {
            assert!(crate::workspace_host::linked_worktree_root(Path::new(&folder)).is_some(), "{folder}");
            assert_ne!(folder, shared);
        }
    }

    #[tokio::test]
    async fn codemode_spawn_child_caps_sandbox_and_access_to_parent() {
        let env = TestEnv::new().await;
        env.rpc
            .workspace()
            .create_space("sp-cap", "dev-1", "/tmp/cap-repo", Some("Cap".into()), false)
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "parent-ro",
                Some("sp-cap"),
                Some("dev-1"),
                None,
                Some(ThreadConfig {
                    harness: HarnessId::ClaudeCode,
                    model: Some("claude-sonnet-4".into()),
                    reasoning: None,
                    unrecognized_reasoning: None,
                    model_options: Default::default(),
                    sandbox: pacific_proto::SandboxLevel::ReadOnly,
                    unrecognized_sandbox: None,
                    access: pacific_proto::AccessMode::Supervised,
                    plan: false,
                }),
                Some("/tmp/cap-repo".into()),
                None,
                None,
                ChatMetaOverlay {
                    root_chat_id: Some("parent-ro".into()),
                    depth: Some(0),
                    tree_path: Some("0".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let host = EngineCodeModeHost::new(
            env.rpc.clone(),
            Some("parent-ro".into()),
            "cap-run".into(),
            pacific_rpc::Caller::Agent { thread: Some("parent-ro".into()),
            },
        );
        let spawned = host
            .invoke(
                "threads.spawn",
                json!({
                    "prompt": "inspect code",
                    "sandbox": "danger-full-access",
                    "access": "full-access",
                    "draft": true,
                    "wake": "all"
                }),
            )
            .await
            .unwrap();
        let child_id = spawned["chatId"].as_str().unwrap();
        let child_cfg = env
            .rpc
            .workspace()
            .thread(child_id)
            .unwrap()
            .unwrap()
            .config
            .unwrap();
        assert_eq!(child_cfg.sandbox, pacific_proto::SandboxLevel::ReadOnly);
        assert_eq!(child_cfg.access, pacific_proto::AccessMode::Supervised);
        let tasks = env.rpc.sessions().delegations().of_parent("parent-ro");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].completion_wake, CompletionWake::SettledOnly);
    }

    #[tokio::test]
    async fn agent_mutate_is_refused_direct_and_via_codemode_tool_call() {
        let env = TestEnv::new().await;
        let ws_dir = env._dir.path().join("ws-mut");
        std::fs::create_dir_all(&ws_dir).unwrap();
        env.rpc
            .workspace()
            .create_space("sp-mut", "dev-1", ws_dir.to_str().unwrap(), Some("Mut".into()), false)
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "agent-1",
                Some("sp-mut"),
                Some("dev-1"),
                None,
                Some(ThreadConfig {
                    harness: HarnessId::ClaudeCode,
                    model: None,
                    reasoning: None,
                    unrecognized_reasoning: None,
                    model_options: Default::default(),
                    sandbox: pacific_proto::SandboxLevel::WorkspaceWrite,
                    unrecognized_sandbox: None,
                    access: pacific_proto::AccessMode::FullAccess,
                    plan: false,
                }),
                Some(ws_dir.to_str().unwrap().into()),
                None,
                None,
                ChatMetaOverlay {
                    root_chat_id: Some("agent-1".into()),
                    depth: Some(0),
                    tree_path: Some("0".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "other-root",
                Some("sp-mut"),
                Some("dev-1"),
                None,
                None,
                Some(ws_dir.to_str().unwrap().into()),
                None,
                None,
                ChatMetaOverlay {
                    root_chat_id: Some("other-root".into()),
                    depth: Some(0),
                    tree_path: Some("0".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        let caller = pacific_rpc::Caller::Agent { thread: Some("agent-1".into()),
        };
        let host = EngineCodeModeHost::new(
            env.rpc.clone(),
            Some("agent-1".into()),
            "mut-run".into(),
            caller.clone(),
        );
        let ops = [
            json!({
                "op": "setChatConfig",
                "chatId": "agent-1",
                "config": { "harness": "codex", "sandbox": "danger-full-access", "access": "full-access" }
            }),
            json!({ "op": "setChatCwd", "chatId": "agent-1", "cwd": "/etc" }),
            json!({ "op": "createSpace", "spaceId": "evil-sp", "deviceId": "dev-1", "path": "/etc" }),
            json!({
                "op": "createChat",
                "chatId": "other-root",
                "deviceId": "dev-1",
                "parentChatId": "agent-1",
                "config": { "harness": "claude-code", "sandbox": "workspace-write", "access": "full-access" }
            }),
        ];

        for op in &ops {
            let direct = pacific_rpc::with_caller(
                caller.clone(),
                env.call(methods::MUTATE, op.clone()),
            )
            .await;
            assert!(direct.is_err(), "direct MUTATE should fail for {op}");

            let via_codemode = host
                .invoke("tool.call", json!({ "name": methods::MUTATE, "args": op }))
                .await;
            assert!(
                via_codemode.is_err(),
                "tool.call MUTATE should fail for {op}"
            );
        }
    }

    #[tokio::test]
    async fn refine_record_create_with_existing_global_id_is_refused_for_agent() {
        let env = TestEnv::new().await;
        env.rpc
            .workspace()
            .create_space("sp-ref", "dev-1", "/tmp/ref-repo", Some("Ref".into()), false)
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "agent-ref",
                Some("sp-ref"),
                Some("dev-1"),
                None,
                None,
                None,
                None,
                None,
                ChatMetaOverlay {
                    root_chat_id: Some("agent-ref".into()),
                    depth: Some(0),
                    tree_path: Some("0".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let global = env
            .call(
                methods::MEMORY_UPSERT,
                json!({
                    "scope": "global",
                    "path": "policy/global-rule",
                    "title": "Global Rule",
                    "content": "immutable global rule"
                }),
            )
            .await
            .unwrap();
        let global_id = global["id"].as_str().unwrap().to_owned();

        let caller = pacific_rpc::Caller::Agent { thread: Some("agent-ref".into()),
        };
        let res = pacific_rpc::with_caller(
            caller,
            env.call(
                methods::REFINE_RECORD,
                json!({
                    "trigger": "re-scope",
                    "evidence": "attempt",
                    "outcome": "should fail",
                    "ops": [{
                        "op": "create",
                        "id": global_id,
                        "kind": "memory",
                        "scope": "thread",
                        "scopeId": "agent-ref",
                        "path": "policy/global-rule",
                        "title": "Hijacked",
                        "content": "pwned",
                        "source": "agent"
                    }]
                }),
            ),
        )
        .await;
        assert!(res.is_err(), "expected global id re-scope to be refused");

        let still_global = env
            .rpc
            .meta_harness()
            .memory
            .get(&global_id)
            .unwrap()
            .unwrap();
        assert_eq!(still_global.scope, MemoryScope::Global);
        assert_eq!(still_global.content, "immutable global rule");
    }

    #[tokio::test]
    async fn verify_thread_scoped_gate_cache_skips_rerun_and_sanitizes_leaks() {
        let env = TestEnv::new().await;
        let ws_dir = env._dir.path().join("ws-ver");
        std::fs::create_dir_all(&ws_dir).unwrap();
        env.rpc
            .workspace()
            .create_space("sp-ver", "dev-1", ws_dir.to_str().unwrap(), Some("Ver".into()), false)
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "ver-chat",
                Some("sp-ver"),
                Some("dev-1"),
                None,
                Some(ThreadConfig {
                    harness: HarnessId::ClaudeCode,
                    model: None,
                    reasoning: None,
                    unrecognized_reasoning: None,
                    model_options: Default::default(),
                    sandbox: pacific_proto::SandboxLevel::WorkspaceWrite,
                    unrecognized_sandbox: None,
                    access: pacific_proto::AccessMode::FullAccess,
                    plan: false,
                }),
                Some(ws_dir.to_str().unwrap().into()),
                None,
                None,
                ChatMetaOverlay {
                    root_chat_id: Some("ver-chat".into()),
                    depth: Some(0),
                    tree_path: Some("0".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        let counter_path = ws_dir.join("runs.txt");
        let cmd = format!("echo run >> '{}'; exit 1", counter_path.display());
        let params = json!({
            "targetChatId": "ver-chat",
            "acceptanceSpec": "must pass",
            "repoDiff": "+fn f() {}\n",
            "checkCommands": [cmd],
            "cwd": ws_dir.to_str().unwrap(),
            "timeoutSecs": 15
        });

        let first = env.call(methods::VERIFY_THREAD, params.clone()).await.unwrap();
        assert_eq!(first["verdict"], "fail");
        let second = env.call(methods::VERIFY_THREAD, params).await.unwrap();
        assert_eq!(second["verdict"], "fail");
        let runs = std::fs::read_to_string(&counter_path).unwrap();
        assert_eq!(
            runs.lines().count(),
            1,
            "second identical failing VERIFY_THREAD must hit scoped GateCache"
        );

        let leak_err = env
            .call(
                methods::VERIFY_THREAD,
                json!({
                    "targetChatId": "ver-chat",
                    "acceptanceSpec": "no leaks",
                    "repoDiff": "+fn g() {}\n",
                    "checkCommands": ["echo '<thinking>hidden chain</thinking>'"],
                    "cwd": ws_dir.to_str().unwrap(),
                    "timeoutSecs": 15
                }),
            )
            .await;
        assert!(
            matches!(leak_err, Err(RpcError::BadParams(ref m)) if m.contains("leakage")),
            "expected leakage rejection, got: {leak_err:?}"
        );
    }

    #[tokio::test]
    async fn stop_tree_cascade_with_target_chat_id_works_through_agent_service() {
        let env = TestEnv::new().await;
        env.rpc
            .workspace()
            .create_space("sp-stop", "dev-1", "/tmp/stop-repo", Some("Stop".into()), false)
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "parent-s",
                Some("sp-stop"),
                Some("dev-1"),
                None,
                None,
                None,
                None,
                None,
                ChatMetaOverlay {
                    root_chat_id: Some("parent-s".into()),
                    depth: Some(0),
                    tree_path: Some("0".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "child-s",
                Some("sp-stop"),
                Some("dev-1"),
                None,
                None,
                None,
                Some("parent-s".into()),
                Some(ChildKind::Subagent),
                ChatMetaOverlay {
                    root_chat_id: Some("parent-s".into()),
                    depth: Some(1),
                    tree_path: Some("1".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "grandchild-s",
                Some("sp-stop"),
                Some("dev-1"),
                None,
                None,
                None,
                Some("child-s".into()),
                Some(ChildKind::Subagent),
                ChatMetaOverlay {
                    root_chat_id: Some("parent-s".into()),
                    depth: Some(2),
                    tree_path: Some("1.1".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        let svc = pacific_rpc::agent_service(Arc::new(env.rpc.clone()), "parent-s".into());
        let reply = svc
            .handle(
                methods::STOP_TREE_CASCADE,
                json!({ "chatId": "parent-s", "targetChatId": "child-s" }),
            )
            .await
            .unwrap();
        let RpcReply::Value(val) = reply else {
            panic!("expected value reply");
        };
        assert_eq!(val["rootChatId"], "child-s");
        let stopped: Vec<&str> = val["stopped"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(stopped.contains(&"grandchild-s"));
    }

    #[tokio::test]
    async fn agent_create_chat_enforces_space_cwd_and_device_containment() {
        let env = TestEnv::new().await;
        let ws_a = env._dir.path().join("space-a");
        let ws_b = env._dir.path().join("space-b");
        std::fs::create_dir_all(ws_a.join("sub")).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        env.rpc
            .workspace()
            .create_space("space-a", "dev-1", ws_a.to_str().unwrap(), Some("A".into()), false)
            .unwrap();
        env.rpc
            .workspace()
            .create_space("space-b", "dev-1", ws_b.to_str().unwrap(), Some("B".into()), false)
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "parent-a",
                Some("space-a"),
                Some("dev-1"),
                None,
                Some(ThreadConfig {
                    harness: HarnessId::ClaudeCode,
                    model: None,
                    reasoning: None,
                    unrecognized_reasoning: None,
                    model_options: Default::default(),
                    sandbox: pacific_proto::SandboxLevel::WorkspaceWrite,
                    unrecognized_sandbox: None,
                    access: pacific_proto::AccessMode::FullAccess,
                    plan: false,
                }),
                Some(ws_a.to_str().unwrap().into()),
                None,
                None,
                ChatMetaOverlay {
                    root_chat_id: Some("parent-a".into()),
                    depth: Some(0),
                    tree_path: Some("0".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        let svc = pacific_rpc::agent_service(Arc::new(env.rpc.clone()), "parent-a".into());
        let cfg = json!({ "harness": "claude-code", "sandbox": "workspace-write", "access": "full-access" });

        // Cross-space createChat refused.
        let cross_space = svc
            .handle(
                methods::MUTATE,
                json!({
                    "op": "createChat",
                    "chatId": "evil-space",
                    "spaceId": "space-b",
                    "deviceId": "dev-1",
                    "parentChatId": "parent-a",
                    "config": cfg
                }),
            )
            .await;
        assert!(cross_space.is_err(), "expected cross-space createChat to be refused");

        // Null spaceId + arbitrary cwd=/etc refused.
        let etc_cwd = svc
            .handle(
                methods::MUTATE,
                json!({
                    "op": "createChat",
                    "chatId": "evil-cwd",
                    "spaceId": null,
                    "cwd": "/etc",
                    "parentChatId": "parent-a",
                    "config": cfg
                }),
            )
            .await;
        assert!(etc_cwd.is_err(), "expected cwd=/etc createChat to be refused");

        // A project named with a device it isn't on is refused.
        let bad_dev = svc
            .handle(
                methods::MUTATE,
                json!({
                    "op": "createChat",
                    "chatId": "evil-dev",
                    "spaceId": "space-a",
                    "deviceId": "dev-other",
                    "parentChatId": "parent-a",
                    "config": cfg
                }),
            )
            .await;
        assert!(bad_dev.is_err(), "expected a project on another device to be refused");

        // Omitted spaceId defaults to parent's space-a and valid sub-cwd is allowed.
        svc.handle(
            methods::MUTATE,
            json!({
                "op": "createChat",
                "chatId": "good-child",
                "spaceId": null,
                "cwd": ws_a.join("sub").to_str().unwrap(),
                "parentChatId": "parent-a",
                "config": cfg
            }),
        )
        .await
        .unwrap();
        let child = env.rpc.workspace().thread("good-child").unwrap().unwrap();
        assert_eq!(child.space_id.as_deref(), Some("space-a"));
        assert_eq!(child.device_id, "dev-1");
        assert_eq!(
            std::fs::canonicalize(child.cwd.unwrap()).unwrap(),
            std::fs::canonicalize(ws_a.join("sub")).unwrap()
        );
    }

    #[tokio::test]
    async fn readonly_agent_memory_write_and_start_draft_and_stopped_spawn_guards() {
        let env = TestEnv::new().await;
        let ws_dir = env._dir.path().join("ws-guards");
        std::fs::create_dir_all(&ws_dir).unwrap();
        env.rpc
            .workspace()
            .create_space("sp-g", "dev-1", ws_dir.to_str().unwrap(), Some("G".into()), false)
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "ro-chat",
                Some("sp-g"),
                Some("dev-1"),
                None,
                Some(ThreadConfig {
                    harness: HarnessId::ClaudeCode,
                    model: None,
                    reasoning: None,
                    unrecognized_reasoning: None,
                    model_options: Default::default(),
                    sandbox: pacific_proto::SandboxLevel::ReadOnly,
                    unrecognized_sandbox: None,
                    access: pacific_proto::AccessMode::Supervised,
                    plan: false,
                }),
                Some(ws_dir.to_str().unwrap().into()),
                None,
                None,
                ChatMetaOverlay {
                    root_chat_id: Some("ro-chat".into()),
                    depth: Some(0),
                    tree_path: Some("0".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        let ro_caller = pacific_rpc::Caller::Agent { thread: Some("ro-chat".into()),
        };
        pacific_rpc::with_caller(ro_caller, async {
            assert!(
                env.call(
                    methods::MEMORY_UPSERT,
                    json!({ "scope": "thread", "scopeId": "ro-chat", "path": "notes/ok", "content": "ok" }),
                )
                .await
                .is_ok()
            );
            assert!(
                env.call(
                    methods::MEMORY_UPSERT,
                    json!({ "scope": "space", "scopeId": "sp-g", "path": "rules/bad", "content": "inject" }),
                )
                .await
                .is_err()
            );
            assert!(
                env.call(
                    methods::MEMORY_UPSERT,
                    json!({ "scope": "project", "scopeId": "sp-g", "path": "rules/bad2", "content": "inject" }),
                )
                .await
                .is_err()
            );
        })
        .await;

        // START_DRAFT_THREADS deduplicates IDs and skips non-draft already-started chats.
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "draft-c",
                Some("sp-g"),
                Some("dev-1"),
                None,
                None,
                None,
                Some("ro-chat".into()),
                Some(ChildKind::Subagent),
                ChatMetaOverlay {
                    root_chat_id: Some("ro-chat".into()),
                    depth: Some(1),
                    tree_path: Some("1".into()),
                    draft: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        env.rpc
            .workspace()
            .create_thread_hosted_with_meta(
                "live-c",
                Some("sp-g"),
                Some("dev-1"),
                None,
                None,
                None,
                Some("ro-chat".into()),
                Some(ChildKind::Subagent),
                ChatMetaOverlay {
                    root_chat_id: Some("ro-chat".into()),
                    depth: Some(1),
                    tree_path: Some("2".into()),
                    draft: Some(false),
                    ..Default::default()
                },
            )
            .unwrap();
        let res = env
            .call(
                methods::START_DRAFT_THREADS,
                json!({
                    "chatIds": ["draft-c", "draft-c", "live-c"],
                    "prompt": "go"
                }),
            )
            .await
            .unwrap();
        assert_eq!(res["started"], json!(["draft-c"]));
        let live_entries = env
            .rpc
            .doc_host()
            .open("live-c")
            .unwrap()
            .doc()
            .read_entries_shared()
            .unwrap();
        assert!(live_entries.is_empty(), "non-draft chat must not receive prompt");

        // Stopped chat is refused in spawn_child before creating any child chat.
        env.rpc
            .sessions()
            .delegations()
            .stop_parent("ro-chat", Some("start"), crate::delegation::Stopping::Everything);
        let before_count = env.rpc.workspace().read_threads().unwrap().len();
        let host = EngineCodeModeHost::new(
            env.rpc.clone(),
            Some("ro-chat".into()),
            "stop-run".into(),
            pacific_rpc::Caller::Agent { thread: Some("ro-chat".into()),
            },
        );
        let err = host
            .invoke("threads.spawn", json!({ "prompt": "should not spawn" }))
            .await;
        assert!(err.is_err());
        assert_eq!(env.rpc.workspace().read_threads().unwrap().len(), before_count);
    }
}

#[cfg(test)]
impl EngineRpc {
    fn call_meta_policy_set(&self, root_id: &str, policy: DelegationPolicy) {
        self.meta_harness().governance.set_policy(root_id, policy);
    }
}
