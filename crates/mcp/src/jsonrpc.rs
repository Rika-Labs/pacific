use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::tools::Tools;

const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const LATEST_PROTOCOL: &str = "2025-06-18";

const TREE_DELEGATION: &str = "Do small tasks yourself. Delegate work that is separable and long: put a whole task in \
`create_thread` / `create_threads`, carry on, and end your turn to be woken with the results (don't poll). Children nest up to the \
tree's depth limit (default 3), and your own final reply goes back to your parent by itself.\n\
When to use the rest:\n\
- What did another thread decide or do? `find_threads` with `query`, then `read_thread` with `question`. Compare the dates: a later message may replace an earlier one.\n\
- The same step over more than three threads or items? One script returns only what you need: `pacific exec 'const { hits } = await pacific.find_threads({ query: \"refresh token\" }); \
return await Promise.all(hits.slice(0, 5).map(h => pacific.read_thread({ thread: h.threadId, question: \"What was the cause?\" })))'`\n\
- Several local threads editing one Git project? Give each `isolation: \"worktree\"`.\n\
- A child says it's done and being wrong is costly? Check the files or run the test yourself.\n\
Don't message siblings directly. Act on a thread that isn't your child (`peer: true`) only when the person asks or there is no other way.";

const TREE_DELEGATION_BRIDGE: &str = "Do small tasks yourself. Delegate work that is separable and long: put a whole task in \
`create_thread` / `create_threads`, carry on, and end your turn to be woken with the results (don't poll). Children nest up to the \
tree's depth limit (default 3), and your own final reply goes back to your parent by itself.\n\
When to use the rest:\n\
- What did another thread decide or do? `find_threads` with `query`, then `read_thread` with `question`. Compare the dates: a later message may replace an earlier one.\n\
- The same step over more than three threads or items? One `pacific_exec` script returns only what you need: `const { hits } = await pacific.find_threads({ query: \"refresh token\" }); \
return await Promise.all(hits.slice(0, 5).map(h => pacific.read_thread({ thread: h.threadId, question: \"What was the cause?\" })))`\n\
- Several local threads editing one Git project? Give each `isolation: \"worktree\"`.\n\
- A child says it's done and being wrong is costly? Check the files or run the test yourself.\n\
Don't message siblings directly. Act on a thread that isn't your child (`peer: true`) only when the person asks or there is no other way.";

const SIDE_THREADS_ONLY: &str = "\n\n\
Your own subagent tools are turned off in Pacific's settings: where you would start a \
subagent, delegate through Pacific threads instead, with `create_threads` (or `create_thread`).";

