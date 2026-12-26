//! Meta-Harness service container, RPC dispatcher, and QuickJS
//! [`EngineCodeModeHost`] wiring Wave 2 engine modules into `EngineCore` / `EngineRpc`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use pacific_codemode::{CodeModeHost, CodeModeRuntime, ExecLimits, ExecRequest, WorkflowCache};
use pacific_doc::SessionMessageEntry;
use pacific_proto::{
    Thread, ThreadConfig, ChildKind, CompletionWake, DelegationMode, DelegationPolicy, DeliveryMode,
    HarnessId, ReadThreadMode, ThreadIsolation,
};
use pacific_rpc::{RpcError, RpcReply, methods, parse_params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::EngineError;
use crate::rpc::EngineRpc;
use crate::search_index::SearchIndex;
use crate::thread_reader::{ReadThreadOptions, ThreadChildSummary, ThreadReadHeader, read_thread_sync};
use crate::tree_governance::{SpawnCheckRequest, TreeGovernance};
use crate::workspace_host::{ChatMetaOverlay, WorkspaceHost};

/// Shared container holding all Wave 2 Meta-Harness engine services.
#[derive(Clone)]
pub struct MetaHarnessServices {
    pub search_index: SearchIndex,
    pub governance: TreeGovernance,
    pub workflow_cache: WorkflowCache,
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
    branch: Option<String>,
    labels: Vec<String>,
    project_name: Option<String>,
    repo_id: Option<String>,
    child_count: usize,
    parent_chat_id: Option<String>,
    root_chat_id: Option<String>,
    depth: u8,
    tree_path: Option<String>,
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
        let workflow_cache = WorkflowCache::open(&store_root.join("codemode-workflows"))
            .map_err(|e| EngineError::Other(format!("open workflow cache: {e}")))?;
        Ok(Self {
            search_index,
            governance,
            workflow_cache,
            indexed_signatures: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Creates isolated in-memory Meta-Harness stores (for fast unit/integration tests).
    pub fn in_memory() -> Result<Self, EngineError> {
        let search_index = SearchIndex::in_memory()
            .map_err(|e| EngineError::Other(format!("in-memory search index: {e}")))?;
        let governance = TreeGovernance::in_memory();
        let workflow_cache = WorkflowCache::in_memory();
        Ok(Self {
            search_index,
            governance,
            workflow_cache,
            indexed_signatures: Arc::new(Mutex::new(HashMap::new())),
        })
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

/// Returns `true` for all 35 Meta-Harness RPC methods handled by `meta_harness_rpc`.
pub fn is_meta_harness_method(method: &str) -> bool {
    matches!(
        method,
        methods::SEARCH_THREADS
            | methods::DISCOVER_SPACES
            | methods::READ_THREAD_VIEW
            | methods::TREE_POLICY_GET
            | methods::TREE_POLICY_SET
            | methods::STOP_TREE_CASCADE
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
                branch: chat.branch.clone(),
                labels: chat.labels.clone(),
                project_name: project_name.map(str::to_owned),
                repo_id: repo_id.map(str::to_owned),
                child_count,
                parent_chat_id: chat.parent_thread_id.clone(),
                root_chat_id: chat.root_chat_id.clone(),
                depth: chat.depth,
                tree_path: chat.tree_path.clone(),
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
                &pacific_doc::join_continuation_entries(entries),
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
                    // An agent finds threads in every project, not only its own.
                    let known: HashSet<&str> = chats.iter().map(|c| c.id.as_str()).collect();
                    // The asking thread holds the words just searched for, so it always matched
                    // best. It stays in listings by filter, and when searched for by its id.
                    let hide_self = crate::search_index::ThreadQuery::parse(&query).has_text()
                        && !query.contains(agent_chat);
                    mh.search_index.search_threads_where(&query, p.include_archived, requested_limit, &|id| {
                        !(hide_self && id == agent_chat) && known.contains(id)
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
        let chat = self
            .workspace()
            .thread(&p.chat_id)
            .map_err(|e| RpcError::Failed(e.to_string()))?;
        if caller_agent.is_some() && chat.is_none() {
            return Err(RpcError::Failed(format!("target chat '{}' not found", p.chat_id)));
        }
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

        let all_chats = self.workspace().read_threads().unwrap_or_default();
        let children_summary: Vec<ThreadChildSummary> = all_chats
            .iter()
            .filter(|c| c.parent_thread_id.as_deref() == Some(p.chat_id.as_str()))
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
            &options,
        ))
    }

}

// -----------------------------------------------------------------------------
// EngineCodeModeHost — bridges QuickJS `pacific.*` SDK to EngineRpc & services
// -----------------------------------------------------------------------------

/// [`CodeModeHost`] implementation backed directly by [`EngineRpc`] and [`MetaHarnessServices`].
pub struct EngineCodeModeHost {
    rpc: EngineRpc,
    caller_chat_id: Option<String>,
    caller: pacific_rpc::Caller,
}

impl EngineCodeModeHost {
    pub fn new(
        rpc: EngineRpc,
        caller_chat_id: Option<String>,
            caller: pacific_rpc::Caller,
    ) -> Self {
        Self {
            rpc,
            caller_chat_id,
            caller,
        }
    }

    fn caller_chat(&self) -> Option<Thread> {
        let cid = self.caller_chat_id.as_deref()?;
        self.rpc.workspace().thread(cid).ok().flatten()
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

        let of_space = parent.is_coordinator();
        let device = spec.get("deviceId").or_else(|| spec.get("device")).and_then(Value::as_str);
        let project = spec.get("spaceId").or_else(|| spec.get("project")).and_then(Value::as_str);
        let cloud_alias = device.is_some_and(|id| id.eq_ignore_ascii_case("cloud"));
        let (project, device, cwd) = if project.is_some() || (device.is_some() && !cloud_alias) {
            self.rpc.spawn_target(&parent, project, device.filter(|_| !cloud_alias))
                .map_err(|e| e.to_string())?
        } else {
            (parent.space_id.clone(), parent.device_id.clone(), parent.cwd.clone())
        };
        let cloud = cloud_alias || pacific_proto::is_cloud_device(&device, "")
            || isolation == Some(ThreadIsolation::Cloud)
            || spec.get("cloud").and_then(Value::as_bool) == Some(true);
        let isolation = if cloud { Some(ThreadIsolation::Cloud) } else { isolation };
        let meta = ChatMetaOverlay {
            root_chat_id: (!of_space).then(|| grant.root_chat_id.clone()),
            depth: (!of_space).then_some(grant.child_depth),
            tree_path: (!of_space).then(|| tree_path.clone()),
            isolation,
            stacked_on,
            labels: None,
        };
        let child_kind = (!of_space).then_some(ChildKind::Subagent);
        let host = if cloud {
            Some(self.rpc.cloud_chat_host(
                &child_id, project.as_deref(), Some(&parent), of_space, child_kind,
                None, config.as_ref(), None, &meta,
            ).await.map_err(|e| e.to_string())?)
        } else {
            None
        };
        let target_device_id = host.as_ref().map_or_else(|| device.clone(), |h| h.device_id.clone());
        if !host.as_ref().is_some_and(|h| h.row_written) {
            self.rpc.workspace().create_thread_inner(
                &child_id,
                project.as_deref(),
                Some(&device),
                host.as_ref().map(|h| h.device_id.as_str()),
                config,
                host.as_ref().map_or(cwd, |h| h.cwd.clone()),
                (!of_space).then(|| parent.id.clone()),
                child_kind,
                pacific_proto::Coordination {
                    coordinator_id: of_space.then(|| parent.id.clone()),
                    ..Default::default()
                },
                meta,
            ).map_err(|e| e.to_string())?;
        }
        if let Some(ref t) = title
            && let Err(err) = self.rpc.workspace().rename_thread(&child_id, t)
        {
            tracing::warn!(child = %child_id, error = %err, "failed to rename spawned child chat");
        }

        if let Err(err) = self.rpc.doc_host().give_worktree_if_isolated(&child_id).await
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

        let message_id = {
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
        };

        let task = match self.rpc.sessions().delegations().register_nested(
            crate::delegation::NewTask {
                parent_thread_id: parent.id.clone(),
                parent_turn_id,
                child_thread_id: child_id.clone(),
                target_device_id,
                message_id,
                harness,
                model,
                title: title.unwrap_or_else(|| "Subagent".to_owned()),
                mode: DelegationMode::Async,
                completion_wake: wake,
                baseline,
                of_space,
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


        Ok(json!({
            "id": child_id,
            "chatId": child_id,
            "taskId": task.task_id,
            "rootChatId": grant.root_chat_id,
            "depth": grant.child_depth,
            "treePath": tree_path,
        }))
    }

    async fn invoke_inner(&self, op: &str, mut args: Value) -> Result<Value, String> {
        let mh = self.rpc.meta_harness();
        let caller = self.caller_chat();

        match op {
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
                let by_agent = matches!(self.caller, pacific_rpc::Caller::Agent { .. });
                let sessions = self
                    .rpc
                    .workspace()
                    .merged_sessions(&self.rpc.sessions().watch_sessions());
                let mut items = Vec::with_capacity(ids.len());
                for id in ids {
                    let chat = self.rpc.workspace().thread(&id).ok().flatten();
                    if by_agent && chat.is_none() {
                        return Err(format!("target chat '{id}' not found"));
                    }
                    let status = sessions
                        .iter()
                        .find(|s| s.thread_id == id)
                        .map(|s| format!("{:?}", s.status).to_ascii_lowercase())
                        .unwrap_or_else(|| "idle".to_owned());
                    items.push(json!({
                        "chatId": id,
                        "status": status,
                        "title": chat.and_then(|c| c.title),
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
                Ok(json!({ "ok": true, "targetChatId": target_id, "delivery": delivery }))
            }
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
        }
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
            const [spaces, found] = await Promise.all([
                pacific.spaces.discover({ query: "Demo" }),
                pacific.threads.find({ q: "Coordinator" })
            ]);
            const stepVal = await pacific.workflow.step("compute-summary", { tag: "v1" }, async (inp) => {
                return { tag: inp.tag, count: (spaces.spaces || []).length };
            });
            return {
                spaceCount: (spaces.spaces || []).length,
                foundCount: (found.hits || []).length,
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
        assert!(first["value"]["foundCount"].as_u64().unwrap() >= 1);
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
    async fn agents_read_threads_in_other_projects_but_do_not_run_them() {
        let env = TestEnv::new().await;
        let ws = env.rpc.workspace();
        for (space, id, title) in [("sp-1", "asker", "Shop work"), ("sp-2", "elsewhere", "Rotate the signing key")] {
            ws.create_space(space, "dev-1", &format!("/tmp/{space}"), Some(space.into()), false).unwrap();
            env.call(methods::MUTATE, json!({ "op": "createChat", "chatId": id, "spaceId": space, "deviceId": "dev-1" }))
                .await
                .unwrap();
            ws.rename_thread(id, title).unwrap();
        }
        env.call(
            methods::MUTATE,
            json!({ "op": "createChat", "chatId": "their-child", "spaceId": "sp-2", "deviceId": "dev-1", "parentChatId": "elsewhere" }),
        )
        .await
        .unwrap();
        let asker = || pacific_rpc::Caller::Agent { thread: Some("asker".into()) };
        pacific_rpc::with_caller(asker(), async {
            let found = env.call(methods::SEARCH_THREADS, json!({ "query": "signing key" })).await.unwrap();
            assert_eq!(found["hits"][0]["chatId"], "elsewhere", "{found}");
            let read = env.call(methods::READ_THREAD_VIEW, json!({ "chatId": "elsewhere" })).await.unwrap();
            assert_eq!(read["title"], "Rotate the signing key");
            assert_eq!(read["childrenSummary"][0]["chatId"], "their-child", "{read}");
            assert!(env.call(methods::READ_THREAD_VIEW, json!({ "chatId": "nobody" })).await.is_err());
            assert!(env.call(methods::STOP_TREE_CASCADE, json!({ "targetChatId": "elsewhere" })).await.is_err());
        })
        .await;
        let host = EngineCodeModeHost::new(env.rpc.clone(), Some("asker".into()), asker());
        assert_eq!(host.invoke("threads.get", json!({ "id": "elsewhere" })).await.unwrap()["id"], "elsewhere");
        let collected = host.invoke("threads.collect", json!({ "ids": ["elsewhere"] })).await.unwrap();
        assert_eq!(collected["threads"][0]["title"], "Rotate the signing key");
        assert!(host.invoke("threads.collect", json!({ "ids": ["nobody"] })).await.is_err());
    }

    #[tokio::test]
    async fn every_meta_harness_rpc_dispatches() {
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

        // 6: Stop tree cascade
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

        // 7: Codemode exec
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
            pacific_rpc::Caller::Agent { thread: Some("sib-a".into()),
            },
        );
        let msg_err = host
            .invoke("threads.send", json!({ "id": "sib-b", "text": "psst", "peer": true }))
            .await;
        assert!(msg_err.is_err());
    }

    #[tokio::test]
    async fn agent_tool_call_refuses_privileged_methods() {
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

        // The SDK's `id` shorthand must not collide with the RPC params' serde aliases.
        host.invoke("threads.read", json!({ "id": "root-a", "mode": "compact" })).await.unwrap();

        // 2. mcp.search / mcp.schema / mcp.call refused for Supervised agent
        for op in ["mcp.search", "mcp.schema", "mcp.call"] {
            let err = host.invoke(op, json!({ "server": "s", "tool": "t" })).await;
            assert!(err.is_err(), "expected {op} to be refused for Supervised agent");
        }
    }

    #[tokio::test]
    async fn cloud_and_local_spawn_preserve_space_membership() {
        let env = TestEnv::new().await;
        let ws = env.rpc.workspace();
        ws.create_coordinated_thread(
            "space", None, Some("dev-1"), None, None, Some("~".into()), None, None,
            pacific_proto::Coordination {
                role: Some(pacific_proto::ThreadRole::Coordinator),
                ..Default::default()
            },
        ).unwrap();
        let host = EngineCodeModeHost::new(
            env.rpc.clone(), Some("space".into()),
            pacific_rpc::Caller::Agent { thread: Some("space".into()) },
        );
        host.invoke("threads.spawn", json!({"prompt":"work"})).await.unwrap();
        let tasks = env.rpc.sessions().delegations().of_parent("space");
        assert_eq!(tasks.len(), 1);
        assert!(tasks[0].of_space);
        let member = ws.thread(&tasks[0].child_thread_id).unwrap().unwrap();
        assert_eq!(member.coordinator_id.as_deref(), Some("space"));
        assert_eq!(member.parent_thread_id, None);
        assert_eq!(member.depth, 0);
        let err = host.invoke("threads.spawn", json!({"prompt":"work", "device":"cloud"})).await.unwrap_err();
        assert!(err.contains("Cloud"), "{err}");
        assert_eq!(env.rpc.sessions().delegations().of_parent("space").len(), 1);
    }

    #[tokio::test]
    async fn cloud_spawn_never_falls_back_to_a_shared_or_local_thread() {
        let env = TestEnv::new().await;
        let ws = env.rpc.workspace();
        for (parent, device, isolation) in [("runner", "cloud-runner", "shared"), ("local", "dev-1", "cloud")] {
            ws.create_thread_hosted(parent, None, None, Some(device), None, Some("~".into()), None, None).unwrap();
            let host = EngineCodeModeHost::new(
                env.rpc.clone(), Some(parent.into()),
                pacific_rpc::Caller::Agent { thread: Some(parent.into()) },
            );
            let error = host.invoke("threads.spawn", json!({"prompt":"work", "isolation": isolation})).await.unwrap_err();
            assert!(error.contains("Cloud"), "{error}");
            assert!(env.rpc.sessions().delegations().of_parent(parent).is_empty());
            assert!(!ws.read_threads().unwrap().iter().any(|t| t.parent_thread_id.as_deref() == Some(parent)));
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
            pacific_rpc::Caller::Agent { thread: Some("boss".into()) },
        );
        let spawn = |isolation: &str| {
            host.invoke("threads.spawn", json!({ "prompt": "work", "isolation": isolation }))
        };
        let (a, b) = tokio::join!(spawn("worktree"), spawn("worktree"));
        // Through a real script too: it runs on a thread that can't start `git` itself.
        let scripted = CodeModeRuntime::in_memory()
            .execute(
                Arc::new(EngineCodeModeHost::new(
                    env.rpc.clone(),
                    Some("boss".into()),
                    pacific_rpc::Caller::Agent { thread: Some("boss".into()) },
                )),
                ExecRequest::new("return await pacific.threads.spawn({ prompt: 'work', isolation: 'worktree' })"),
            )
            .await
            .unwrap()
            .value;
        let same = spawn("shared").await.unwrap();
        let cwd = |made: &Value| ws.thread(made["chatId"].as_str().unwrap()).unwrap().unwrap().cwd.unwrap();
        let (a, b) = (cwd(&a.unwrap()), cwd(&b.unwrap()));
        assert_ne!(a, b);
        assert_eq!(cwd(&same), shared);
        for folder in [a, b, cwd(&scripted)] {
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
    async fn a_stopped_thread_starts_no_more_children() {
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

        // Stopped chat is refused in spawn_child before creating any child chat.
        env.rpc
            .sessions()
            .delegations()
            .stop_parent("ro-chat", Some("start"), crate::delegation::Stopping::Everything);
        let before_count = env.rpc.workspace().read_threads().unwrap().len();
        let host = EngineCodeModeHost::new(
            env.rpc.clone(),
            Some("ro-chat".into()),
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
