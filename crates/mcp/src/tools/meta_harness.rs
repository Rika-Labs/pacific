use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use pacific_doc::TranscriptWindow;
use pacific_proto::{DelegationPolicy, Session, Space, Thread};
use pacific_rpc::{RpcError, methods};

use super::{ToolDef, Tools};
use crate::transcript::{RenderOptions, RenderedMessage, render_entries};

pub(super) const DISCOVER_SPACES: &str = "discover_spaces";
pub(super) const FIND_THREADS: &str = "find_threads";
pub(super) const PACIFIC_EXEC: &str = "pacific_exec";
pub(super) const STOP_TREE: &str = "stop_tree";

pub(super) const NAMES: &[&str] = &[
    DISCOVER_SPACES,
    FIND_THREADS,
    STOP_TREE,
];

/// Compact TypeScript declarations for the sandboxed `pacific` QuickJS Code Mode SDK.
pub(crate) const CODEMODE_SDK_TYPES: &str = r#"declare const pacific: {
  spaces: {
    discover(args?: { query?: string; device?: string; includeWorktrees?: boolean }): Promise<{ spaces: Array<{ id: string; name: string; path: string; deviceId: string; activeThreadCount: number; totalThreadCount: number }> }>;
  };
  threads: {
    find(args?: { query?: string; file?: string; tree?: string; status?: string; limit?: number }): Promise<{ hits: Array<{ chatId: string; threadId?: string; title?: string; status: string; labels: string[]; depth: number; matchSnippet?: string; missingWords?: string[] }> }>;
    get(id: string | { id: string }): Promise<any>;
    read(id: string | { id: string; [k: string]: any }, opts?: { mode?: "compact" | "slice" | "search" | "extract"; question?: string; pattern?: string; start?: number; limit?: number }): Promise<any>;
    spawn(spec: { prompt: string; title?: string; harness?: string; model?: string; isolation?: "shared" | "worktree" | "cloud"; stackedOn?: string; wake?: "each" | "any" | "all" | "tree" }): Promise<any>;
    spawnMany(specs: any[] | { specs: any[]; maxConcurrency?: number }, opts?: any): Promise<any>;
    collect(ids?: string[] | string | { ids?: string[]; timeoutMs?: number; waitAny?: boolean }, opts?: any): Promise<any>;
    send(id: string | { id: string; text: string; [k: string]: any }, text?: string, opts?: { delivery?: "steer" | "followup" | "inject"; noReply?: boolean; peer?: boolean }): Promise<any>;
  };
  mcp: {
    servers(args?: any): Promise<any>;
    search(query: string | { query: string; [k: string]: any }, opts?: { server?: string; limit?: number }): Promise<any>;
    schema(server: string | { server: string; tool: string }, tool?: string): Promise<any>;
    call(server: string | { server: string; tool: string; args?: any }, tool?: string, args?: any): Promise<any>;
  };
  tool: {
    call(name: string | { name: string; args?: any }, args?: any): Promise<any>;
  };
  workflow: {
    step<T>(key: string, input: any, fn: (input: any) => Promise<T> | T): Promise<T>;
  };
};
// Tools also work under their CLI names and arguments: pacific.find_threads({ query }), pacific.read_thread({ thread, question }), pacific.create_thread({ prompt }).
declare const tools: typeof pacific;
declare const console: { log(...a: any[]): void; warn(...a: any[]): void; error(...a: any[]): void; };
"#;

pub(super) fn pacific_exec_def() -> ToolDef {
    ToolDef {
        name: PACIFIC_EXEC,
        description: "Run a script that calls many Pacific tools and returns only what you need: reading several threads, filtering a long list, starting a batch. Every tool is a method: `await pacific.find_threads({ query })`. For one or two calls, call the tools directly.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "code": { "type": "string" },
                "run_id": { "type": "string" },
                "resume_from_run_id": { "type": "string" },
                "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 600 },
                "sdk_types": { "type": "boolean" }
            }
        }),
    }
}