pub fn cli_instructions(
    waits: bool,
    side_threads_only: bool,
    delegation: crate::Delegation,
    external_servers: &[String],
    sandboxed_bridge: bool,
    allow_external_pool_calls: bool,
) -> String {
    let mut out = if sandboxed_bridge {
        if allow_external_pool_calls {
            String::from(
                "You are running in a Pacific thread (your sandboxed shell cannot reach Pacific's loopback endpoint directly). \
                 Use the three Pacific MCP tools `pacific_discover`, `pacific_call`, and `pacific_exec` for Pacific tools (threads, devices, projects, remote commands, visuals, images, themes, plugins, Drive, automations, guides) and connected external MCP servers:\n\
                 - `pacific_discover` with `{ \"kind\": \"pacific\", \"search\"?, \"tool\"? }` — list the everyday tools, search the rest, or fetch one tool's full schema (fetch `show_visual` before using it)\n\
                 - `pacific_call` with `{ \"kind\": \"pacific\", \"tool\": \"<name>\", \"arguments\": {...} }` — run a Pacific tool as this thread (e.g. `{\"tool\":\"whoami\"}`)\n\
                 - `pacific_exec` with `{ \"code\": \"<js>\" }` or `{ \"sdk_types\": true }` — run QuickJS Code Mode workflows over the `pacific` SDK\n\
                 - `pacific_discover` / `pacific_call` with `{ \"kind\": \"mcp\", \"server\"?, \"tool\"?, \"arguments\"? }` — discover and call external MCP server tools\n\
                 Threads are named by id, unique id prefix, or exact title; `whoami` gives yours. \
                 The legacy `pacific` MCP tools (`mcp__pacific__*`) have been replaced by `pacific_discover`, `pacific_call`, and `pacific_exec` above — the server has not disconnected.",
            )
        } else {
            String::from(
                "You are running in a Pacific thread (your sandboxed shell cannot reach Pacific's loopback endpoint directly). \
                 Use the three Pacific MCP tools `pacific_discover`, `pacific_call`, and `pacific_exec` for Pacific's own tools (threads, devices, projects, remote commands, visuals, images, themes, plugins, Drive, automations, guides):\n\
                 - `pacific_discover` with `{ \"kind\": \"pacific\", \"search\"?, \"tool\"? }` — list the everyday tools, search the rest, or fetch one tool's full schema (fetch `show_visual` before using it)\n\
                 - `pacific_call` with `{ \"kind\": \"pacific\", \"tool\": \"<name>\", \"arguments\": {...} }` — run a Pacific tool as this thread (e.g. `{\"tool\":\"whoami\"}`)\n\
                 - `pacific_exec` with `{ \"code\": \"<js>\" }` or `{ \"sdk_types\": true }` — run QuickJS Code Mode workflows over the `pacific` SDK\n\
                 Connected external MCP servers are attached directly as approval-gated MCP tools — call those tools directly rather than through `pacific_call`.\n\
                 Threads are named by id, unique id prefix, or exact title; `whoami` gives yours. \
                 The legacy `pacific` MCP tools (`mcp__pacific__*`) have been replaced by `pacific_discover`, `pacific_call`, and `pacific_exec` above — the server has not disconnected.",
            )
        }
    } else {
        String::from(
            "You are running in a Pacific thread. Use the `pacific` CLI in your shell for Pacific tools (threads, devices, projects, remote commands, visuals, images, themes, plugins, Drive, automations, guides) and connected external MCP servers — fast and stateless, automatically authenticated as this thread:\n\
             - `pacific tool list [--search <q>]` — the everyday tools with their signatures, or the best matches for a search\n\
             - `pacific tool schema <name>` — what each argument means, with an example (run before a tool's first use, always before `show_visual`)\n\
             - `pacific tool call <name> --stdin` (preferred for prompts, messages, scripts, or sensitive payloads via heredoc/pipe) or `pacific tool call <name> '<json>'` for tiny calls (e.g. `pacific tool call whoami`)\n\
             - `pacific exec [--run-id <id>] [--resume-from <id>] [--timeout <secs>] [--types] [<js_code>] [--stdin]` — run QuickJS Code Mode workflows over the `pacific` SDK\n\
             - `pacific mcp servers` / `pacific mcp tools [server] [--search <q>]` / `pacific mcp schema <server> <tool>` / `pacific mcp call <server> <tool> --stdin` — discover and call external MCP server tools\n\
             Threads are named by id, unique id prefix, or exact title; `whoami` gives yours. \
             The legacy `pacific` MCP server (`mcp__pacific__*` tools) has been replaced by the `pacific` CLI above — it has not disconnected. If earlier turns in this thread called `pacific` MCP tools, run `pacific tool ...`, `pacific exec ...`, or `pacific mcp ...` in your shell instead.",
        )
    };
    out.push_str("\n\n");
    out.push_str(&crate::skills::index());
    if !external_servers.is_empty() {
        out.push_str("\n\nConnected external MCP servers: ");
        out.push_str(&external_servers.join(", "));
        out.push('.');
    }
    match delegation {
        crate::Delegation::Coordinator => {
            out.push_str("\n\n");
            out.push_str(crate::coordinator::COORDINATOR);
        }
        crate::Delegation::Off
        | crate::Delegation::Parent
        | crate::Delegation::Child
        | crate::Delegation::SpaceThread => {
            // Byte-identical across delegation depths (0, 1, 2, 3) for prompt-cache prefix stability.
            out.push_str("\n\n");
            out.push_str("Honor explicit placement, otherwise keep current placement. Local work runs natively. Each cloud thread gets a dedicated machine. ");
            out.push_str("Show charts, tables, diagrams, dashboards, or 3D views with `show_visual` (inspect its schema first) and image files with `show_image`, before your final reply.\n\n");
            out.push_str(if sandboxed_bridge {
                TREE_DELEGATION_BRIDGE
            } else {
                TREE_DELEGATION
            });
        }
    }
    if waits && delegation != crate::Delegation::Coordinator {
        out.push_str("\n\nBefore ending a turn while background work you'll come back to is still running (tests, a build, a long check), call `wait_on_background` with its task id");
        if sandboxed_bridge {
            out.push_str(" (`pacific_call { tool: \"wait_on_background\", arguments: { task_ids: [...] } }`)");
        } else {
            out.push_str(" (`pacific tool call wait_on_background '{\"task_ids\":[...]}'`)");
        }
        out.push_str(" so this thread reads as waiting rather than finished; never for a dev server or a watcher.");
    }
    if side_threads_only && delegation != crate::Delegation::Coordinator {
        out.push_str(SIDE_THREADS_ONLY);
    }
    out
}

pub(crate) fn instructions_for_mode(
    waits: bool,
    side_threads_only: bool,
    delegation: crate::Delegation,
    external_servers: &[String],
    _compact_bridge: bool,
    allow_external_pool_calls: bool,
) -> std::borrow::Cow<'static, str> {
    cli_instructions(
        waits,
        side_threads_only,
        delegation,
        external_servers,
        true,
        allow_external_pool_calls,
    )
    .into()
}

const PROGRESS_EVERY: Duration = Duration::from_secs(30);

const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_JSONRPC_ID_BYTES: usize = 1024;

pub(crate) fn validate_jsonrpc_id(id: &Value) -> bool {
    matches!(id, Value::Null | Value::Number(_) | Value::String(_))
        && serde_json::to_vec(id).is_ok_and(|bytes| bytes.len() <= MAX_JSONRPC_ID_BYTES)
}

type InFlight = Arc<Mutex<HashMap<String, tokio::task::AbortHandle>>>;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

pub async fn serve_stdio(tools: Arc<Tools>) -> anyhow::Result<()> {
    let (out_tx, mut out_rx) = mpsc::channel::<String>(64);
    let list_watch = spawn_tool_list_watch(tools.clone(), out_tx.clone());
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = out_rx.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err()
                || stdout.write_all(b"\n").await.is_err()
                || stdout.flush().await.is_err()
            {
                break;
            }
        }
    });

    let in_flight = InFlight::default();
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match stdin.read_until(b'\n', &mut buf).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                tracing::warn!(error = %err, "mcp: stdin failed");
                break;
            }
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(err) => {
                let _ = out_tx
                    .send(
                        error_response(Value::Null, PARSE_ERROR, &format!("parse error: {err}"))
                            .to_string(),
                    )
                    .await;
                continue;
            }
        };
        let Some(response) = route(&tools, message, &out_tx, &in_flight) else {
            continue;
        };
        let _ = out_tx.send(response.to_string()).await;
    }
    list_watch.abort();
    let _ = list_watch.await;
    drop(out_tx);
    let _ = writer.await;
    Ok(())
}

fn list_changed_notification() -> Value {
    json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" })
}

fn spawn_tool_list_watch(
    tools: Arc<Tools>,
    out: mpsc::Sender<String>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (changed_tx, mut changed) = mpsc::channel::<()>(1);
        let watch = tools.watch_plugin_tools(changed_tx);
        let forward = async {
            while changed.recv().await.is_some() {
                if out
                    .send(list_changed_notification().to_string())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        };
        tokio::join!(watch, forward);
    })
}