pub(super) fn catalog() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: DISCOVER_SPACES,
            description: "Discover workspaces/repos across devices with git info, worktrees, and thread counts.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "device": { "type": "string" },
                    "include_worktrees": { "type": "boolean" },
                    "has_active_threads": { "type": "boolean" }
                }
            }),
        },
        ToolDef {
            name: FIND_THREADS,
            description: "Find threads by the words in them, or list them by filter. Threads with every word come first, then ones with most of them (`missingWords`). To learn what a thread says, follow with read_thread and a `question`.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "include_archived": { "type": "boolean" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                }
            }),
        },
        ToolDef {
            name: STOP_TREE,
            description: "Cascade-stop a thread and its descendants.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "thread": { "type": "string" },
                    "reason": { "type": "string" }
                }
            }),
        },
    ]
}

#[derive(Debug, Deserialize, Default)]
struct DiscoverSpacesArgs {
    query: Option<String>,
    device: Option<String>,
    include_worktrees: Option<bool>,
    has_active_threads: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
struct FindThreadsArgs {
    query: Option<String>,
    #[serde(default)]
    include_archived: bool,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, Default)]
struct PacificExecArgs {
    code: Option<String>,
    run_id: Option<String>,
    resume_from_run_id: Option<String>,
    timeout_secs: Option<u64>,
    #[serde(default)]
    sdk_types: bool,
}

fn given(text: Option<&str>) -> bool {
    text.is_some_and(|t| !t.trim().is_empty())
}

pub(super) struct ReadViewParams<'a> {
    pub chat_key: &'a str,
    pub mode: Option<&'a str>,
    pub question: Option<&'a str>,
    pub start: Option<usize>,
    pub limit: Option<usize>,
    pub offset: usize,
    pub role_glob: Option<&'a str>,
    pub pattern: Option<&'a str>,
    pub max_chars_per_message: Option<usize>,
    pub include_reasoning: bool,
    pub include_tools: bool,
}

impl Tools {
    /// Fetches tree delegation policy via `TREE_POLICY_GET`, falling back gracefully
    /// to [`DelegationPolicy::default`] when talking to an older engine or stub service.
    pub(super) async fn tree_policy(&self, root_chat_id: Option<&str>) -> DelegationPolicy {
        let params = match root_chat_id {
            Some(root) => json!({ "rootChatId": root }),
            None => json!({}),
        };
        match self.pacific.call_rpc(methods::TREE_POLICY_GET, params).await {
            Ok(value) => {
                let unwrapped = value.get("policy").cloned().unwrap_or(value);
                serde_json::from_value::<DelegationPolicy>(unwrapped)
                    .map(DelegationPolicy::validated)
                    .unwrap_or_default()
            }
            Err(_) => DelegationPolicy::default(),
        }
    }

    pub(super) async fn pacific_exec(&self, raw: Value) -> Result<Value, String> {
        let args: PacificExecArgs =
            serde_json::from_value(if raw.is_null() { json!({}) } else { raw })
                .map_err(|e| format!("invalid arguments: {e}"))?;
        if args.sdk_types {
            return Ok(json!({ "sdkTypes": CODEMODE_SDK_TYPES }));
        }
        let code = args
            .code
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .ok_or_else(|| "pacific_exec requires `code` (or pass `sdk_types: true`)".to_owned())?;
        let mut params = json!({
            "code": code,
            "chatId": self.pacific.origin().thread_id,
        });
        if let Some(run_id) = args.run_id {
            params["runId"] = json!(run_id);
        }
        if let Some(resume) = args.resume_from_run_id {
            params["resumeFromRunId"] = json!(resume);
        }
        if let Some(timeout) = args.timeout_secs {
            params["timeoutMs"] = json!(timeout.clamp(1, 600).saturating_mul(1000));
        }
        match self.pacific.call_rpc(methods::CODEMODE_EXEC, params).await {
            Ok(value) => Ok(value),
            Err(RpcError::UnknownMethod(_)) => Err(
                "This Pacific engine does not yet expose CodemodeExec (pacific_exec).".to_owned(),
            ),
            Err(err) => Err(format!("{err}")),
        }
    }