fn route(
    tools: &Arc<Tools>,
    message: Value,
    out: &mpsc::Sender<String>,
    in_flight: &InFlight,
) -> Option<Value> {
    let Some(object) = message.as_object() else {
        return Some(error_response(
            Value::Null,
            INVALID_REQUEST,
            "expected a JSON-RPC object",
        ));
    };
    let id = object.get("id").cloned();
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    match (id, method) {
        (Some(id), Some(method)) => {
            if !validate_jsonrpc_id(&id) {
                return Some(error_response(
                    Value::Null,
                    INVALID_REQUEST,
                    "invalid or oversized JSON-RPC id",
                ));
            }
            let tools = tools.clone();
            let out = out.clone();
            let key = id.to_string();
            let token = params
                .get("_meta")
                .and_then(|meta| meta.get("progressToken"))
                .cloned();
            let registry = in_flight.clone();
            let done_key = key.clone();
            let mut requests = lock(in_flight);
            let task = tokio::spawn(async move {
                let progress = token.map(|token| spawn_progress(token, out.clone()));
                let response = handle_request(&tools, id, &method, params).await;
                if let Some(progress) = progress {
                    progress.abort();
                }
                let _ = out.send(cap_reply(response).to_string()).await;
                lock(&registry).remove(&done_key);
            });
            requests.insert(key, task.abort_handle());
            None
        }
        (None, Some(method)) if method == "notifications/cancelled" => {
            let key = params.get("requestId").map(Value::to_string);
            if let Some(task) = key.and_then(|key| lock(in_flight).remove(&key)) {
                task.abort();
            }
            None
        }
        (None, Some(method)) => {
            tracing::debug!(method, "mcp: notification");
            None
        }
        (Some(_), None) => None,
        (None, None) => Some(error_response(
            Value::Null,
            INVALID_REQUEST,
            "missing method",
        )),
    }
}

pub async fn handle_request(tools: &Tools, id: Value, method: &str, params: Value) -> Value {
    handle_request_with_options(tools, id, method, params, false).await
}

pub async fn handle_request_with_options(
    tools: &Tools,
    id: Value,
    method: &str,
    params: Value,
    full_tool_list: bool,
) -> Value {
    handle_request_with_context(tools, id, method, params, full_tool_list, None).await
}

pub(crate) async fn handle_request_with_context(
    tools: &Tools,
    id: Value,
    method: &str,
    params: Value,
    full_tool_list: bool,
    peer_pid: Option<u32>,
) -> Value {
    match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(LATEST_PROTOCOL);
            let version = if PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                LATEST_PROTOCOL
            };
            ok_response(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": true } },
                    "serverInfo": {
                        "name": "pacific",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": instructions_for_mode(
                        tools.waits_on_background(),
                        tools.side_threads_only(),
                        tools.delegation(),
                        &tools.external_server_names(),
                        tools.is_compact_bridge(),
                        tools.allows_external_pool_calls(),
                    ),
                }),
            )
        }
        "ping" => ok_response(id, json!({})),
        "tools/list" => match tools.list_for_mcp_with_source(full_tool_list, peer_pid).await {
            Ok(listed) => ok_response(id, json!({ "tools": listed })),
            Err(message) => error_response(id, INVALID_REQUEST, &message),
        },
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return error_response(id, INVALID_PARAMS, "tools/call needs a tool name");
            };
            if !full_tool_list
                && !matches!(
                    name,
                    crate::tools::PACIFIC_DISCOVER
                        | crate::tools::PACIFIC_CALL
                        | crate::tools::PACIFIC_EXEC
                )
            {
                return error_response(
                    id,
                    INVALID_PARAMS,
                    &format!(
                        "legacy direct MCP tool `{name}` has been removed; use `pacific_discover`, `pacific_call`, or `pacific_exec`"
                    ),
                );
            }
            if !tools.has(name) && !crate::tools::is_plugin_tool_name(name) {
                return error_response(id, INVALID_PARAMS, &format!("unknown tool: {name}"));
            }
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match Box::pin(tools.call_mcp_with_source(name, arguments, full_tool_list, peer_pid))
                .await
            {
                Ok(crate::tools::ToolOutcome::Value(value)) => ok_response(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": pretty(&value) }],
                        "structuredContent": wrap_structured(value),
                        "isError": false,
                    }),
                ),
                Ok(crate::tools::ToolOutcome::Raw(raw)) => {
                    let mut result = serde_json::Map::new();
                    result.insert("content".into(), Value::Array(raw.content));
                    if let Some(structured) = raw.structured_content {
                        result.insert("structuredContent".into(), wrap_structured(structured));
                    }
                    result.insert("isError".into(), Value::Bool(raw.is_error));
                    ok_response(id, Value::Object(result))
                }
                Err(message) => ok_response(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": message }],
                        "isError": true,
                    }),
                ),
            }
        }
        "resources/list" => ok_response(id, json!({ "resources": [] })),
        "prompts/list" => ok_response(id, json!({ "prompts": [] })),
        other => error_response(id, METHOD_NOT_FOUND, &format!("unknown method: {other}")),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn spawn_progress(token: Value, out: mpsc::Sender<String>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut beat = 0u64;
        loop {
            tokio::time::sleep(PROGRESS_EVERY).await;
            beat += 1;
            let note = json!({
                "jsonrpc": "2.0",
                "method": "notifications/progress",
                "params": { "progressToken": token, "progress": beat, "message": "still working" },
            });
            if out.send(note.to_string()).await.is_err() {
                return;
            }
        }
    })
}

pub(crate) fn cap_reply(mut response: Value) -> Value {
    let encoded_len = |v: &Value| serde_json::to_vec(v).map(|b| b.len()).unwrap_or(usize::MAX);
    if encoded_len(&response) <= MAX_REPLY_BYTES {
        return response;
    }
    let is_error = response
        .get("result")
        .and_then(|r| r.get("isError"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(result_obj) = response.get_mut("result").and_then(Value::as_object_mut) {
        result_obj.remove("structuredContent");
    }
    if encoded_len(&response) <= MAX_REPLY_BYTES {
        return response;
    }
    if let Some(result_obj) = response.get_mut("result").and_then(Value::as_object_mut) {
        if let Some(blocks) = result_obj.get_mut("content").and_then(Value::as_array_mut) {
            let mut kept = Vec::with_capacity(blocks.len());
            let mut budget = MAX_REPLY_BYTES.saturating_sub(2048);
            for block in std::mem::take(blocks) {
                let block_len = encoded_len(&block).saturating_add(1);
                if block_len <= budget {
                    budget = budget.saturating_sub(block_len);
                    kept.push(block);
                    continue;
                }
                if block.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = block.get("text").and_then(Value::as_str)
                {
                    let mut end = (budget / 2).min(text.len());
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    let cut = format!(
                        "{}\n… (reply cut short: too large to send whole. Ask for less, e.g. a smaller `limit` with `offset`.)",
                        &text[..end]
                    );
                    kept.push(json!({
                        "type": "text",
                        "text": cut,
                    }));
                    break;
                }
                let kind = block
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("content");
                kept.push(json!({
                    "type": "text",
                    "text": format!("… (omitted oversized {kind} block: {block_len} bytes exceeds reply limit)")
                }));
                break;
            }
            if kept.is_empty() {
                kept.push(json!({
                    "type": "text",
                    "text": "… (reply cut short: too large to send whole.)"
                }));
            }
            result_obj.insert("content".into(), Value::Array(kept));
            result_obj.insert("isError".into(), Value::Bool(is_error));
        }
    }
    if encoded_len(&response) > MAX_REPLY_BYTES {
        if let Some(obj) = response.as_object_mut() {
            if obj.contains_key("result") {
                obj.insert(
                    "result".into(),
                    json!({
                        "content": [{
                            "type": "text",
                            "text": "… (reply omitted: serialized payload exceeded 8 MiB limit. Ask for less, e.g. a smaller `limit` with `offset`.)"
                        }],
                        "isError": is_error,
                    }),
                );
            } else if let Some(err_obj) = obj.get("error").and_then(Value::as_object) {
                let code = err_obj.get("code").and_then(Value::as_i64).unwrap_or(-32603);
                obj.insert(
                    "error".into(),
                    json!({
                        "code": code,
                        "message": "error payload omitted: exceeded 8 MiB reply limit",
                    }),
                );
            }
        }
    }
    if encoded_len(&response) > MAX_REPLY_BYTES {
        return error_response(
            Value::Null,
            INVALID_REQUEST,
            "response omitted: request id or envelope exceeded 8 MiB reply limit",
        );
    }
    response
}

fn wrap_structured(value: Value) -> Value {
    if value.is_object() {
        value
    } else {
        json!({ "result": value })
    }
}

fn pretty(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub(crate) fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::pacific::{Origin, Pacific};
    use async_trait::async_trait;
    use futures::StreamExt;
    use std::time::Duration;
    use pacific_rpc::{RpcError, RpcReply, RpcService, memory_client, methods};

    struct Watching;

    #[async_trait]
    impl RpcService for Watching {
        async fn handle(&self, method: &str, _params: Value) -> Result<RpcReply, RpcError> {
            let item = |names: &[&str]| {
                json!({
                    "device": { "id": "d", "name": "Studio" },
                    "tools": names.iter().map(|n| json!({
                        "plugin": "p", "plugin_name": "P", "tool": "t", "mcp_name": n,
                        "description": "", "input": {}, "open": true,
                    })).collect::<Vec<_>>(),
                })
            };
            match method {
                methods::WATCH_PLUGIN_TOOLS => Ok(RpcReply::Stream(
                    futures::stream::iter(vec![item(&["p__one"]), item(&["p__one", "p__two"])])
                        .chain(futures::stream::pending())
                        .boxed(),
                )),
                methods::LIST_PLUGIN_TOOLS => Ok(RpcReply::Value(item(&["p__one"]))),
                other => Err(RpcError::UnknownMethod(other.into())),
            }
        }
    }

    fn watching_tools() -> Arc<Tools> {
        Arc::new(Tools::new(Arc::new(Pacific::with_client(
            memory_client(Arc::new(Watching)),
            Origin::default(),
        ))))
    }

    #[tokio::test]
    async fn list_changed_goes_out_when_the_plugin_tool_names_change() {
        let (out_tx, mut out) = mpsc::channel(8);
        let watch = spawn_tool_list_watch(watching_tools(), out_tx);
        let frame = tokio::time::timeout(Duration::from_secs(5), out.recv())
            .await
            .expect("a notification in time")
            .expect("writer open");
        let frame: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(frame, list_changed_notification());
        assert!(frame.get("id").is_none(), "a notification has no id");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), out.recv())
                .await
                .is_err(),
            "one change, one notification"
        );
        watch.abort();
    }

    #[tokio::test]
    async fn initialize_advertises_list_changed_and_enforces_compact_bridge_while_cli_lists_plugins() {
        let tools = watching_tools();
        let init = handle_request(&tools, json!(1), "initialize", json!({})).await;
        assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], true);
        let init_instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(init_instructions.contains("pacific_discover"));
        assert!(init_instructions.contains("pacific_call"));
        assert!(init_instructions.contains("pacific_exec"));

        // MCP transport exposes ONLY the 3 compact bridge tools (zero legacy tools).
        let mcp_listed = handle_request(&tools, json!(2), "tools/list", json!({})).await;
        let mcp_names: Vec<&str> = mcp_listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(mcp_names, vec!["pacific_discover", "pacific_call", "pacific_exec"]);

        // Direct legacy MCP calls are rejected.
        let direct_legacy = handle_request(
            &tools,
            json!(3),
            "tools/call",
            json!({ "name": "whoami", "arguments": {} }),
        )
        .await;
        assert_eq!(direct_legacy["error"]["code"], INVALID_PARAMS);
        assert!(
            direct_legacy["error"]["message"]
                .as_str()
                .unwrap()
                .contains("removed")
        );

        // CLI full tool list exposes current tools + plugin tools (and never list_threads/list_projects).
        let cli_listed = handle_request_with_options(&tools, json!(4), "tools/list", json!({}), true).await;
        let names: Vec<&str> = cli_listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"whoami"));
        assert!(names.contains(&"find_threads"));
        assert!(names.contains(&"discover_spaces"));
        assert!(names.contains(&"pacific_exec"));
        assert!(names.contains(&"p__one"));
        assert!(!names.contains(&"list_threads"));
        assert!(!names.contains(&"list_projects"));
        for tool in cli_listed["result"]["tools"].as_array().unwrap() {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        }
    }

    #[test]
    fn side_threads_only_instructions_add_the_delegation_rule() {
        let base = instructions_for_mode(false, false, crate::Delegation::Off, &[], true, true);
        assert!(base.contains("pacific_discover") && base.contains("pacific_call") && base.contains("pacific_exec"));
        let side_threads = instructions_for_mode(false, true, crate::Delegation::Off, &[], true, true);
        assert!(side_threads.starts_with(base.as_ref()));
        assert!(side_threads.ends_with("with `create_threads` (or `create_thread`)."));
    }

    #[test]
    fn background_delegation_replaces_waiting_with_ending_the_turn() {
        let parent = instructions_for_mode(false, false, crate::Delegation::Parent, &[], true, true);
        assert!(parent.contains(TREE_DELEGATION_BRIDGE));
        assert!(parent.contains("show_image"), "the rest stands");
        let child = instructions_for_mode(true, false, crate::Delegation::Child, &[], true, true);
        assert!(child.contains(TREE_DELEGATION_BRIDGE) && child.contains("wait_on_background"));
    }

    #[test]
    fn both_transports_index_guides_and_only_spaces_delegate_all_investigation() {
        use crate::Delegation::*;
        for role in [Off, Parent, Child, SpaceThread, Coordinator] {
            for bridge in [false, true] {
                for pool in [false, true] {
                    let text = cli_instructions(true, true, role, &[], bridge, pool);
                    assert!(text.contains(&crate::skills::index()));
                    assert!(text.contains("dedicated machine"));
                    if role == Coordinator {
                        for rule in ["Delegate all fresh", "reading other chats", "testing", "reviews",
                            "research", "plan: true", "task_status", "send_message", "Coordinate visibly",
                            "reply", "react", "Unicode emoji", "stay_silent", "Don't repeat reports"] {
                            assert!(text.contains(rule), "{rule}: {text}");
                        }
                        for conflict in ["Do small tasks yourself", "quick look", "wait_on_background", "find_threads", "run the test yourself", "Show charts"] {
                            assert!(!text.contains(conflict), "{conflict}: {text}");
                        }
                    } else {
                        assert!(text.contains("Do small tasks yourself") && text.contains("wait_on_background"));
                        assert!(!text.contains("stay_silent"));
                    }
                }
            }
        }
    }

    #[test]
    fn developer_instructions_are_byte_identical_across_delegation_depths() {
        let ext = vec!["slack".to_owned()];
        for sandboxed in [false, true] {
            for allow_pool in [false, true] {
                let off = cli_instructions(true, false, crate::Delegation::Off, &ext, sandboxed, allow_pool);
                let parent = cli_instructions(true, false, crate::Delegation::Parent, &ext, sandboxed, allow_pool);
                let child = cli_instructions(true, false, crate::Delegation::Child, &ext, sandboxed, allow_pool);
                assert_eq!(off.as_bytes(), parent.as_bytes(), "depth 0 vs parent mismatch");
                assert_eq!(parent.as_bytes(), child.as_bytes(), "parent vs child mismatch");
                assert!(!parent.contains("one level deep"));
                if sandboxed {
                    assert!(parent.contains("pacific_exec"));
                } else {
                    assert!(parent.contains("pacific exec"));
                }
                assert!(parent.contains("find_threads"));
            }
        }
        let ins_parent = instructions_for_mode(false, false, crate::Delegation::Parent, &ext, true, true);
        let ins_child = instructions_for_mode(false, false, crate::Delegation::Child, &ext, true, true);
        assert_eq!(ins_parent.as_bytes(), ins_child.as_bytes());
        assert!(!ins_parent.contains("one level deep"));
    }

    #[test]
    fn a_reply_too_big_to_send_is_cut_down_not_dropped() {
        let small = ok_response(json!(1), json!({ "content": [{ "type": "text", "text": "hi" }], "isError": false }));
        assert_eq!(cap_reply(small.clone()), small);
        let huge = "é".repeat(MAX_REPLY_BYTES);
        let big = ok_response(
            json!(2),
            json!({
                "content": [{ "type": "text", "text": huge }],
                "structuredContent": { "messages": huge },
                "isError": false,
            }),
        );
        let cut = cap_reply(big);
        assert!(serde_json::to_vec(&cut).unwrap().len() <= MAX_REPLY_BYTES);
        assert_eq!(cut["id"], 2);
        assert!(cut["result"].get("structuredContent").is_none());
        assert!(cut["result"]["content"][0]["text"].as_str().unwrap().ends_with("`offset`.)"));

        let giant_meta = "x".repeat(MAX_REPLY_BYTES + 4096);
        let with_meta = ok_response(
            json!(3),
            json!({
                "content": [{ "type": "text", "text": "short", "extraBlob": giant_meta }],
                "_meta": { "huge": giant_meta },
                "isError": true,
            }),
        );
        let cut_meta = cap_reply(with_meta);
        assert!(serde_json::to_vec(&cut_meta).unwrap().len() <= MAX_REPLY_BYTES);
        assert_eq!(cut_meta["id"], 3);
        assert_eq!(cut_meta["result"]["isError"], true);
        assert!(cut_meta["result"]["content"][0]["text"].as_str().is_some());

        let giant_id = Value::String("i".repeat(MAX_REPLY_BYTES + 1024));
        assert!(!validate_jsonrpc_id(&giant_id));
        assert!(!validate_jsonrpc_id(&json!({ "nested": "object" })));
        assert!(validate_jsonrpc_id(&json!("req-123")));
        assert!(validate_jsonrpc_id(&json!(42)));
        let oversized_id_reply = ok_response(giant_id, json!({ "ok": true }));
        let bounded = cap_reply(oversized_id_reply);
        assert!(serde_json::to_vec(&bounded).unwrap().len() <= MAX_REPLY_BYTES);
        assert_eq!(bounded["id"], Value::Null);
        assert_eq!(bounded["error"]["code"], INVALID_REQUEST);
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_call_reports_progress_until_it_ends() {
        let (tx, mut rx) = mpsc::channel(8);
        let progress = spawn_progress(json!("tok-1"), tx);
        tokio::time::sleep(PROGRESS_EVERY * 2 + Duration::from_secs(1)).await;
        let first: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
        assert_eq!(first["method"], "notifications/progress");
        assert_eq!(first["params"]["progressToken"], "tok-1");
        assert_eq!(first["params"]["progress"], 1);
        let second: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
        assert_eq!(second["params"]["progress"], 2);
        progress.abort();
        tokio::time::sleep(PROGRESS_EVERY * 2).await;
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn only_an_agent_offered_wait_on_background_is_told_when_to_use_it() {
        let base = instructions_for_mode(false, false, crate::Delegation::Off, &[], true, true);
        assert!(!base.contains("wait_on_background"));
        let waits = instructions_for_mode(true, false, crate::Delegation::Off, &[], true, true);
        assert!(waits.starts_with(base.as_ref()));
        assert!(waits.contains("wait_on_background"));
        let both = instructions_for_mode(true, true, crate::Delegation::Off, &[], true, true);
        assert!(both.contains("wait_on_background"));
        assert!(both.ends_with("with `create_threads` (or `create_thread`)."));
        let with_ext = instructions_for_mode(false, false, crate::Delegation::Off, &["linear".into(), "slack".into()], true, true);
        assert!(with_ext.contains("Connected external MCP servers: linear, slack."));
        assert!(with_ext.contains("pacific_discover"));
        assert!(with_ext.contains("pacific_call"));
        assert!(with_ext.contains("pacific_exec"));
    }
}