    pub(super) async fn read_thread_view(&self, req: ReadViewParams<'_>) -> anyhow::Result<Value> {
        let thread = self.pacific.resolve_thread(req.chat_key).await?;
        let limit = req.limit.unwrap_or(40).clamp(1, 500);
        let has_view_opts = req.mode.is_some()
            || req.question.is_some()
            || req.start.is_some()
            || req.role_glob.is_some()
            || req.pattern.is_some()
            || req.max_chars_per_message.is_some();

        if has_view_opts {
            let mode = req.mode.unwrap_or(if given(req.question) {
                "extract"
            } else if given(req.pattern) {
                "search"
            } else if req.start.is_some() || req.role_glob.is_some() {
                "slice"
            } else {
                "compact"
            });
            let rpc_params = json!({
                "chatId": thread.id,
                "mode": mode,
                "question": req.question,
                "start": req.start,
                "limit": limit,
                "offset": req.offset,
                "roleGlob": req.role_glob,
                "pattern": req.pattern,
                "maxCharsPerMessage": req.max_chars_per_message,
                "includeReasoning": req.include_reasoning,
                "includeTools": req.include_tools,
            });
            match self
                .pacific
                .call_rpc(methods::READ_THREAD_VIEW, rpc_params)
                .await
            {
                Ok(value) => return Ok(value),
                Err(RpcError::UnknownMethod(_)) => {}
                Err(err) => anyhow::bail!("{err}"),
            }

            // Graceful local fallback over window_of.
            let fetch_window = match mode {
                "search" | "extract" | "slice" => TranscriptWindow {
                    limit: 500,
                    offset: 0,
                    after: None,
                },
                _ => TranscriptWindow {
                    limit,
                    offset: req.offset,
                    after: None,
                },
            };
            let view = self.pacific.window_of(&thread, fetch_window).await?;
            let rendered = render_entries(
                &view.entries,
                RenderOptions {
                    include_reasoning: req.include_reasoning,
                    include_tools: req.include_tools,
                },
            );
            return Ok(apply_local_read_view(&thread, &rendered, &view.info, req, mode, limit));
        }

        let view = self
            .pacific
            .window_of(
                &thread,
                TranscriptWindow {
                    limit,
                    offset: req.offset,
                    after: None,
                },
            )
            .await?;
        let rendered = render_entries(
            &view.entries,
            RenderOptions {
                include_reasoning: req.include_reasoning,
                include_tools: req.include_tools,
            },
        );
        let total = view.info.total;
        let start = view.info.start;
        Ok(json!({
            "threadId": thread.id,
            "title": thread.title,
            "total": total,
            "returned": rendered.len(),
            "olderRemaining": start,
            "newerSkipped": total - start - view.entries.len(),
            "pendingInput": view.info.pending_input,
            "messages": rendered,
        }))
    }

    pub(super) async fn meta_harness(&self, name: &str, args: Value) -> Result<Value, String> {
        let payload = if args.is_null() { json!({}) } else { args };
        let origin_chat = self.pacific.origin().thread_id.as_deref();
        let with_origin_chat_id = |mut v: Value| {
            if let Some(obj) = v.as_object_mut()
                && !obj.contains_key("chatId")
                && let Some(origin) = origin_chat
            {
                obj.insert("chatId".into(), json!(origin));
            }
            v
        };

        match name {
            DISCOVER_SPACES => self.discover_spaces(payload).await,
            FIND_THREADS => self.find_threads(payload).await,
            STOP_TREE => {
                let mut params = with_origin_chat_id(snake_to_camel(payload));
                if let Some(obj) = params.as_object_mut()
                    && let Some(chat) = obj
                        .remove("thread")
                        .or_else(|| obj.remove("chat"))
                        .and_then(|v| v.as_str().map(str::to_owned))
                    && !chat.trim().is_empty()
                {
                    let resolved = self.resolve_chat_id_or_raw(chat).await;
                    obj.entry("targetChatId")
                        .or_insert_with(|| json!(resolved));
                    if origin_chat.is_none() && !obj.contains_key("chatId") {
                        obj.insert("chatId".into(), json!(resolved));
                    }
                }
                self.call_meta_rpc(methods::STOP_TREE_CASCADE, params).await
            }
            other => Err(format!("unknown meta-harness tool: {other}")),
        }
    }

    async fn resolve_chat_id_or_raw(&self, raw: String) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return raw;
        }
        self.pacific
            .resolve_thread(trimmed)
            .await
            .map(|thread| thread.id)
            .unwrap_or(raw)
    }

    async fn call_meta_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        match self.pacific.call_rpc(method, params).await {
            Ok(value) => Ok(value),
            Err(RpcError::UnknownMethod(_)) => {
                Err(format!("This Pacific engine does not yet support {method}."))
            }
            Err(err) => Err(format!("{err}")),
        }
    }

    async fn discover_spaces(&self, raw: Value) -> Result<Value, String> {
        let args: DiscoverSpacesArgs =
            serde_json::from_value(raw).map_err(|e| format!("invalid arguments: {e}"))?;
        let mut rpc_params = serde_json::Map::new();
        if let Some(ref query) = args.query {
            rpc_params.insert("query".into(), json!(query));
        }
        if let Some(ref device) = args.device {
            rpc_params.insert("device".into(), json!(device));
        }
        if let Some(include_worktrees) = args.include_worktrees {
            rpc_params.insert("includeWorktrees".into(), json!(include_worktrees));
        }
        if let Some(has_active_threads) = args.has_active_threads {
            rpc_params.insert("hasActiveThreads".into(), json!(has_active_threads));
        }
        match self
            .pacific
            .call_rpc(methods::DISCOVER_SPACES, Value::Object(rpc_params))
            .await
        {
            Ok(value) => return Ok(value),
            Err(RpcError::UnknownMethod(_)) => {}
            Err(err) => return Err(format!("{err}")),
        }

        let include_worktrees = args.include_worktrees.unwrap_or(true);

        // Graceful fallback to spaces()/devices()/threads()/sessions().
        let (spaces, devices, threads, sessions) = tokio::try_join!(
            self.pacific.spaces(),
            self.pacific.devices(),
            self.pacific.threads(),
            self.pacific.sessions(),
        )
        .map_err(|e| format!("{e:#}"))?;

        let device_filter = match args.device.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
            Some(key) => Some(
                self.pacific
                    .resolve_device_id(Some(key))
                    .await
                    .map_err(|e| format!("{e:#}"))?,
            ),
            None => None,
        };
        let device_names: HashMap<&str, &str> = devices
            .iter()
            .map(|d| (d.id.as_str(), d.name.as_str()))
            .collect();
        let now = Utc::now();
        let q = args
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let mut items = Vec::new();
        for space in &spaces {
            if let Some(ref dev) = device_filter
                && space.device_id != *dev
            {
                continue;
            }
            let name = space.display_name();
            if let Some(ref needle) = q {
                let hay = format!(
                    "{} {} {} {}",
                    space.id,
                    name,
                    space.path,
                    space.github_repo.as_deref().unwrap_or("")
                )
                .to_ascii_lowercase();
                if !hay.contains(needle) {
                    continue;
                }
            }
            let space_threads: Vec<&Thread> = threads
                .iter()
                .filter(|c| c.space_id.as_deref() == Some(space.id.as_str()))
                .collect();
            let mut active = 0usize;
            let mut waiting = 0usize;
            let mut last_activity: Option<DateTime<Utc>> = None;
            let mut worktrees = HashSet::new();
            for thread in &space_threads {
                let sess = sessions
                    .iter()
                    .find(|s| s.thread_id == thread.id && s.device_id == thread.device_id)
                    .or_else(|| sessions.iter().find(|s| s.thread_id == thread.id));
                let status = pacific_proto::view::display_status(thread, sess, now);
                if status == pacific_proto::ThreadIndicator::Working {
                    active += 1;
                } else if matches!(
                    status,
                    pacific_proto::ThreadIndicator::Waiting
                        | pacific_proto::ThreadIndicator::AwaitingInput
                ) {
                    waiting += 1;
                }
                let at = thread.last_message_at.unwrap_or(thread.created_at);
                if last_activity.is_none_or(|prev| at > prev) {
                    last_activity = Some(at);
                }
                if include_worktrees
                    && let Some(ref cwd) = thread.cwd
                    && cwd != &space.path
                {
                    worktrees.insert(cwd.clone());
                }
            }
            match args.has_active_threads {
                Some(true) if active == 0 && waiting == 0 => continue,
                Some(false) if active > 0 || waiting > 0 => continue,
                _ => {}
            }
            let mut worktree_list: Vec<String> = worktrees.into_iter().collect();
            worktree_list.sort();
            items.push(json!({
                "id": space.id,
                "name": name,
                "path": space.path,
                "deviceId": space.device_id,
                "deviceName": device_names.get(space.device_id.as_str()).copied(),
                "gitDetected": space.git_detected,
                "repositoryId": space.repository_id,
                "githubRepo": space.github_repo,
                "worktrees": worktree_list,
                "activeThreadCount": active,
                "waitingThreadCount": waiting,
                "totalThreadCount": space_threads.len(),
                "lastActivityAt": last_activity,
            }));
        }
        Ok(json!({ "spaces": items }))
    }

    async fn find_threads(&self, raw: Value) -> Result<Value, String> {
        let args: FindThreadsArgs =
            serde_json::from_value(raw).map_err(|e| format!("invalid arguments: {e}"))?;
        let limit = args.limit.unwrap_or(25).clamp(1, 200);
        let rpc_params = json!({
            "q": args.query.as_deref().unwrap_or(""),
            "includeArchived": args.include_archived,
            "limit": limit,
        });
        match self
            .pacific
            .call_rpc(methods::SEARCH_THREADS, rpc_params)
            .await
        {
            Ok(value) => return Ok(value),
            Err(RpcError::UnknownMethod(_)) => {}
            Err(err) => return Err(format!("{err}")),
        }

        // Graceful client-side DSL fallback over threads().
        let (threads, spaces, sessions) = tokio::try_join!(
            self.pacific.threads(),
            self.pacific.spaces(),
            self.pacific.sessions(),
        )
        .map_err(|e| format!("{e:#}"))?;
        let query = parse_thread_dsl(args.query.as_deref().unwrap_or(""));
        let now = Utc::now();
        let space_map: HashMap<&str, &Space> =
            spaces.iter().map(|s| (s.id.as_str(), s)).collect();
        let mut child_counts: HashMap<&str, usize> = HashMap::new();
        for c in &threads {
            if let Some(ref p) = c.parent_thread_id {
                *child_counts.entry(p.as_str()).or_insert(0) += 1;
            }
        }

        let mut hits: Vec<(f64, Option<DateTime<Utc>>, Value)> = Vec::new();
        for chat in &threads {
            if chat.archived && !args.include_archived && query.archived != Some(true) {
                continue;
            }
            if let Some(want_arch) = query.archived
                && chat.archived != want_arch
            {
                continue;
            }
            let sess: Option<&Session> = sessions
                .iter()
                .find(|s| s.thread_id == chat.id && s.device_id == chat.device_id)
                .or_else(|| sessions.iter().find(|s| s.thread_id == chat.id));
            let status = pacific_proto::view::display_status(chat, sess, now);
            let status_str = serde_json::to_value(status)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "idle".to_owned());
            if let Some(ref want_status) = query.status
                && !status_str.eq_ignore_ascii_case(want_status)
            {
                continue;
            }
            if let Some(ref parent_q) = query.parent {
                let matches_parent = chat
                    .parent_thread_id
                    .as_deref()
                    .is_some_and(|p| p == parent_q.as_str() || p.starts_with(parent_q.as_str()))
                    || chat.is_thread_of(parent_q);
                if !matches_parent {
                    continue;
                }
            }
            if let Some(ref device_q) = query.device {
                if !chat.device_id.eq_ignore_ascii_case(device_q) {
                    continue;
                }
            }
            if let Some(ref project_q) = query.project {
                let space_match = chat
                    .space_id
                    .as_deref()
                    .and_then(|id| space_map.get(id))
                    .is_some_and(|s| {
                        s.id.eq_ignore_ascii_case(project_q)
                            || s.display_name().eq_ignore_ascii_case(project_q)
                            || s.path.eq_ignore_ascii_case(project_q)
                    });
                if !space_match {
                    continue;
                }
            }
            if let Some(ref tree_id) = query.tree {
                let root = chat.root_chat_id.as_deref().unwrap_or(chat.id.as_str());
                let matches_tree = root.starts_with(tree_id.as_str())
                    || chat.id.starts_with(tree_id.as_str())
                    || chat
                        .parent_thread_id
                        .as_deref()
                        .is_some_and(|p| p.starts_with(tree_id.as_str()));
                if !matches_tree {
                    continue;
                }
            }
            if let Some(ref harness_q) = query.harness {
                let h = chat
                    .config
                    .as_ref()
                    .map(|c| serde_json::to_value(c.harness).ok())
                    .flatten()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                if !h.eq_ignore_ascii_case(harness_q) {
                    continue;
                }
            }
            if let Some(ref label_q) = query.label
                && !chat.labels.iter().any(|l| l.eq_ignore_ascii_case(label_q))
            {
                continue;
            }
            if let Some(depth_q) = query.depth {
                let eff_depth = effective_depth(chat, &threads);
                if eff_depth != depth_q {
                    continue;
                }
            }
            let at = chat.last_message_at.unwrap_or(chat.created_at);
            if let Some(after) = query.after
                && at < after
            {
                continue;
            }
            let mut matched_files = Vec::new();
            if let Some(ref file_q) = query.file {
                let cwd = chat.cwd.as_deref().unwrap_or("");
                let preview = chat.last_message_preview.as_deref().unwrap_or("");
                let branch = chat.branch.as_deref().unwrap_or("");
                let hay = format!("{cwd} {preview} {branch}").to_ascii_lowercase();
                if !hay.contains(&file_q.to_ascii_lowercase()) {
                    continue;
                }
                matched_files.push(file_q.clone());
            }

            let project_name = chat
                .space_id
                .as_deref()
                .and_then(|id| space_map.get(id))
                .map(|s| s.display_name());
            let mut score = 1.0_f64;
            if !query.terms.is_empty() {
                let title = chat.title.as_deref().unwrap_or("").to_ascii_lowercase();
                let preview = chat
                    .last_message_preview
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let branch = chat.branch.as_deref().unwrap_or("").to_ascii_lowercase();
                let labels_str = chat.labels.join(" ").to_ascii_lowercase();
                let id_low = chat.id.to_ascii_lowercase();
                let mut all_matched = true;
                for term in &query.terms {
                    let t = term.to_ascii_lowercase();
                    if title.contains(&t) {
                        score += 3.0;
                    } else if preview.contains(&t) || branch.contains(&t) || labels_str.contains(&t) || id_low.contains(&t) {
                        score += 1.0;
                    } else {
                        all_matched = false;
                        break;
                    }
                }
                if !all_matched {
                    continue;
                }
            }

            hits.push((
                score,
                Some(at),
                json!({
                    "threadId": chat.id,
                    "chatId": chat.id,
                    "title": chat.title,
                    "deviceId": chat.device_id,
                    "spaceId": chat.space_id,
                    "projectName": project_name,
                    "status": status,
                    "statusStale": sess.is_some_and(|s| pacific_proto::view::session_stale(s, now)),
                    "sessionStatus": sess.map(|s| s.status),
                    "terminalActivity": sess.and_then(|s| s.terminal_activity.as_ref()),
                    "harness": chat.config.as_ref().map(|c| c.harness),
                    "model": chat.config.as_ref().and_then(|c| c.model.clone()),
                    "parentThreadId": chat.parent_thread_id,
                    "parentChatId": chat.parent_thread_id,
                    "coordinatorId": chat.coordinator_id,
                    "rootChatId": chat.root_chat_id,
                    "depth": effective_depth(chat, &threads),
                    "treePath": chat.tree_path,
                    "isolation": chat.isolation,
                    "labels": chat.labels,
                    "branch": chat.branch,
                    "childCount": child_counts.get(chat.id.as_str()).copied().unwrap_or(0),
                    "matchedFiles": matched_files,
                    "matchSnippet": chat.last_message_preview,
                    "score": score,
                    "lastActivityAt": at,
                }),
            ));
        }

        hits.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.cmp(&a.1))
        });
        let total = hits.len();
        let results: Vec<Value> = hits.into_iter().take(limit).map(|(_, _, v)| v).collect();
        Ok(json!({ "hits": results, "total": total }))
    }
}

/// Computes a thread's effective delegation depth, walking `parent_thread_id` links if
/// `thread.depth` has not been populated by the engine/fixture yet.
pub(super) fn effective_depth(thread: &Thread, all_threads: &[Thread]) -> u8 {
    if thread.depth > 0 {
        return thread.depth;
    }
    let mut depth = 0u8;
    let mut current = thread.parent_thread_id.as_deref();
    let mut seen = HashSet::new();
    seen.insert(thread.id.as_str());
    while let Some(pid) = current {
        if !seen.insert(pid) {
            break;
        }
        depth = depth.saturating_add(1);
        let Some(parent) = all_threads.iter().find(|c| c.id == pid) else {
            break;
        };
        if parent.depth > 0 {
            return depth.saturating_add(parent.depth);
        }
        current = parent.parent_thread_id.as_deref();
    }
    depth
}

/// Finds the root thread id of a tree by walking `parent_thread_id` links when `root_chat_id` is absent.
pub(super) fn effective_root_id(thread: &Thread, all_threads: &[Thread]) -> String {
    if let Some(ref root) = thread.root_chat_id {
        return root.clone();
    }
    let mut current = thread;
    let mut seen = HashSet::new();
    seen.insert(current.id.as_str());
    while let Some(pid) = current.parent_thread_id.as_deref() {
        if !seen.insert(pid) {
            break;
        }
        let Some(parent) = all_threads.iter().find(|c| c.id == pid) else {
            return pid.to_owned();
        };
        if let Some(ref root) = parent.root_chat_id {
            return root.clone();
        }
        current = parent;
    }
    current.id.clone()
}

fn snake_to_camel(val: Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                let camel = to_camel_case(&k);
                let next_v = if camel == "metadata" {
                    v
                } else {
                    snake_to_camel(v)
                };
                out.insert(camel, next_v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(snake_to_camel).collect()),
        other => other,
    }
}

fn to_camel_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut upper_next = false;
    for ch in s.chars() {
        if ch == '_' {
            upper_next = true;
        } else if upper_next {
            out.push(ch.to_ascii_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Default)]
struct ThreadDslQuery {
    terms: Vec<String>,
    parent: Option<String>,
    project: Option<String>,
    device: Option<String>,
    file: Option<String>,
    status: Option<String>,
    tree: Option<String>,
    label: Option<String>,
    harness: Option<String>,
    depth: Option<u8>,
    archived: Option<bool>,
    after: Option<DateTime<Utc>>,
}

fn parse_thread_dsl(raw: &str) -> ThreadDslQuery {
    let mut q = ThreadDslQuery::default();
    for tok in raw.split_whitespace() {
        if let Some((k, v)) = tok.split_once(':') {
            let val = v.trim_matches('"');
            match k.to_ascii_lowercase().as_str() {
                "parent" => q.parent = Some(val.to_owned()),
                "project" | "space" => q.project = Some(val.to_owned()),
                "device" => q.device = Some(val.to_owned()),
                "file" => q.file = Some(val.to_owned()),
                "status" => q.status = Some(val.to_owned()),
                "tree" => q.tree = Some(val.to_owned()),
                "label" => q.label = Some(val.to_owned()),
                "harness" => q.harness = Some(val.to_owned()),
                "depth" => q.depth = val.parse::<u8>().ok(),
                "archived" => q.archived = parse_bool(val),
                "after" => q.after = parse_after(val),
                _ => q.terms.push(tok.to_owned()),
            }
        } else {
            q.terms.push(tok.to_owned());
        }
    }
    q
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn parse_after(s: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return date.and_hms_opt(0, 0, 0).map(|dt| dt.and_utc());
    }
    // Relative shorthand like `7d`, `24h`, `30m`.
    let (num_str, unit) = s.split_at(s.len().saturating_sub(1));
    let n: i64 = num_str.parse().ok()?;
    let dur = match unit {
        "d" => chrono::Duration::days(n),
        "h" => chrono::Duration::hours(n),
        "m" => chrono::Duration::minutes(n),
        _ => return None,
    };
    Some(Utc::now() - dur)
}

fn apply_local_read_view(
    chat: &Thread,
    rendered: &[RenderedMessage],
    info: &pacific_doc::TranscriptWindowInfo,
    req: ReadViewParams<'_>,
    mode: &str,
    limit: usize,
) -> Value {
    let max_chars = req.max_chars_per_message.unwrap_or(600);
    let role_matches = |msg: &RenderedMessage| -> bool {
        let Some(glob) = req.role_glob.map(str::trim).filter(|g| !g.is_empty()) else {
            return true;
        };
        let role_str = serde_json::to_value(msg.role)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default()
            .to_ascii_lowercase();
        glob.split(',')
            .map(str::trim)
            .any(|p| simple_glob_match(&p.to_ascii_lowercase(), &role_str))
    };

    let filtered: Vec<&RenderedMessage> = rendered.iter().filter(|m| role_matches(m)).collect();
    let needle = req
        .pattern
        .or(req.question)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let selected: Vec<Value> = match mode {
        "slice" => {
            let start = req
                .start
                .unwrap_or_else(|| filtered.len().saturating_sub(limit));
            filtered
                .into_iter()
                .skip(start)
                .take(limit)
                .map(|m| compact_msg(m, max_chars))
                .collect()
        }
        "search" => {
            let mut out = Vec::new();
            for m in filtered {
                if let Some(ref q) = needle {
                    let hay = format!("{} {} {}", m.text, m.tools.join(" "), m.errors.join(" "))
                        .to_ascii_lowercase();
                    if !hay.contains(q) && !simple_glob_match(q, &hay) {
                        continue;
                    }
                }
                out.push(compact_msg(m, max_chars));
                if out.len() >= limit {
                    break;
                }
            }
            out
        }
        "extract" => {
            let terms: Vec<String> = needle
                .as_deref()
                .unwrap_or("")
                .split_whitespace()
                .filter(|t| t.len() >= 2)
                .map(str::to_owned)
                .collect();
            let mut scored: Vec<(usize, &RenderedMessage)> = filtered
                .into_iter()
                .filter_map(|m| {
                    if terms.is_empty() {
                        return Some((1, m));
                    }
                    let hay = format!("{} {} {}", m.text, m.tools.join(" "), m.errors.join(" "))
                        .to_ascii_lowercase();
                    let hits = terms.iter().filter(|t| hay.contains(t.as_str())).count();
                    (hits > 0).then_some((hits, m))
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0));
            scored
                .into_iter()
                .take(limit)
                .map(|(score, m)| {
                    let mut v = compact_msg(m, max_chars);
                    v["matchScore"] = json!(score);
                    v
                })
                .collect()
        }
        _ => filtered
            .into_iter()
            .take(limit)
            .map(|m| compact_msg(m, max_chars))
            .collect(),
    };

    let mut out = json!({
        "chatId": chat.id,
        "title": chat.title,
        "mode": mode,
        "total": info.total,
        "returned": selected.len(),
        "olderRemaining": info.start,
        "pendingInput": info.pending_input,
        "messages": selected,
    });
    if let Some(question) = req.question {
        out["question"] = json!(question);
    }
    if let Some(pattern) = req.pattern {
        out["pattern"] = json!(pattern);
    }
    out
}

fn compact_msg(m: &RenderedMessage, max_chars: usize) -> Value {
    let text = truncate_chars(&m.text, max_chars);
    let mut obj = json!({
        "id": m.id,
        "role": m.role,
        "createdAt": m.created_at,
        "createdAtIso": m.created_at_iso,
        "text": text,
    });
    if !m.tools.is_empty() {
        obj["tools"] = json!(
            m.tools
                .iter()
                .map(|t| truncate_chars(t, max_chars.min(200)))
                .collect::<Vec<_>>()
        );
    }
    if !m.errors.is_empty() {
        obj["errors"] = json!(m.errors);
    }
    if let Some(ref r) = m.reasoning {
        obj["reasoning"] = json!(truncate_chars(r, max_chars));
    }
    if let Some(ref pi) = m.pending_input {
        obj["pendingInput"] = pi.clone();
    }
    obj
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn simple_glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}
